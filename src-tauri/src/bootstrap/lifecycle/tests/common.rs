//! Shared fixtures and helpers for lifecycle tests.

use crate::application::registration_service::{
    RegisterRequest, RegistrationService, ServicePolicy, TaskPolicy,
};
use crate::application::task_service::{
    AttemptJob, Clock, ExecutorError, ExecutorOutcome, RunControl, ScriptExecutor,
};
use crate::bootstrap::lifecycle::{LifecycleComponents, LifecycleConfig};
use crate::infrastructure::db::{Database, ReadRow};
use crate::platform::windows::credentials::{CredentialError, RequestKeyStore, SecretProtector};
use crate::platform::windows::notifications::{
    DesktopNotification, DesktopNotificationSink, NotificationActivation,
};
use crate::platform::windows::SingleInstance;
use crate::runtime::process_supervisor::{CancelReason, StopMode};
use crate::runtime::service_supervisor::{
    ServiceLaunchSpec, ServiceProcessFactory, ServiceProcessHandle, ServiceProcessObserver,
    ServiceProcessOutcome,
};
use chrono::{DateTime, Duration, Utc};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, Instant};
use uuid::Uuid;
pub(super) fn t0() -> DateTime<Utc> {
    "2026-01-01T00:00:00Z".parse().unwrap()
}

pub(super) struct TestClock {
    pub(super) now: Mutex<DateTime<Utc>>,
}

impl TestClock {
    pub(super) fn new(now: DateTime<Utc>) -> Self {
        Self {
            now: Mutex::new(now),
        }
    }

    pub(super) fn advance_secs(&self, secs: i64) {
        *self.now.lock().unwrap() += Duration::seconds(secs);
    }
}

impl Clock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        *self.now.lock().unwrap()
    }
}

pub(super) struct PlainProtector;

impl SecretProtector for PlainProtector {
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, CredentialError> {
        Ok(plaintext.to_vec())
    }

    fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, CredentialError> {
        Ok(ciphertext.to_vec())
    }
}

pub(super) struct TempRoot {
    pub(super) path: PathBuf,
}

