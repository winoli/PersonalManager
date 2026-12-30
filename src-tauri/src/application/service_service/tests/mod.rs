//! Shared fixtures and helpers for service-service tests. Test cases live in
//! subdomain files (`session`, `restart`, `restart_timeout`, `persistence`,
//! `process`, `shutdown`) and import these helpers via `use super::*`.

use super::*;
use crate::application::registration_service::{
    RegisterRequest, RegistrationService, ServicePolicy,
};
use crate::domain::service_state::ServiceState;
use crate::infrastructure::db::{Database, ReadRow};
use crate::protocol::event_parser::{EventKind, ServiceLink, ServiceReadyEvent};
use crate::runtime::process_supervisor::test_support::{lock_process_tests, process_alive};
use crate::runtime::process_supervisor::{CancelReason, StopMode, JOB_TERMINATED_EXIT_CODE};
use crate::runtime::service_supervisor::{
    RecoveryNotificationKind, ServiceClock, ServiceLaunchSpec, ServiceProcessFactory,
    ServiceProcessHandle, ServiceProcessObserver, ServiceProcessOutcome, ServiceSnapshot,
    ServiceSupervisorEvent, ServiceTrigger,
};
use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration as StdDuration, Instant};
use uuid::Uuid;

mod persistence;
mod process;
mod restart;
mod restart_timeout;
mod session;
mod shutdown;
fn t0() -> DateTime<Utc> {
    "2026-01-01T00:00:00Z".parse().unwrap()
}

struct TestClock {
    now: Mutex<DateTime<Utc>>,
}

impl TestClock {
    fn new(now: DateTime<Utc>) -> Self {
        Self {
            now: Mutex::new(now),
        }
    }

    fn advance_secs(&self, seconds: i64) {
        let mut guard = self.now.lock().unwrap();
        *guard += Duration::seconds(seconds);
    }
}

impl ServiceClock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        *self.now.lock().unwrap()
    }
}

struct FakeProcessState {
    exited: bool,
    exit_code: i64,
    forced: bool,
    cancel_reasons: Vec<CancelReason>,
}

struct FakeProcessShared {
    spec: ServiceLaunchSpec,
    observer: ServiceProcessObserver,
    pid: u32,
    state: Mutex<FakeProcessState>,
    cancel_cv: Condvar,
    terminate_barrier: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
}

/// One-shot event gate: the actor signals entry through the Condvar and blocks
/// until the test releases it (no polling sleeps).
struct EventGate {
    state: Mutex<EventGateState>,
    cv: Condvar,
}

#[derive(Default)]
struct EventGateState {
    entered: bool,
    released: bool,
}

