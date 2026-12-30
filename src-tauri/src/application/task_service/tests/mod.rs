pub(super) use super::*;
pub(super) use crate::application::registration_service::{
    RegisterRequest, RegistrationService, TaskPolicy,
};
pub(super) use crate::application::request_repository::{
    Principal, RequestReason, RequestReceipt, RequestView, TriggerType,
};
pub(super) use crate::domain::request_state::{RequestOutcome, RequestStatus};
pub(super) use crate::domain::types::{ExecutionState, FailureReason, OverlapPolicy};
pub(super) use crate::platform::windows::credentials::{CredentialError, SecretProtector};
pub(super) use crate::protocol::manifest_loader::{parse_manifest_bytes, HostSupport};
pub(super) use crate::protocol::path_resolver::{resolve_executable, WindowsPathEnv};
pub(super) use chrono::{DateTime, Duration, SecondsFormat, Utc};
pub(super) use rusqlite::params;
pub(super) use serde_json::{json, Map, Value};
pub(super) use std::collections::{BTreeMap, VecDeque};
pub(super) use std::fs;
pub(super) use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
pub(super) use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
pub(super) use std::sync::{Arc, Barrier, Condvar, Mutex};
pub(super) use std::time::{Duration as TestDuration, Instant};
pub(super) use uuid::Uuid;

fn t0() -> DateTime<Utc> {
    "2026-01-01T00:00:00Z".parse().unwrap()
}

fn ts(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Millis, true)
}

struct TempEnv {
    root: PathBuf,
    data_dir: PathBuf,
    db_path: PathBuf,
    key_path: PathBuf,
    db: Arc<Database>,
}

impl TempEnv {
    #[allow(dead_code)] // 测试支撑：构造器保留用于后续用例复用
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!("pm-task-{label}-{}", Uuid::new_v4()));
        let data_dir = root.join("data");
        fs::create_dir_all(&data_dir).unwrap();
        let db_path = data_dir.join("app.db");
        let key_path = data_dir.join("request_dedup.key");
        let db = Arc::new(Database::open_file(&db_path).unwrap());
        Self {
            root,
            data_dir,
            db_path,
            key_path,
            db,
        }
    }

    fn reopen_db(&mut self) {
        self.db = Arc::new(Database::open_file(&self.db_path).unwrap());
    }

    fn key_store(&self) -> Arc<RequestKeyStore> {
        Arc::new(RequestKeyStore::dpapi(&self.key_path))
    }

    fn service(&self, components: TaskComponents) -> TaskService {
        TaskService::with_components(
            self.db.clone(),
            &self.data_dir,
            self.key_store(),
            components,
        )
    }

    fn service_with_key_store(
        &self,
        key_store: Arc<RequestKeyStore>,
        components: TaskComponents,
    ) -> TaskService {
        TaskService::with_components(self.db.clone(), &self.data_dir, key_store, components)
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
    fn with_manifest(label: &str, manifest: &Value) -> Self {
        let root = std::env::temp_dir().join(format!("pm-task-pkg-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        fs::write(root.join("run.exe"), "").unwrap();
        Self { root }
    }

    #[allow(dead_code)] // 测试支撑：当前未被断言使用，保留以便后续测试复用
    fn new(label: &str, manifest_id: &str) -> Self {
        Self::with_manifest(label, &manifest_with_inputs(manifest_id))
    }
}

impl Drop for TempPackage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn manifest_with_inputs(manifest_id: &str) -> Value {
    json!({
        "manifestVersion": 1,
        "protocolVersion": "1.1",
        "id": manifest_id,
        "name": "Test Task",
        "version": "1.0.0",
        "kind": "task",
        "entry": {
            "executable": "./run.exe",
            "args": ["--fixture"],
            "workingDirectory": "."
        },
        "inputs": [
            {"key": "name", "label": "Name", "type": "string"},
            {"key": "count", "label": "Count", "type": "number", "integer": true, "min": 0, "max": 10},
            {"key": "secretToken", "label": "Token", "type": "string", "secret": true}
        ]
    })
}

fn manifest_with_file_input(manifest_id: &str) -> Value {
    json!({
        "manifestVersion": 1,
        "protocolVersion": "1.1",
        "id": manifest_id,
        "name": "File Input Task",
        "version": "1.0.0",
        "kind": "task",
        "entry": {
            "executable": "./run.exe",
            "args": [],
            "workingDirectory": "."
        },
        "inputs": [
            {"key": "source", "label": "Source", "type": "file", "mustExist": true}
        ]
    })
}

fn register_package(
    env: &TempEnv,
    label: &str,
    manifest: Value,
    policy: TaskPolicy,
) -> (TempPackage, String) {
    let pkg = TempPackage::with_manifest(label, &manifest);
    let record = RegistrationService::new(&env.db)
        .register(
            RegisterRequest::new(&pkg.root)
                .with_trust_confirmed(true)
                .with_task_policy(policy),
        )
        .unwrap_or_else(|error| panic!("register {label}: {error}"));
    (pkg, record.id)
}

fn register_task(env: &TempEnv, label: &str, policy: TaskPolicy) -> (TempPackage, String) {
    register_package(
        env,
        label,
        manifest_with_inputs(&format!("pm.test.{label}")),
        policy,
    )
}

fn policy(overlap_policy: OverlapPolicy, max_retries: u32, retry_interval: u64) -> TaskPolicy {
    TaskPolicy {
        timeout_seconds: None,
        max_retries,
        retry_interval_seconds: retry_interval,
        stop_grace_seconds: 10,
        overlap_policy,
        max_parallel_executions: 4,
    }
}

fn parallel_policy(max_parallel: u32, max_retries: u32, retry_interval: u64) -> TaskPolicy {
    TaskPolicy {
        max_parallel_executions: max_parallel,
        ..policy(OverlapPolicy::Parallel, max_retries, retry_interval)
    }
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

    fn set(&self, now: DateTime<Utc>) {
        *self.now.lock().unwrap() = now;
    }

    fn advance_secs(&self, seconds: i64) {
        let mut guard = self.now.lock().unwrap();
        *guard += Duration::seconds(seconds);
    }
}

impl Clock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        *self.now.lock().unwrap()
    }
}