impl TempRoot {
    pub(super) fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("pm-lifecycle-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    pub(super) fn data_dir(&self) -> PathBuf {
        self.path.join("data")
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub(super) struct TempPackage {
    pub(super) root: PathBuf,
}

impl TempPackage {
    pub(super) fn task(label: &str) -> Self {
        Self::with_manifest(
            label,
            serde_json::json!({
                "manifestVersion": 1,
                "protocolVersion": "1.0",
                "id": format!("pm.test.lifecycle.{label}"),
                "name": "Lifecycle Task",
                "version": "1.0.0",
                "kind": "task",
                "entry": {
                    "executable": "./run.exe",
                    "args": ["--fixture"],
                    "workingDirectory": "."
                }
            }),
        )
    }

    pub(super) fn service(label: &str) -> Self {
        Self::with_manifest(
            label,
            serde_json::json!({
                "manifestVersion": 1,
                "protocolVersion": "1.0",
                "id": format!("pm.test.lifecycle.{label}"),
                "name": "Lifecycle Service",
                "version": "1.0.0",
                "kind": "service",
                "entry": {
                    "executable": "./run.exe",
                    "args": ["--fixture"],
                    "workingDirectory": "."
                }
            }),
        )
    }

    pub(super) fn with_manifest(label: &str, manifest: Value) -> Self {
        let root =
            std::env::temp_dir().join(format!("pm-lifecycle-pkg-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        fs::write(root.join("run.exe"), b"").unwrap();
        Self { root }
    }

    pub(super) fn corrupt_manifest(&self) {
        fs::write(self.root.join("manifest.json"), b"{ not valid json").unwrap();
    }
}

impl Drop for TempPackage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

pub(super) fn task_policy(
    overlap_policy: &str,
    max_retries: u32,
    retry_interval: u64,
) -> TaskPolicy {
    TaskPolicy {
        timeout_seconds: None,
        max_retries,
        retry_interval_seconds: retry_interval,
        stop_grace_seconds: 5,
        overlap_policy: match overlap_policy {
            "queue_one" => crate::domain::types::OverlapPolicy::QueueOne,
            _ => crate::domain::types::OverlapPolicy::Skip,
        },
        max_parallel_executions: 4,
    }
}

pub(super) fn register_task(
    db: &Database,
    pkg: &TempPackage,
    policy: TaskPolicy,
) -> (String, String) {
    let record = RegistrationService::new(db)
        .register(
            RegisterRequest::new(&pkg.root)
                .with_trust_confirmed(true)
                .with_task_policy(policy),
        )
        .unwrap();
    (
        record.id,
        record.task_definition_id.expect("task definition id"),
    )
}

pub(super) fn register_service(db: &Database, pkg: &TempPackage, policy: ServicePolicy) -> String {
    RegistrationService::new(db)
        .register(
            RegisterRequest::new(&pkg.root)
                .with_trust_confirmed(true)
                .with_service_policy(policy),
        )
        .unwrap()
        .id
}

pub(super) fn auto_start_service_policy() -> ServicePolicy {
    ServicePolicy {
        auto_start: true,
        ..ServicePolicy::default()
    }
}

pub(super) fn rows(db: &Database, sql: &str) -> Vec<ReadRow> {
    db.read_json(sql, &[]).unwrap()
}

pub(super) fn text(row: &ReadRow, key: &str) -> String {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("missing text column {key} in {row:?}"))
        .to_string()
}

pub(super) fn activity_kinds(db: &Database) -> Vec<String> {
    rows(db, "SELECT kind FROM activities ORDER BY id")
        .into_iter()
        .map(|row| text(&row, "kind"))
        .collect()
}

pub(super) fn count(db: &Database, table: &str) -> i64 {
    rows(db, &format!("SELECT COUNT(*) AS n FROM {table}"))[0]["n"]
        .as_i64()
        .unwrap()
}

pub(super) fn wait_until<T>(label: &str, mut condition: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + StdDuration::from_secs(5);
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

#[derive(Default)]
pub(super) struct InstanceBus {
    pub(super) claimed: AtomicBool,
    pub(super) forwarded: Mutex<Vec<String>>,
    pub(super) pending: Mutex<VecDeque<String>>,
}

pub(super) struct FakeSingleInstance {
    pub(super) bus: Arc<InstanceBus>,
}

impl FakeSingleInstance {
    pub(super) fn new(bus: Arc<InstanceBus>) -> Self {
        Self { bus }
    }
}

impl SingleInstance for FakeSingleInstance {
    fn try_acquire_primary(&self) -> Result<bool, String> {
        Ok(!self.bus.claimed.swap(true, Ordering::SeqCst))
    }

    fn forward_activation(&self, activation: &NotificationActivation) -> Result<(), String> {
        let argument = activation.to_argument();
        self.bus.forwarded.lock().unwrap().push(argument.clone());
        self.bus.pending.lock().unwrap().push_back(argument);
        Ok(())
    }

    fn take_forwarded_activations(&self) -> Vec<String> {
        self.bus
            .pending
            .lock()
            .unwrap()
            .drain(..)
            .collect::<Vec<_>>()
    }
}

pub(super) struct FakeSink {
    pub(super) shown: Mutex<Vec<DesktopNotification>>,
    pub(super) gate: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
}

impl FakeSink {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            shown: Mutex::new(Vec::new()),
            gate: Mutex::new(None),
        })
    }

    pub(super) fn install_gate(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        *self.gate.lock().unwrap() = Some((entered_tx, release_rx));
        (entered_rx, release_tx)
    }

    pub(super) fn shown(&self) -> Vec<DesktopNotification> {
        self.shown.lock().unwrap().clone()
    }
}

impl DesktopNotificationSink for FakeSink {
    fn show(&self, notification: &DesktopNotification) -> Result<(), String> {
        let gate = self.gate.lock().unwrap().take();
        if let Some((entered, release)) = gate {
            let _ = entered.send(());
            let _ = release.recv();
        }
        self.shown.lock().unwrap().push(notification.clone());
        Ok(())
    }
}

pub(super) type TerminateBarrier = Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>;

#[derive(Clone)]
pub(super) struct FakeServiceProcessShared {
    pub(super) pid: u32,
    pub(super) spec: ServiceLaunchSpec,
    #[allow(dead_code)] // 测试支撑：观察者字段保留用于假进程夹具完整性
    pub(super) observer: ServiceProcessObserver,
    pub(super) state: Arc<Mutex<FakeServiceProcessState>>,
    pub(super) finish_barrier: Arc<Mutex<TerminateBarrier>>,
}

pub(super) struct FakeServiceProcessState {
    pub(super) exited: bool,
    pub(super) exit_code: i64,
    pub(super) forced: bool,
    pub(super) cancel_reasons: Vec<CancelReason>,
}

pub(super) struct FakeServiceProcess {
    pub(super) shared: FakeServiceProcessShared,
}

impl ServiceProcessHandle for FakeServiceProcess {
    fn pid(&self) -> u32 {
        self.shared.pid
    }

    fn wait_for_exit(&mut self, _timeout: StdDuration) -> Result<Option<i64>, String> {
        let state = self.shared.state.lock().unwrap();
        Ok(state.exited.then_some(state.exit_code))
    }