impl EventGate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(EventGateState::default()),
            cv: Condvar::new(),
        })
    }

    fn enter_and_wait(&self) {
        let mut state = self.state.lock().unwrap();
        state.entered = true;
        self.cv.notify_all();
        while !state.released {
            state = self
                .cv
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    fn wait_entered(&self, timeout: StdDuration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock().unwrap();
        while !state.entered {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (guard, _) = self
                .cv
                .wait_timeout(state, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = guard;
        }
        true
    }

    fn release(&self) {
        let mut state = self.state.lock().unwrap();
        state.released = true;
        self.cv.notify_all();
    }
}

fn block_process_termination(
    process: &Arc<FakeProcessShared>,
) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    *process.terminate_barrier.lock().unwrap() = Some((entered_tx, release_rx));
    (entered_rx, release_tx)
}

struct FakeProcess {
    shared: Arc<FakeProcessShared>,
}

impl ServiceProcessHandle for FakeProcess {
    fn pid(&self) -> u32 {
        self.shared.pid
    }

    fn wait_for_exit(&mut self, _timeout: StdDuration) -> Result<Option<i64>, String> {
        let state = self.shared.state.lock().unwrap();
        if state.exited {
            Ok(Some(state.exit_code))
        } else {
            Ok(None)
        }
    }

    fn request_cancel(&mut self, reason: CancelReason) -> Result<(), String> {
        self.shared
            .state
            .lock()
            .unwrap()
            .cancel_reasons
            .push(reason);
        self.shared.cancel_cv.notify_all();
        Ok(())
    }

    fn finish(&mut self) -> Result<ServiceProcessOutcome, String> {
        let barrier = self.shared.terminate_barrier.lock().unwrap().take();
        if let Some((entered, release)) = barrier {
            let _ = entered.send(());
            let _ = release.recv();
        }
        let mut state = self.shared.state.lock().unwrap();
        if !state.exited {
            state.exited = true;
            state.exit_code = 0;
            state.forced = true;
        }
        let stop_mode = if state.forced {
            Some(StopMode::Terminated)
        } else if !state.cancel_reasons.is_empty() {
            Some(StopMode::Graceful)
        } else {
            Some(StopMode::Natural)
        };
        Ok(ServiceProcessOutcome {
            exit_code: state.exit_code,
            stop_mode,
            logging_degraded: false,
            log_truncated: false,
        })
    }

    fn force_terminate(&mut self) -> Result<ServiceProcessOutcome, String> {
        let barrier = self.shared.terminate_barrier.lock().unwrap().take();
        if let Some((entered, release)) = barrier {
            let _ = entered.send(());
            let _ = release.recv();
        }
        let mut state = self.shared.state.lock().unwrap();
        if !state.exited {
            state.exited = true;
            state.exit_code = JOB_TERMINATED_EXIT_CODE as i64;
            state.forced = true;
        }
        Ok(ServiceProcessOutcome {
            exit_code: state.exit_code,
            stop_mode: Some(StopMode::Terminated),
            logging_degraded: false,
            log_truncated: false,
        })
    }
}

struct FakeFactory {
    inner: Mutex<FakeFactoryInner>,
    next_pid: AtomicU32,
    launch_barrier: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
}

struct FakeFactoryInner {
    processes: Vec<Arc<FakeProcessShared>>,
    fail_launches: bool,
}

impl FakeFactory {
    fn new() -> Self {
        Self {
            inner: Mutex::new(FakeFactoryInner {
                processes: Vec::new(),
                fail_launches: false,
            }),
            next_pid: AtomicU32::new(4000),
            launch_barrier: Mutex::new(None),
        }
    }

    fn block_next_launch(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        *self.launch_barrier.lock().unwrap() = Some((entered_tx, release_rx));
        (entered_rx, release_tx)
    }

    fn launch_count(&self) -> usize {
        self.inner.lock().unwrap().processes.len()
    }

    fn set_fail_launches(&self, fail: bool) {
        self.inner.lock().unwrap().fail_launches = fail;
    }

    #[allow(dead_code)] // 测试支撑：就绪事件辅助方法保留用于后续断言
    fn ids(&self) -> Vec<String> {
        self.inner
            .lock()
            .unwrap()
            .processes
            .iter()
            .map(|process| process.spec.session_id.clone())
            .collect()
    }

    fn process(&self, session_id: &str) -> Arc<FakeProcessShared> {
        self.inner
            .lock()
            .unwrap()
            .processes
            .iter()
            .find(|process| process.spec.session_id == session_id)
            .cloned()
            .unwrap_or_else(|| panic!("no fake process for session {session_id}"))
    }

    fn latest(&self) -> Arc<FakeProcessShared> {
        self.inner
            .lock()
            .unwrap()
            .processes
            .last()
            .cloned()
            .expect("no fake process launched")
    }

    fn emit_ready(&self, session_id: &str, url: &str) {
        self.emit_ready_event(
            session_id,
            ServiceReadyEvent {
                url: url.to_string(),
                message: Some("ready".to_string()),
                links: vec![ServiceLink {
                    label: "Admin".to_string(),
                    url: format!("{url}/admin"),
                }],
            },
        );
    }

    fn emit_ready_event(&self, session_id: &str, event: ServiceReadyEvent) {
        let process = self.process(session_id);
        (process.observer)(EventKind::ServiceReady(event));
    }

    #[allow(dead_code)] // 测试支撑：当前未被断言使用，保留以便后续测试复用
    fn emit_ready_for_latest(&self, url: &str) {
        let process = self.latest();
        (process.observer)(EventKind::ServiceReady(ServiceReadyEvent {
            url: url.to_string(),
            message: Some("ready".to_string()),
            links: Vec::new(),
        }));
    }

    fn exit(&self, session_id: &str, code: i64) {
        let process = self.process(session_id);
        let mut state = process.state.lock().unwrap();
        state.exited = true;
        state.exit_code = code;
    }

    fn alive(&self, session_id: &str) -> bool {
        !self.process(session_id).state.lock().unwrap().exited
    }

    fn cancel_reasons(&self, session_id: &str) -> Vec<CancelReason> {
        self.process(session_id)
            .state
            .lock()
            .unwrap()
            .cancel_reasons
            .clone()
    }

    /// Wait for the actor's cooperative cancel request through the fake
    /// process Condvar instead of polling snapshots.
    fn wait_cancel_reason(&self, session_id: &str, reason: CancelReason) {
        let process = self.process(session_id);
        let deadline = Instant::now() + StdDuration::from_secs(10);
        let mut state = process.state.lock().unwrap();
        while !state.cancel_reasons.contains(&reason) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                panic!(
                    "timed out waiting for cancel reason {reason:?} on session {session_id}"
                );
            }
            let (guard, _) = process
                .cancel_cv
                .wait_timeout(state, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state = guard;
        }
    }
}