struct TestAuthorizer {
    allowed: AtomicBool,
    allowed_principals: Mutex<Option<Vec<String>>>,
}

impl TestAuthorizer {
    fn new() -> Self {
        Self {
            allowed: AtomicBool::new(true),
            allowed_principals: Mutex::new(None),
        }
    }

    fn set_allowed(&self, allowed: bool) {
        self.allowed.store(allowed, Ordering::SeqCst);
    }

    /// Restrict authorization to these principal IDs (others are denied).
    fn allow_only(&self, principal_ids: &[&str]) {
        *self
            .allowed_principals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            Some(principal_ids.iter().map(|id| (*id).to_string()).collect());
    }

    fn allow_all(&self) {
        *self
            .allowed_principals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }
}

impl TaskAuthorizer for TestAuthorizer {
    fn authorize(&self, principal: &Principal, _registration_id: &str) -> Result<(), TaskError> {
        if !self.allowed.load(Ordering::SeqCst) {
            return Err(TaskError::forbidden("permission denied by test authorizer"));
        }
        let guard = self
            .allowed_principals
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(allowed) = guard.as_ref() {
            if !allowed.iter().any(|id| id == &principal.principal_id) {
                return Err(TaskError::forbidden(format!(
                    "principal `{}` denied by test authorizer",
                    principal.principal_id
                )));
            }
        }
        Ok(())
    }
}

enum Step {
    Immediate(ExecutorOutcome),
    Block,
}

struct ScriptedExecutor {
    steps: Mutex<VecDeque<Step>>,
    calls: AtomicUsize,
    jobs: Mutex<Vec<AttemptJob>>,
    waiting: Mutex<VecDeque<(String, u32, Sender<ExecutorOutcome>)>>,
    entered: Mutex<usize>,
    entered_cv: Condvar,
}

impl ScriptedExecutor {
    fn new(steps: Vec<Step>) -> Self {
        Self {
            steps: Mutex::new(steps.into()),
            calls: AtomicUsize::new(0),
            jobs: Mutex::new(Vec::new()),
            waiting: Mutex::new(VecDeque::new()),
            entered: Mutex::new(0),
            entered_cv: Condvar::new(),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn jobs(&self) -> Vec<AttemptJob> {
        self.jobs.lock().unwrap().clone()
    }

    fn wait_entered(&self, count: usize) {
        let deadline = Instant::now() + TestDuration::from_secs(10);
        let mut entered = self.entered.lock().unwrap();
        while *entered < count {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                panic!(
                    "timed out waiting for {count} executor entries (got {})",
                    *entered
                );
            }
            let (guard, _) = self
                .entered_cv
                .wait_timeout(entered, remaining)
                .unwrap_or_else(|p| p.into_inner());
            entered = guard;
        }
    }

    fn release(&self, execution_id: &str, attempt_no: u32, outcome: ExecutorOutcome) {
        let sender = {
            let mut waiting = self.waiting.lock().unwrap();
            let position = waiting
                .iter()
                .position(|(id, attempt, _)| id == execution_id && *attempt == attempt_no)
                .unwrap_or_else(|| {
                    panic!(
                        "no blocked attempt {execution_id}#{attempt_no}: {:?}",
                        waiting
                            .iter()
                            .map(|(id, attempt, _)| (id.clone(), *attempt))
                            .collect::<Vec<_>>()
                    )
                });
            waiting.remove(position).unwrap().2
        };
        sender.send(outcome).expect("release blocked attempt");
    }
}

impl ScriptExecutor for ScriptedExecutor {
    fn execute(
        &self,
        job: AttemptJob,
        control: Arc<RunControl>,
        on_started: &(dyn Fn() + Send + Sync),
    ) -> Result<ExecutorOutcome, ExecutorError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.jobs.lock().unwrap().push(job.clone());
        on_started();
        let step = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Step::Immediate(ExecutorOutcome::Exited { exit_code: 0 }));
        match step {
            Step::Immediate(outcome) => Ok(outcome),
            Step::Block => {
                let (tx, rx): (Sender<ExecutorOutcome>, Receiver<ExecutorOutcome>) =
                    std::sync::mpsc::channel();
                self.waiting.lock().unwrap().push_back((
                    job.execution_id.clone(),
                    job.attempt_no,
                    tx,
                ));
                {
                    let mut entered = self.entered.lock().unwrap();
                    *entered += 1;
                    self.entered_cv.notify_all();
                }
                loop {
                    match rx.recv_timeout(TestDuration::from_millis(20)) {
                        Ok(outcome) => return Ok(outcome),
                        Err(RecvTimeoutError::Timeout) => {
                            if control.is_cancelled() {
                                let mut waiting = self.waiting.lock().unwrap();
                                waiting.retain(|(id, attempt, _)| {
                                    !(id == &job.execution_id && *attempt == job.attempt_no)
                                });
                                return Ok(ExecutorOutcome::Exited { exit_code: 0 });
                            }
                        }
                        Err(RecvTimeoutError::Disconnected) => {
                            return Ok(ExecutorOutcome::Exited { exit_code: 0 })
                        }
                    }
                }
            }
        }
    }
}