    fn request_cancel(&mut self, reason: CancelReason) -> Result<(), String> {
        let mut state = self.shared.state.lock().unwrap();
        state.cancel_reasons.push(reason);
        if !state.exited {
            state.exited = true;
            state.exit_code = 0;
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<ServiceProcessOutcome, String> {
        let gate = self.shared.finish_barrier.lock().unwrap().take();
        if let Some((entered, release)) = gate {
            let _ = entered.send(());
            let _ = release.recv();
        }
        let mut state = self.shared.state.lock().unwrap();
        if !state.exited {
            state.exited = true;
            state.exit_code = 0;
            state.forced = true;
        }
        Ok(ServiceProcessOutcome {
            exit_code: state.exit_code,
            stop_mode: if state.forced {
                Some(StopMode::Terminated)
            } else {
                Some(StopMode::Graceful)
            },
            logging_degraded: false,
            log_truncated: false,
        })
    }

    fn force_terminate(&mut self) -> Result<ServiceProcessOutcome, String> {
        let gate = self.shared.finish_barrier.lock().unwrap().take();
        if let Some((entered, release)) = gate {
            let _ = entered.send(());
            let _ = release.recv();
        }
        let mut state = self.shared.state.lock().unwrap();
        if !state.exited {
            state.exited = true;
            state.exit_code = 0xC000_013A;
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

pub(super) struct FakeServiceFactory {
    pub(super) next_pid: AtomicU32,
    pub(super) processes: Mutex<Vec<FakeServiceProcessShared>>,
}

impl FakeServiceFactory {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            next_pid: AtomicU32::new(7000),
            processes: Mutex::new(Vec::new()),
        })
    }

    pub(super) fn process_for_session(&self, session_id: &str) -> FakeServiceProcessShared {
        self.processes
            .lock()
            .unwrap()
            .iter()
            .find(|process| process.spec.session_id == session_id)
            .cloned()
            .expect("fake service process for session")
    }
}

impl ServiceProcessFactory for FakeServiceFactory {
    fn launch(
        &self,
        spec: ServiceLaunchSpec,
        observer: ServiceProcessObserver,
    ) -> Result<Box<dyn ServiceProcessHandle>, String> {
        let pid = self.next_pid.fetch_add(1, Ordering::SeqCst);
        let shared = FakeServiceProcessShared {
            pid,
            spec,
            observer,
            state: Arc::new(Mutex::new(FakeServiceProcessState {
                exited: false,
                exit_code: 0,
                forced: false,
                cancel_reasons: Vec::new(),
            })),
            finish_barrier: Arc::new(Mutex::new(None)),
        };
        self.processes.lock().unwrap().push(shared.clone());
        Ok(Box::new(FakeServiceProcess { shared }))
    }
}

pub(super) enum TaskBehavior {
    #[allow(dead_code)] // 测试支撑：立即成功变体保留用于行为矩阵扩展
    ImmediateSuccess,
    ImmediateFailure,
    WaitCancel {
        started: mpsc::Sender<()>,
    },
    BlockIgnoreCancel {
        started: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
    },
}

pub(super) struct ScriptedExecutor {
    pub(super) behaviors: Mutex<HashMap<String, TaskBehavior>>,
}

impl ScriptedExecutor {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            behaviors: Mutex::new(HashMap::new()),
        })
    }

    pub(super) fn set_behavior(&self, task_id: &str, behavior: TaskBehavior) {
        self.behaviors
            .lock()
            .unwrap()
            .insert(task_id.to_string(), behavior);
    }
}

impl ScriptExecutor for ScriptedExecutor {
    fn execute(
        &self,
        job: AttemptJob,
        control: Arc<RunControl>,
        on_started: &(dyn Fn() + Send + Sync),
    ) -> Result<ExecutorOutcome, ExecutorError> {
        let behavior = self.behaviors.lock().unwrap().remove(&job.task_id);
        on_started();
        match behavior {
            Some(TaskBehavior::ImmediateSuccess) | None => {
                Ok(ExecutorOutcome::Exited { exit_code: 0 })
            }
            Some(TaskBehavior::ImmediateFailure) => Ok(ExecutorOutcome::Exited { exit_code: 1 }),
            Some(TaskBehavior::WaitCancel { started }) => {
                let _ = started.send(());
                loop {
                    if control.cancel_reason().is_some() {
                        return Ok(ExecutorOutcome::Exited { exit_code: 0 });
                    }
                    std::thread::sleep(StdDuration::from_millis(5));
                }
            }
            Some(TaskBehavior::BlockIgnoreCancel { started, release }) => {
                let _ = started.send(());
                let _ = release
                    .lock()
                    .unwrap()
                    .recv_timeout(StdDuration::from_secs(10));
                Ok(ExecutorOutcome::Exited { exit_code: 0 })
            }
        }
    }
}

pub(super) fn components(
    clock: Arc<TestClock>,
    single_instance: Arc<dyn SingleInstance>,
    sink: Arc<FakeSink>,
    executor: Arc<ScriptedExecutor>,
    factory: Arc<FakeServiceFactory>,
    data_dir: &Path,
) -> LifecycleComponents {
    LifecycleComponents::production(data_dir)
        .with_clock(clock)
        .with_single_instance(single_instance)
        .with_notification_sink(sink)
        .with_task_executor(executor)
        .with_service_factory(factory)
        .with_key_store(Arc::new(RequestKeyStore::with_protector(
            data_dir.join("request_dedup.key"),
            Arc::new(PlainProtector),
        )))
}

pub(super) fn quiet_config(data_dir: &Path) -> LifecycleConfig {
    LifecycleConfig::new(data_dir)
        .with_scheduler_auto_tick(false)
        .with_activation_auto_poll(false)
}