impl ServiceProcessFactory for FakeFactory {
    fn launch(
        &self,
        spec: ServiceLaunchSpec,
        observer: ServiceProcessObserver,
    ) -> Result<Box<dyn ServiceProcessHandle>, String> {
        let barrier = self.launch_barrier.lock().unwrap().take();
        if let Some((entered, release)) = barrier {
            let _ = entered.send(());
            let _ = release.recv();
        }
        let mut inner = self.inner.lock().unwrap();
        if inner.fail_launches {
            return Err("fake spawn failure".to_string());
        }
        let pid = self.next_pid.fetch_add(1, Ordering::SeqCst);
        let shared = Arc::new(FakeProcessShared {
            spec,
            observer,
            pid,
            state: Mutex::new(FakeProcessState {
                exited: false,
                exit_code: 0,
                forced: false,
                cancel_reasons: Vec::new(),
            }),
            cancel_cv: Condvar::new(),
            terminate_barrier: Mutex::new(None),
        });
        inner.processes.push(shared.clone());
        Ok(Box::new(FakeProcess { shared }))
    }
}

struct TempEnv {
    root: PathBuf,
    data_dir: PathBuf,
    db: Arc<Database>,
}

impl TempEnv {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!("pm-service-{label}-{}", Uuid::new_v4()));
        let data_dir = root.join("data");
        fs::create_dir_all(&data_dir).unwrap();
        let db = Arc::new(Database::open_file(&data_dir.join("app.db")).unwrap());
        Self { root, data_dir, db }
    }
}

impl Drop for TempEnv {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct TempPackage {
    root: PathBuf,
}

impl TempPackage {
    fn service(label: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("pm-service-pkg-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let manifest = json!({
            "manifestVersion": 1,
            "protocolVersion": "1.0",
            "id": format!("pm.test.service.{label}"),
            "name": "Test Service",
            "version": "1.0.0",
            "kind": "service",
            "description": "fixture service",
            "entry": {
                "executable": "./run.exe",
                "args": ["--fixture"],
                "workingDirectory": "."
            }
        });
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        fs::write(root.join("run.exe"), b"").unwrap();
        Self { root }
    }