fn components(
    clock: Arc<TestClock>,
    authorizer: Arc<TestAuthorizer>,
    executor: Arc<ScriptedExecutor>,
) -> TaskComponents {
    TaskComponents::new()
        .with_clock(clock)
        .with_authorizer(authorizer)
        .with_executor(executor)
}

fn count(db: &Database, table: &str) -> i64 {
    let rows = db
        .read_json(&format!("SELECT COUNT(*) AS n FROM {table}"), &[])
        .unwrap();
    rows[0]["n"].as_i64().unwrap()
}

fn activity_kinds(db: &Database) -> Vec<String> {
    db.read_json("SELECT kind FROM activities ORDER BY id", &[])
        .unwrap()
        .into_iter()
        .filter_map(|row| row.get("kind").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

fn db_contains(db: &Database, needle: &str) -> bool {
    for table in [
        "task_requests",
        "request_dedup",
        "executions",
        "attempts",
        "activities",
        "structured_events",
        "artifacts",
    ] {
        let rows = db
            .read_json(&format!("SELECT * FROM {table}"), &[])
            .unwrap();
        if serde_json::to_string(&rows).unwrap().contains(needle) {
            return true;
        }
    }
    false
}

fn raw_files_contain(paths: &[PathBuf], needle: &str) -> bool {
    paths.iter().any(|path| {
        fs::read(path)
            .map(|bytes| bytes.windows(needle.len()).any(|w| w == needle.as_bytes()))
            .unwrap_or(false)
    })
}

fn wait_for_execution(
    service: &TaskService,
    execution_id: &str,
    predicate: impl Fn(&ExecutionSnapshot) -> bool,
) -> ExecutionSnapshot {
    let deadline = Instant::now() + TestDuration::from_secs(10);
    loop {
        if let Some(snapshot) = service.get_execution(execution_id).unwrap() {
            if predicate(&snapshot) {
                return snapshot;
            }
        }
        if Instant::now() >= deadline {
            panic!(
                "timed out waiting for execution {execution_id}; last={:?}",
                service.get_execution(execution_id).unwrap()
            );
        }
        std::thread::sleep(TestDuration::from_millis(10));
    }
}

fn wait_for_request(
    service: &TaskService,
    request_id: &str,
    predicate: impl Fn(&RequestView) -> bool,
) -> RequestView {
    let deadline = Instant::now() + TestDuration::from_secs(10);
    loop {
        if let Some(view) = service.get_request(request_id).unwrap() {
            if predicate(&view) {
                return view;
            }
        }
        if Instant::now() >= deadline {
            panic!(
                "timed out waiting for request {request_id}; last={:?}",
                service.get_request(request_id).unwrap()
            );
        }
        std::thread::sleep(TestDuration::from_millis(10));
    }
}

fn started_success() -> Step {
    Step::Immediate(ExecutorOutcome::Exited { exit_code: 0 })
}

fn wait_until_condition(mut condition: impl FnMut() -> bool, label: &str, timeout: TestDuration) {
    let deadline = Instant::now() + timeout;
    loop {
        if condition() {
            return;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for {label}");
        }
        std::thread::sleep(TestDuration::from_millis(10));
    }
}

mod admission;
mod cleanup;
mod execution;
mod race;
mod retry;