    fn service_fixture(label: &str, mode: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("pm-service-pkg-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let exe = canon_plain(&std::env::current_exe().unwrap());
        let manifest = json!({
            "manifestVersion": 1,
            "protocolVersion": "1.0",
            "id": format!("pm.test.service.{label}"),
            "name": "Test Service",
            "version": "1.0.0",
            "kind": "service",
            "description": "real fixture service",
            "entry": {
                "executable": exe.to_string_lossy(),
                "args": fixture_child_args(),
                "workingDirectory": "."
            }
        });
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        fs::write(root.join("fixture_mode.txt"), mode).unwrap();
        Self { root }
    }
}

fn canon_plain(path: &Path) -> PathBuf {
    let text = fs::canonicalize(path)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let stripped = text.strip_prefix(r"\\?\").unwrap_or(&text);
    PathBuf::from(stripped)
}

fn fixture_child_args() -> Vec<String> {
    vec![
        "--exact".into(),
        "runtime::service_supervisor::tests::fixture_entry".into(),
        "--ignored".into(),
        "--nocapture".into(),
        "--test-threads=1".into(),
    ]
}

fn spawn_inert_fixture() -> std::process::Child {
    let mut command = ProcessCommand::new(canon_plain(&std::env::current_exe().unwrap()));
    command
        .args(fixture_child_args())
        .env("PM_SERVICE_FIXTURE", "inert")
        .env("PM_SERVICE_FIXTURE_LINGER_MS", "5000")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command.spawn().expect("spawn unrelated inert fixture")
}

impl Drop for TempPackage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn base_policy() -> ServicePolicy {
    ServicePolicy {
        auto_start: false,
        ready_timeout_seconds: 60,
        max_restarts: 3,
        restart_backoff_seconds: vec![1, 2],
        auto_restart_enabled: false,
        stable_reset_seconds: 60,
        stop_grace_seconds: 5,
    }
}

fn policy_with(auto: bool, max_restarts: u32, backoff: &[u64]) -> ServicePolicy {
    ServicePolicy {
        auto_restart_enabled: auto,
        max_restarts,
        restart_backoff_seconds: backoff.to_vec(),
        ..base_policy()
    }
}

struct Harness {
    env: TempEnv,
    _pkg: TempPackage,
    registration_id: String,
    clock: Arc<TestClock>,
    factory: Arc<FakeFactory>,
    notifications: Arc<Mutex<Vec<ServiceNotificationRequest>>>,
    service: ServiceService,
}

impl Harness {
    fn new(label: &str, policy: ServicePolicy) -> Self {
        Self::with_components(label, policy, |components| components)
    }

    fn new_with_wait_budget(
        label: &str,
        policy: ServicePolicy,
        wait_budget: StdDuration,
    ) -> Self {
        Self::with_components(label, policy, move |components| {
            components.with_wait_budget(wait_budget)
        })
    }

    fn with_components(
        label: &str,
        policy: ServicePolicy,
        customize: impl FnOnce(ServiceComponents) -> ServiceComponents,
    ) -> Self {
        let env = TempEnv::new(label);
        let pkg = TempPackage::service(label);
        let record = RegistrationService::new(&env.db)
            .register(
                RegisterRequest::new(&pkg.root)
                    .with_trust_confirmed(true)
                    .with_service_policy(policy),
            )
            .unwrap_or_else(|error| panic!("register {label}: {error}"));
        let clock = Arc::new(TestClock::new(t0()));
        let factory = Arc::new(FakeFactory::new());
        let components = customize(
            ServiceComponents::new()
                .with_clock(clock.clone() as Arc<dyn ServiceClock>)
                .with_factory(factory.clone() as Arc<dyn ServiceProcessFactory>),
        );
        let service = ServiceService::new(env.db.clone(), &env.data_dir, components);
        let notifications = Arc::new(Mutex::new(Vec::new()));
        let sink = notifications.clone();
        service.add_notification_listener(Arc::new(move |request| {
            sink.lock().unwrap().push(request.clone());
        }));
        Self {
            env,
            _pkg: pkg,
            registration_id: record.id,
            clock,
            factory,
            notifications,
            service,
        }
    }

    fn snapshot(&self) -> ServiceSnapshot {
        self.service
            .snapshot(&self.registration_id)
            .unwrap()
            .expect("supervisor snapshot")
    }

    fn wait_state(&self, expected: ServiceState) -> ServiceSnapshot {
        wait_until(format!("state {expected:?}"), || {
            let snapshot = self.snapshot();
            if snapshot.state == expected {
                Some(snapshot)
            } else {
                None
            }
        })
    }

    fn wait_launch_count(&self, expected: usize) -> ServiceSnapshot {
        wait_until(format!("launch count {expected}"), || {
            let count = self.factory.launch_count();
            if count == expected {
                Some(self.snapshot())
            } else {
                None
            }
        })
    }

    fn notifications(&self) -> Vec<ServiceNotificationRequest> {
        self.notifications.lock().unwrap().clone()
    }
}

fn wait_until<T>(label: String, condition: impl FnMut() -> Option<T>) -> T {
    wait_until_within(label, StdDuration::from_secs(10), condition)
}

fn wait_until_within<T>(
    label: String,
    timeout: StdDuration,
    mut condition: impl FnMut() -> Option<T>,
) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = condition() {
            return value;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for {label}");
        }
        std::thread::sleep(StdDuration::from_millis(5));
    }
}

fn spawn_restart(
    service: ServiceService,
    registration_id: String,
) -> (
    mpsc::Receiver<Result<ServiceSnapshot, ServiceError>>,
    std::thread::JoinHandle<()>,
) {
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let _ = tx.send(service.restart(&registration_id));
    });
    (rx, handle)
}

/// Spawns a restart that explicitly drops the last `ServiceService` before
/// signalling completion, so tests can assert Drop itself is bounded. If
/// Drop hangs, the receiver timeout lets the test release barriers and
/// fail finitely instead of hanging the suite.
fn spawn_restart_and_drop(
    service: ServiceService,
    registration_id: String,
) -> (
    mpsc::Receiver<Result<ServiceSnapshot, ServiceError>>,
    mpsc::Receiver<()>,
    std::thread::JoinHandle<()>,
) {
    let (result_tx, result_rx) = mpsc::channel();
    let (done_tx, done_rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let result = service.restart(&registration_id);
        let _ = result_tx.send(result);
        drop(service);
        let _ = done_tx.send(());
    });
    (result_rx, done_rx, handle)
}

struct RealFixtureHarness {
    env: TempEnv,
    _pkg: TempPackage,
    registration_id: String,
    service: ServiceService,
    notifications: Arc<Mutex<Vec<ServiceNotificationRequest>>>,
}

impl RealFixtureHarness {
    fn new(label: &str, mode: &str, policy: ServicePolicy) -> Self {
        let env = TempEnv::new(label);
        let pkg = TempPackage::service_fixture(label, mode);
        let record = RegistrationService::new(&env.db)
            .register(
                RegisterRequest::new(&pkg.root)
                    .with_trust_confirmed(true)
                    .with_service_policy(policy),
            )
            .unwrap_or_else(|error| panic!("register real fixture {label}: {error}"));
        let service =
            ServiceService::new(env.db.clone(), &env.data_dir, ServiceComponents::new());
        let notifications = Arc::new(Mutex::new(Vec::new()));
        let sink = notifications.clone();
        service.add_notification_listener(Arc::new(move |request| {
            sink.lock().unwrap().push(request.clone());
        }));
        Self {
            env,
            _pkg: pkg,
            registration_id: record.id,
            service,
            notifications,
        }
    }

    fn snapshot(&self) -> ServiceSnapshot {
        self.service
            .snapshot(&self.registration_id)
            .unwrap()
            .expect("supervisor snapshot")
    }

    fn wait_state(&self, expected: ServiceState) -> ServiceSnapshot {
        wait_until(format!("real fixture state {expected:?}"), || {
            let snapshot = self.snapshot();
            if snapshot.state == expected {
                Some(snapshot)
            } else {
                None
            }
        })
    }
}

fn rows(db: &Database, sql: &str) -> Vec<ReadRow> {
    db.read_json(sql, &[]).unwrap()
}

fn count(db: &Database, table: &str) -> i64 {
    rows(db, &format!("SELECT COUNT(*) AS n FROM {table}"))[0]["n"]
        .as_i64()
        .unwrap()
}

fn sessions(db: &Database) -> Vec<ReadRow> {
    rows(db, "SELECT * FROM service_sessions ORDER BY rowid")
}

fn chains(db: &Database) -> Vec<ReadRow> {
    rows(db, "SELECT * FROM recovery_chains ORDER BY rowid")
}

fn activities(db: &Database) -> Vec<ReadRow> {
    rows(db, "SELECT * FROM activities ORDER BY id")
}

fn activity_kinds(db: &Database) -> Vec<String> {
    activities(db)
        .into_iter()
        .filter_map(|row| row.get("kind").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

fn text(row: &ReadRow, key: &str) -> String {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("missing text column {key} in {row:?}"))
        .to_string()
}
