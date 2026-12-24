//! Task request admission, queueing, idempotency and execution/attempt
//! lifecycle (doc/01 §6.2, §6.2.2, §8; doc/02 §10, §13; doc/03 §28).
//!
//! All request decisions for one target are serialized by a per-target lock.
//! Each decision writes the request row, its Execution / queue replacement,
//! Activity rows and the global read-model revision in one
//! `Database::with_write_txn` transaction. Process waits never happen inside
//! a transaction or under a target lock.
#![allow(dead_code)]

use crate::application::request_repository::{
    self as repo, Principal, RequestReason, RequestReceipt, RequestView, TaskRequestRecord,
    TriggerType,
};
use crate::domain::request_state::{RequestOutcome, RequestStatus};
use crate::domain::task_state::{AttemptStateMachine, ExecutionStateMachine};
use crate::domain::types::{
    resolve_trigger, AttemptState, ExecutionState, FailureReason, OverlapPolicy, RetryDecision,
    TaskRetryPolicy, TriggerAction,
};
use crate::protocol::event_parser::ScriptKind;
use crate::infrastructure::db::{Database, DbError};
use crate::platform::windows::credentials::RequestKeyStore;
use crate::protocol::context_builder::{
    build_environment, build_task_context, resolve_task_inputs, ContextBase, ContextPaths,
    ExecutionInput, ExternalCaller, TriggerInput,
};
use crate::protocol::manifest_loader::{
    parse_manifest_bytes, HostSupport, Manifest, Negotiated,
};
use crate::protocol::path_resolver::{
    resolve_executable, resolve_working_directory, ResolvedExecutable, WindowsPathEnv,
};
use crate::runtime::log_writer::{LogQuota, LogWriter};
use crate::runtime::process_supervisor::{
    self, CancelReason as ProcessCancelReason, LaunchSpec,
};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::Sha256;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, Instant};
use uuid::Uuid;
use zeroize::Zeroizing;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskErrorCode {
    InvalidArgument,
    Forbidden,
    TargetNotFound,
    TargetUnavailable,
    InvalidInput,
    Conflict,
    NotFound,
    IdempotencyUnavailable,
    Storage,
    Internal,
}

impl TaskErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidArgument => "invalid_argument",
            Self::Forbidden => "forbidden",
            Self::TargetNotFound => "target_not_found",
            Self::TargetUnavailable => "target_unavailable",
            Self::InvalidInput => "invalid_input",
            Self::Conflict => "conflict",
            Self::NotFound => "not_found",
            Self::IdempotencyUnavailable => "idempotency_unavailable",
            Self::Storage => "storage",
            Self::Internal => "internal",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "invalid_argument" => Some(Self::InvalidArgument),
            "forbidden" => Some(Self::Forbidden),
            "target_not_found" => Some(Self::TargetNotFound),
            "target_unavailable" => Some(Self::TargetUnavailable),
            "invalid_input" => Some(Self::InvalidInput),
            "conflict" => Some(Self::Conflict),
            "not_found" => Some(Self::NotFound),
            "idempotency_unavailable" => Some(Self::IdempotencyUnavailable),
            "storage" => Some(Self::Storage),
            "internal" => Some(Self::Internal),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskError {
    pub code: TaskErrorCode,
    pub message: String,
}

impl TaskError {
    pub fn new(code: TaskErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(TaskErrorCode::InvalidArgument, message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(TaskErrorCode::Forbidden, message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(TaskErrorCode::Conflict, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(TaskErrorCode::NotFound, message)
    }

    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self::new(TaskErrorCode::InvalidInput, message)
    }

    pub fn idempotency_unavailable(message: impl Into<String>) -> Self {
        Self::new(TaskErrorCode::IdempotencyUnavailable, message)
    }
}

impl fmt::Display for TaskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for TaskError {}

impl From<DbError> for TaskError {
    fn from(error: DbError) -> Self {
        Self::new(TaskErrorCode::Storage, error.to_string())
    }
}

fn task_error_to_db(error: TaskError) -> DbError {
    DbError::Msg(format!(
        "TASKERR:{}:{}",
        error.code.as_str(),
        error.message
    ))
}

fn db_error_to_task(error: DbError) -> TaskError {
    if let DbError::Msg(message) = &error {
        if let Some(rest) = message.strip_prefix("TASKERR:") {
            if let Some((code, text)) = rest.split_once(':') {
                if let Some(code) = TaskErrorCode::parse(code) {
                    return TaskError::new(code, text.to_string());
                }
            }
        }
    }
    TaskError::from(error)
}

// ---------------------------------------------------------------------------
// Clock / authorization / executor seams
// ---------------------------------------------------------------------------

pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

pub trait TaskAuthorizer: Send + Sync {
    /// Check the caller's current permission for the target. Called before
    /// idempotency replay at admission and again when a queued request
    /// dequeues (doc/03 §28.1–§28.2).
    fn authorize(&self, principal: &Principal, registration_id: &str) -> Result<(), TaskError>;
}

/// Development default. Production wiring must supply the real capability
/// authorizer (gateway/caller permission matrix).
pub struct AllowAllAuthorizer;

impl TaskAuthorizer for AllowAllAuthorizer {
    fn authorize(&self, _principal: &Principal, _registration_id: &str) -> Result<(), TaskError> {
        Ok(())
    }
}

/// Cancellation state shared between the service and a running attempt.
#[derive(Debug, Default)]
pub struct RunControl {
    reason: AtomicU8,
}

impl RunControl {
    const NONE: u8 = 0;
    const USER: u8 = 1;
    const TIMEOUT: u8 = 2;
    const SHUTDOWN: u8 = 3;
    const RESTART: u8 = 4;

    fn code(reason: ProcessCancelReason) -> u8 {
        match reason {
            ProcessCancelReason::User => Self::USER,
            ProcessCancelReason::Timeout => Self::TIMEOUT,
            ProcessCancelReason::Shutdown => Self::SHUTDOWN,
            ProcessCancelReason::Restart => Self::RESTART,
        }
    }

    fn reason_from_code(code: u8) -> Option<ProcessCancelReason> {
        match code {
            Self::USER => Some(ProcessCancelReason::User),
            Self::TIMEOUT => Some(ProcessCancelReason::Timeout),
            Self::SHUTDOWN => Some(ProcessCancelReason::Shutdown),
            Self::RESTART => Some(ProcessCancelReason::Restart),
            _ => None,
        }
    }

    /// First cancellation reason wins. Returns `true` when this call set it.
    pub fn request_cancel(&self, reason: ProcessCancelReason) -> bool {
        let code = Self::code(reason);
        self.reason
            .compare_exchange(Self::NONE, code, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    pub fn cancel_reason(&self) -> Option<ProcessCancelReason> {
        Self::reason_from_code(self.reason.load(Ordering::SeqCst))
    }

    pub fn is_cancelled(&self) -> bool {
        self.reason.load(Ordering::SeqCst) != Self::NONE
    }
}

/// Frozen launch input for one attempt; built by the service after the
/// attempt row is committed.
#[derive(Debug, Clone)]
pub struct AttemptJob {
    pub execution_id: String,
    pub request_id: String,
    pub registration_id: String,
    pub task_id: String,
    pub attempt_no: u32,
    pub run_id: String,
    pub manifest: Manifest,
    pub negotiated: Negotiated,
    pub resolved_executable: ResolvedExecutable,
    pub args: Vec<String>,
    pub working_dir: PathBuf,
    pub package_dir: PathBuf,
    pub run_dir: PathBuf,
    pub context_file: PathBuf,
    pub cancel_file: PathBuf,
    pub log_file: PathBuf,
    pub environment: BTreeMap<String, String>,
    pub context_json: String,
    pub frozen_inputs: Map<String, Value>,
    pub trigger_type: TriggerType,
    pub timeout_seconds: Option<u64>,
    pub stop_grace_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutorOutcome {
    Exited { exit_code: i64 },
    SpawnFailed { message: String },
    TimedOut,
    Failed { message: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutorError {
    pub message: String,
}

impl ExecutorError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for ExecutorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ExecutorError {}

/// Process execution seam. The production implementation is
/// [`ProcessExecutor`] over `ProcessSupervisor`; tests inject deterministic
/// scripts. `on_started` is called once after the OS process was created.
pub trait ScriptExecutor: Send + Sync {
    fn execute(
        &self,
        job: AttemptJob,
        control: Arc<RunControl>,
        on_started: &(dyn Fn() + Send + Sync),
    ) -> Result<ExecutorOutcome, ExecutorError>;
}

/// Production executor: builds a `LaunchSpec` from the frozen context,
/// spawns the process through the existing supervisor and enforces timeout
/// and external cancellation without holding any database transaction.
pub struct ProcessExecutor;

impl ScriptExecutor for ProcessExecutor {
    fn execute(
        &self,
        job: AttemptJob,
        control: Arc<RunControl>,
        on_started: &(dyn Fn() + Send + Sync),
    ) -> Result<ExecutorOutcome, ExecutorError> {
        let spec = match LaunchSpec::from_resolved(
            &job.resolved_executable,
            &job.args,
            &job.working_dir,
            &job.environment,
            StdDuration::from_secs(job.stop_grace_seconds),
        ) {
            Ok(spec) => spec,
            Err(error) => {
                return Ok(ExecutorOutcome::SpawnFailed {
                    message: error.to_string(),
                })
            }
        };
        let log = LogWriter::open(&job.log_file, LogQuota::default())
            .ok()
            .map(|writer| Arc::new(Mutex::new(writer)));
        let mut process = match process_supervisor::spawn(spec, log, None) {
            Ok(process) => process,
            Err(error) => {
                return Ok(ExecutorOutcome::SpawnFailed {
                    message: error.to_string(),
                })
            }
        };
        on_started();
        let deadline = job
            .timeout_seconds
            .map(|seconds| Instant::now() + StdDuration::from_secs(seconds));
        loop {
            if let Some(reason) = control.cancel_reason() {
                let _ = process.request_cancel(reason);
                return match process.wait() {
                    Ok(outcome) => {
                        if reason == ProcessCancelReason::Timeout {
                            Ok(ExecutorOutcome::TimedOut)
                        } else {
                            Ok(ExecutorOutcome::Exited {
                                exit_code: outcome.exit_code as i64,
                            })
                        }
                    }
                    Err(error) => Ok(ExecutorOutcome::Failed {
                        message: error.to_string(),
                    }),
                };
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                control.request_cancel(ProcessCancelReason::Timeout);
                let _ = process.request_cancel(ProcessCancelReason::Timeout);
                return match process.wait() {
                    Ok(_) => Ok(ExecutorOutcome::TimedOut),
                    Err(error) => Ok(ExecutorOutcome::Failed {
                        message: error.to_string(),
                    }),
                };
            }
            match process.wait_for_exit(StdDuration::from_millis(25)) {
                Ok(Some(_)) => {
                    return match process.wait() {
                        Ok(outcome) => Ok(ExecutorOutcome::Exited {
                            exit_code: outcome.exit_code as i64,
                        }),
                        Err(error) => Ok(ExecutorOutcome::Failed {
                            message: error.to_string(),
                        }),
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    return Ok(ExecutorOutcome::Failed {
                        message: error.to_string(),
                    })
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Public request / snapshot types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct SubmitRequest {
    pub registration_id: String,
    pub trigger_type: TriggerType,
    pub principal: Principal,
    pub inputs: Map<String, Value>,
    pub idempotency_key: Option<String>,
    pub scheduled_at: Option<String>,
}

impl SubmitRequest {
    pub fn new(registration_id: impl Into<String>, principal: Principal) -> Self {
        Self {
            registration_id: registration_id.into(),
            trigger_type: TriggerType::Manual,
            principal,
            inputs: Map::new(),
            idempotency_key: None,
            scheduled_at: None,
        }
    }

    pub fn with_trigger(mut self, trigger_type: TriggerType) -> Self {
        self.trigger_type = trigger_type;
        self
    }

    pub fn with_inputs(mut self, inputs: Map<String, Value>) -> Self {
        self.inputs = inputs;
        self
    }

    pub fn with_input(mut self, key: impl Into<String>, value: Value) -> Self {
        self.inputs.insert(key.into(), value);
        self
    }

    pub fn with_idempotency_key(mut self, key: impl Into<String>) -> Self {
        self.idempotency_key = Some(key.into());
        self
    }

    pub fn with_scheduled_at(mut self, scheduled_at: impl Into<String>) -> Self {
        self.scheduled_at = Some(scheduled_at.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StageInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressInfo {
    pub current: f64,
    pub total: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// `getExecution` snapshot (doc/03 §28.3). Stage/progress are populated by
/// the runtime/watch layer (Task 2.3); this service reports them as null.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionSnapshot {
    pub request_id: String,
    pub execution_id: String,
    pub registration_id: String,
    pub revision: u64,
    pub status: ExecutionState,
    pub attempt: u32,
    pub run_id: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub next_retry_at: Option<String>,
    pub exit_code: Option<i64>,
    pub stage: Option<StageInfo>,
    pub progress: Option<ProgressInfo>,
    /// Internal diagnostic; not part of the Bridge snapshot JSON.
    #[serde(skip)]
    pub failure_reason: Option<FailureReason>,
}

impl ExecutionSnapshot {
    pub fn failure_reason(&self) -> Option<FailureReason> {
        self.failure_reason
    }
}

pub struct TaskComponents {
    pub clock: Arc<dyn Clock>,
    pub authorizer: Arc<dyn TaskAuthorizer>,
    pub executor: Arc<dyn ScriptExecutor>,
    pub host: HostSupport,
}

impl TaskComponents {
    pub fn new() -> Self {
        Self {
            clock: Arc::new(SystemClock),
            authorizer: Arc::new(AllowAllAuthorizer),
            executor: Arc::new(ProcessExecutor),
            host: HostSupport::v1_3_default(),
        }
    }

    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_authorizer(mut self, authorizer: Arc<dyn TaskAuthorizer>) -> Self {
        self.authorizer = authorizer;
        self
    }

    pub fn with_executor(mut self, executor: Arc<dyn ScriptExecutor>) -> Self {
        self.executor = executor;
        self
    }
}

impl Default for TaskComponents {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Internal in-memory snapshots
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct FrozenInput {
    canonical: Zeroizing<Vec<u8>>,
}

impl FrozenInput {
    fn from_resolved(resolved: &Map<String, Value>) -> Result<Self, TaskError> {
        let bytes = serde_json::to_vec(resolved)
            .map_err(|e| TaskError::new(TaskErrorCode::Internal, e.to_string()))?;
        Ok(Self {
            canonical: Zeroizing::new(bytes),
        })
    }

    fn resolved(&self) -> Result<Map<String, Value>, TaskError> {
        serde_json::from_slice(&self.canonical)
            .map_err(|e| TaskError::new(TaskErrorCode::Internal, e.to_string()))
    }
}

#[derive(Clone)]
struct QueuedSnapshot {
    registration_id: String,
    package_generation: i64,
    authorization_revision: i64,
}

struct TaskServiceInner {
    db: Arc<Database>,
    data_dir: PathBuf,
    key_store: Arc<RequestKeyStore>,
    clock: Arc<dyn Clock>,
    authorizer: Arc<dyn TaskAuthorizer>,
    executor: Arc<dyn ScriptExecutor>,
    host: HostSupport,
    target_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    exec_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    frozen: Mutex<HashMap<String, FrozenInput>>,
    queued: Mutex<HashMap<String, QueuedSnapshot>>,
    runtimes: Mutex<HashMap<String, Arc<RunControl>>>,
    revisions: Mutex<HashMap<String, u64>>,
}

/// Cloneable application service handle. All workers hold the shared inner
/// state; no database transaction is ever held across a process wait.
#[derive(Clone)]
pub struct TaskService {
    inner: Arc<TaskServiceInner>,
}

impl TaskService {
    /// Construct the service with the production clock/executor and an
    /// explicit caller authorizer (authorization is never silently bypassed).
    pub fn new(
        db: Arc<Database>,
        data_dir: impl Into<PathBuf>,
        key_store: Arc<RequestKeyStore>,
        authorizer: Arc<dyn TaskAuthorizer>,
    ) -> Self {
        Self::with_components(
            db,
            data_dir,
            key_store,
            TaskComponents::new().with_authorizer(authorizer),
        )
    }

    pub fn with_components(
        db: Arc<Database>,
        data_dir: impl Into<PathBuf>,
        key_store: Arc<RequestKeyStore>,
        components: TaskComponents,
    ) -> Self {
        Self {
            inner: Arc::new(TaskServiceInner {
                db,
                data_dir: data_dir.into(),
                key_store,
                clock: components.clock,
                authorizer: components.authorizer,
                executor: components.executor,
                host: components.host,
                target_locks: Mutex::new(HashMap::new()),
                exec_locks: Mutex::new(HashMap::new()),
                frozen: Mutex::new(HashMap::new()),
                queued: Mutex::new(HashMap::new()),
                runtimes: Mutex::new(HashMap::new()),
                revisions: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub fn submit(&self, request: SubmitRequest) -> Result<RequestReceipt, TaskError> {
        self.inner.submit(request)
    }

    pub fn get_request(&self, request_id: &str) -> Result<Option<RequestView>, TaskError> {
        self.inner.get_request(request_id)
    }

    pub fn get_execution(
        &self,
        execution_id: &str,
    ) -> Result<Option<ExecutionSnapshot>, TaskError> {
        self.inner.get_execution(execution_id)
    }

    pub fn cancel_request(&self, request_id: &str) -> Result<RequestView, TaskError> {
        self.inner.cancel_request(request_id)
    }

    pub fn stop_execution(&self, execution_id: &str) -> Result<ExecutionSnapshot, TaskError> {
        self.inner.stop_execution(execution_id)
    }

    pub fn stop_all(&self) -> Result<Vec<ExecutionSnapshot>, TaskError> {
        self.inner.stop_all()
    }

    pub fn stop_all_for_registration(
        &self,
        registration_id: &str,
    ) -> Result<Vec<ExecutionSnapshot>, TaskError> {
        self.inner.stop_all_for_registration(registration_id)
    }

    /// Start attempts whose retry instant has been reached.
    pub fn process_due_retries(&self) -> Result<usize, TaskError> {
        self.inner.process_due_retries()
    }

    pub fn has_frozen_input(&self, owner_id: &str) -> bool {
        self.inner.has_frozen_input(owner_id)
    }

    pub fn frozen_input_count(&self) -> usize {
        self.inner.frozen_input_count()
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn format_ts(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn validate_idempotency_key(key: &str) -> Result<(), TaskError> {
    let valid = !key.is_empty()
        && key.len() <= 64
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
    if !valid {
        return Err(TaskError::invalid_argument(
            "idempotencyKey must match ^[A-Za-z0-9_-]{1,64}$",
        ));
    }
    Ok(())
}

fn canonical_inputs(inputs: &Map<String, Value>) -> Result<String, TaskError> {
    serde_jcs::to_string(&Value::Object(inputs.clone()))
        .map_err(|error| TaskError::invalid_argument(format!("inputs are not canonical JSON: {error}")))
}

fn hmac_input_hmac(key: &[u8; 32], canonical: &str) -> String {
    type HmacSha256 = Hmac<Sha256>;
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC-SHA256 accepts any key length");
    mac.update(canonical.as_bytes());
    let bytes = mac.finalize().into_bytes();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn redacted_inputs_digest(resolved: &Map<String, Value>) -> String {
    json!({ "keys": resolved.keys().collect::<Vec<_>>() }).to_string()
}

fn cleanup_run_dir(run_dir: &Path) {
    let _ = fs::remove_file(run_dir.join("context.json"));
    let _ = fs::remove_file(run_dir.join("cancel.requested"));
    let _ = fs::remove_dir_all(run_dir);
}

fn trigger_input(request: &TaskRequestRecord) -> Result<TriggerInput, String> {
    let caller = ExternalCaller::new(request.principal_id.clone(), request.principal_id.clone());
    match request.trigger_type {
        TriggerType::Manual => Ok(TriggerInput::Manual),
        TriggerType::Schedule => {
            let raw = request
                .scheduled_at
                .as_deref()
                .ok_or_else(|| "scheduled request has no scheduledAt".to_string())?;
            let scheduled_at = DateTime::parse_from_rfc3339(raw)
                .map_err(|error| format!("invalid scheduledAt: {error}"))?
                .with_timezone(&Utc);
            Ok(TriggerInput::Schedule { scheduled_at })
        }
        TriggerType::Api => Ok(TriggerInput::Api { caller }),
        TriggerType::Mcp => Ok(TriggerInput::Mcp { caller }),
        TriggerType::Plugin => Ok(TriggerInput::Plugin {
            plugin_id: request.principal_id.clone(),
            plugin_name: request.principal_id.clone(),
        }),
    }
}

#[derive(Clone)]
struct PendingLaunch {
    execution_id: String,
    request_id: String,
    task_id: String,
    registration_id: String,
}

#[derive(Clone)]
struct PendingAttempt {
    execution_id: String,
    request_id: String,
    task_id: String,
    registration_id: String,
    attempt_no: u32,
    run_id: String,
    started_at: DateTime<Utc>,
}

enum SubmitTxnResult {
    Started {
        receipt: RequestReceipt,
        frozen: FrozenInput,
        pending: PendingLaunch,
    },
    Enqueued {
        receipt: RequestReceipt,
        frozen: FrozenInput,
        snapshot: QueuedSnapshot,
        replaced_request: Option<String>,
    },
    Skipped {
        receipt: RequestReceipt,
    },
    Replay {
        receipt: RequestReceipt,
    },
}

enum FinishTxn {
    Gone,
    WaitingRetry,
    Terminal { registration_id: String },
}

enum StopTxn {
    Final { registration_id: String },
    Stopping { registration_id: String, changed: bool },
}

enum DequeueTxn {
    None,
    Cancelled { request_id: String },
    Launch {
        pending: PendingLaunch,
        frozen: FrozenInput,
    },
}

// ---------------------------------------------------------------------------
// Service implementation
// ---------------------------------------------------------------------------

impl TaskServiceInner {
    fn target_lock(&self, registration_id: &str) -> Arc<Mutex<()>> {
        let mut map = self
            .target_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.entry(registration_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    fn exec_lock(&self, execution_id: &str) -> Arc<Mutex<()>> {
        let mut map = self
            .exec_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.entry(execution_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    fn execution_revision(&self, execution_id: &str) -> u64 {
        *self
            .revisions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(execution_id)
            .unwrap_or(&0)
    }

    fn bump_execution_revision(&self, execution_id: &str) -> u64 {
        let mut map = self
            .revisions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let value = map.entry(execution_id.to_string()).or_insert(0);
        *value += 1;
        *value
    }

    fn clear_frozen(&self, owner_id: &str) {
        let removed = self
            .frozen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(owner_id);
        drop(removed);
    }

    fn has_frozen_input(&self, owner_id: &str) -> bool {
        self.frozen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(owner_id)
    }

    fn frozen_input_count(&self) -> usize {
        self.frozen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    fn submit(self: &Arc<Self>, request: SubmitRequest) -> Result<RequestReceipt, TaskError> {
        if let Some(key) = &request.idempotency_key {
            validate_idempotency_key(key)?;
        }
        let now = self.clock.now();
        let now_ts = format_ts(now);
        let expires_at = format_ts(now + Duration::hours(24));

        let lock = self.target_lock(&request.registration_id);
        let guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());

        // 1. Identity, permission and target checks precede replay lookup
        //    (doc/03 §28.1-§28.2).
        let target_read = repo::load_target(&self.db, &request.registration_id)
            .map_err(TaskError::from)?
            .ok_or_else(|| {
                TaskError::new(
                    TaskErrorCode::TargetNotFound,
                    format!("task target `{}` was not found", request.registration_id),
                )
            })?;
        if !target_read.is_runnable() {
            return Err(TaskError::new(
                TaskErrorCode::TargetUnavailable,
                format!("task target `{}` is not runnable", request.registration_id),
            ));
        }
        self.authorizer
            .authorize(&request.principal, &request.registration_id)
            .map_err(|error| {
                if error.code == TaskErrorCode::Forbidden {
                    error
                } else {
                    TaskError::forbidden(error.message)
                }
            })?;

        // 2. Protected key material + RFC 8785 canonical input fingerprint.
        let key_material = match &request.idempotency_key {
            Some(_) => {
                let canonical = canonical_inputs(&request.inputs)?;
                let raw_key = self.key_store.load_or_create().map_err(|error| {
                    TaskError::idempotency_unavailable(format!(
                        "request idempotency key is unavailable: {error}"
                    ))
                })?;
                Some(hmac_input_hmac(&raw_key, &canonical))
            }
            None => None,
        };

        // 3. Read-only replay lookup before default merging / overlap decision.
        if let Some(key) = &request.idempotency_key {
            let hmac = key_material.as_ref().expect("key material");
            if let Some(dedup) = repo::find_dedup(
                &self.db,
                &request.principal,
                &request.registration_id,
                key,
            )
            .map_err(TaskError::from)?
            {
                if now_ts < dedup.expires_at {
                    if !constant_time_eq(&dedup.input_hmac, hmac) {
                        return Err(TaskError::conflict(
                            "idempotency key was already used with different inputs",
                        ));
                    }
                    return serde_json::from_str::<RequestReceipt>(&dedup.receipt_json).map_err(
                        |error| {
                            TaskError::new(
                                TaskErrorCode::Storage,
                                format!("stored idempotency receipt is invalid: {error}"),
                            )
                        },
                    );
                }
            }
        }

        // 4. One transaction for dedup recheck, validation, overlap decision,
        //    request row, queue replacement or Execution association,
        //    Activity rows and read-model revision.
        let txn_result = self
            .db
            .with_write_txn(|tx| {
                let target = repo::load_target_tx(tx, &request.registration_id)?
                    .ok_or_else(|| {
                        task_error_to_db(TaskError::new(
                            TaskErrorCode::TargetNotFound,
                            "task target no longer exists",
                        ))
                    })?;
                if !target.is_runnable() {
                    return Err(task_error_to_db(TaskError::new(
                        TaskErrorCode::TargetUnavailable,
                        "task target is not runnable",
                    )));
                }

                if let Some(key) = &request.idempotency_key {
                    let hmac = key_material.as_ref().expect("key material");
                    if let Some(existing) = repo::find_dedup_tx(
                        tx,
                        &request.principal,
                        &request.registration_id,
                        key,
                    )? {
                        if now_ts < existing.expires_at {
                            if !constant_time_eq(&existing.input_hmac, hmac) {
                                return Err(task_error_to_db(TaskError::conflict(
                                    "idempotency key was already used with different inputs",
                                )));
                            }
                            let receipt = serde_json::from_str::<RequestReceipt>(
                                &existing.receipt_json,
                            )
                            .map_err(|error| {
                                DbError::Msg(format!(
                                    "stored idempotency receipt is invalid: {error}"
                                ))
                            })?;
                            return Ok(SubmitTxnResult::Replay { receipt });
                        }
                        repo::delete_dedup_tx(tx, &existing.id)?;
                    }
                }

                let manifest_json = target.manifest_json.as_deref().ok_or_else(|| {
                    task_error_to_db(TaskError::new(
                        TaskErrorCode::TargetUnavailable,
                        "task manifest snapshot is missing",
                    ))
                })?;
                let manifest = parse_manifest_bytes(manifest_json.as_bytes()).map_err(|error| {
                    task_error_to_db(TaskError::new(
                        TaskErrorCode::TargetUnavailable,
                        format!("task manifest is invalid: {}", error.message),
                    ))
                })?;
                if manifest.kind != ScriptKind::Task {
                    return Err(task_error_to_db(TaskError::new(
                        TaskErrorCode::TargetUnavailable,
                        "target is not a task package",
                    )));
                }
                manifest.negotiate(&self.host).map_err(|error| {
                    task_error_to_db(TaskError::new(
                        TaskErrorCode::TargetUnavailable,
                        format!("task manifest is incompatible: {}", error.message),
                    ))
                })?;
                let resolved = resolve_task_inputs(&manifest, &request.inputs).map_err(|error| {
                    task_error_to_db(TaskError::invalid_input(format!(
                        "invalid task inputs: {}",
                        error.message
                    )))
                })?;
                let inputs_digest = redacted_inputs_digest(&resolved);

                let active = repo::active_execution_count_tx(tx, &target.task_id)?;
                let has_queued =
                    repo::queued_request_tx(tx, &request.registration_id)?.is_some();
                let action = resolve_trigger(
                    target.overlap_policy,
                    active,
                    has_queued,
                    target.max_parallel_executions,
                );
                let created_at = now_ts.as_str();
                let updated_at = now_ts.as_str();

                match action {
                    TriggerAction::Run => {
                        let request_id = Uuid::new_v4().to_string();
                        let execution_id = Uuid::new_v4().to_string();
                        let receipt = RequestReceipt::started(&request_id, &execution_id);
                        repo::insert_request_tx(
                            tx,
                            &request_id,
                            &request.registration_id,
                            request.trigger_type,
                            &request.principal,
                            target.package_generation,
                            request.scheduled_at.as_deref(),
                            Some(&inputs_digest),
                            RequestOutcome::Started,
                            RequestStatus::Started,
                            None,
                            created_at,
                            updated_at,
                        )?;
                        repo::insert_execution_tx(
                            tx,
                            &execution_id,
                            &target.task_id,
                            &request_id,
                            ExecutionState::Starting,
                            0,
                            Some(created_at),
                            created_at,
                            updated_at,
                        )?;
                        repo::link_execution_to_request_tx(tx, &request_id, &execution_id, updated_at)?;
                        repo::insert_activity_tx(
                            tx,
                            "request",
                            &request_id,
                            "request_admitted",
                            "Task request admitted",
                            Some(&json!({
                                "registrationId": request.registration_id,
                                "outcome": "started",
                                "executionId": execution_id
                            })),
                            created_at,
                        )?;
                        repo::insert_activity_tx(
                            tx,
                            "execution",
                            &execution_id,
                            "execution_created",
                            "Execution created",
                            Some(&json!({
                                "requestId": request_id,
                                "registrationId": request.registration_id
                            })),
                            created_at,
                        )?;
                        if let Some(key) = &request.idempotency_key {
                            let receipt_json = serde_json::to_string(&receipt)
                                .map_err(|e| DbError::Msg(e.to_string()))?;
                            repo::insert_dedup_tx(
                                tx,
                                &request.principal,
                                &request.registration_id,
                                key,
                                key_material.as_ref().expect("key material"),
                                &receipt_json,
                                &request_id,
                                created_at,
                                &expires_at,
                            )?;
                        }
                        Ok(SubmitTxnResult::Started {
                            receipt,
                            frozen: FrozenInput::from_resolved(&resolved)
                                .map_err(task_error_to_db)?,
                            pending: PendingLaunch {
                                execution_id,
                                request_id,
                                task_id: target.task_id.clone(),
                                registration_id: request.registration_id.clone(),
                            },
                        })
                    }
                    TriggerAction::RecordSkipped { reason } => {
                        let request_id = Uuid::new_v4().to_string();
                        let receipt = RequestReceipt::skipped(&request_id);
                        let reason = RequestReason::from(reason);
                        repo::insert_request_tx(
                            tx,
                            &request_id,
                            &request.registration_id,
                            request.trigger_type,
                            &request.principal,
                            target.package_generation,
                            request.scheduled_at.as_deref(),
                            Some(&inputs_digest),
                            RequestOutcome::Skipped,
                            RequestStatus::Skipped,
                            Some(reason),
                            created_at,
                            updated_at,
                        )?;
                        repo::insert_activity_tx(
                            tx,
                            "request",
                            &request_id,
                            "request_skipped",
                            "Task request skipped",
                            Some(&json!({
                                "registrationId": request.registration_id,
                                "reason": reason.as_str()
                            })),
                            created_at,
                        )?;
                        if let Some(key) = &request.idempotency_key {
                            let receipt_json = serde_json::to_string(&receipt)
                                .map_err(|e| DbError::Msg(e.to_string()))?;
                            repo::insert_dedup_tx(
                                tx,
                                &request.principal,
                                &request.registration_id,
                                key,
                                key_material.as_ref().expect("key material"),
                                &receipt_json,
                                &request_id,
                                created_at,
                                &expires_at,
                            )?;
                        }
                        Ok(SubmitTxnResult::Skipped { receipt })
                    }
                    TriggerAction::Enqueue { replaces } => {
                        let replaced_request = if replaces {
                            match repo::queued_request_tx(tx, &request.registration_id)? {
                                Some(old) => {
                                    if !repo::transition_request_status_tx(
                                        tx,
                                        &old.id,
                                        RequestStatus::Queued,
                                        RequestStatus::Replaced,
                                        None,
                                        updated_at,
                                    )? {
                                        return Err(DbError::Msg(
                                            "queued request changed during replacement".into(),
                                        ));
                                    }
                                    repo::insert_activity_tx(
                                        tx,
                                        "request",
                                        &old.id,
                                        "request_replaced",
                                        "Queued request replaced",
                                        Some(&json!({
                                            "registrationId": request.registration_id
                                        })),
                                        created_at,
                                    )?;
                                    Some(old.id)
                                }
                                None => None,
                            }
                        } else {
                            None
                        };
                        let request_id = Uuid::new_v4().to_string();
                        let receipt = RequestReceipt::queued(&request_id);
                        repo::insert_request_tx(
                            tx,
                            &request_id,
                            &request.registration_id,
                            request.trigger_type,
                            &request.principal,
                            target.package_generation,
                            request.scheduled_at.as_deref(),
                            Some(&inputs_digest),
                            RequestOutcome::Queued,
                            RequestStatus::Queued,
                            None,
                            created_at,
                            updated_at,
                        )?;
                        repo::insert_activity_tx(
                            tx,
                            "request",
                            &request_id,
                            "request_queued",
                            "Task request queued",
                            Some(&json!({
                                "registrationId": request.registration_id
                            })),
                            created_at,
                        )?;
                        if let Some(key) = &request.idempotency_key {
                            let receipt_json = serde_json::to_string(&receipt)
                                .map_err(|e| DbError::Msg(e.to_string()))?;
                            repo::insert_dedup_tx(
                                tx,
                                &request.principal,
                                &request.registration_id,
                                key,
                                key_material.as_ref().expect("key material"),
                                &receipt_json,
                                &request_id,
                                created_at,
                                &expires_at,
                            )?;
                        }
                        Ok(SubmitTxnResult::Enqueued {
                            receipt,
                            frozen: FrozenInput::from_resolved(&resolved)
                                .map_err(task_error_to_db)?,
                            snapshot: QueuedSnapshot {
                                registration_id: request.registration_id.clone(),
                                package_generation: target.package_generation,
                                authorization_revision: target.authorization_revision,
                            },
                            replaced_request,
                        })
                    }
                }
            })
            .map_err(db_error_to_task)?;

        // 5. Memory snapshots are published only after a successful commit;
        //    process launch happens after the target lock is released.
        drop(guard);
        match txn_result {
            SubmitTxnResult::Replay { receipt } | SubmitTxnResult::Skipped { receipt } => {
                Ok(receipt)
            }
            SubmitTxnResult::Enqueued {
                receipt,
                frozen,
                snapshot,
                replaced_request,
            } => {
                if let Some(old_request) = replaced_request {
                    self.clear_frozen(&old_request);
                    self.queued
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .remove(&old_request);
                }
                self.frozen
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(receipt.request_id.clone(), frozen);
                self.queued
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(receipt.request_id.clone(), snapshot);
                Ok(receipt)
            }
            SubmitTxnResult::Started {
                receipt,
                frozen,
                pending,
            } => {
                self.frozen
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(pending.execution_id.clone(), frozen);
                self.bump_execution_revision(&pending.execution_id);
                self.launch_attempt(pending);
                Ok(receipt)
            }
        }
    }

    fn get_request(&self, request_id: &str) -> Result<Option<RequestView>, TaskError> {
        Ok(repo::load_request(&self.db, request_id)
            .map_err(TaskError::from)?
            .map(|record| record.view()))
    }

    fn get_execution(
        &self,
        execution_id: &str,
    ) -> Result<Option<ExecutionSnapshot>, TaskError> {
        let rows = self
            .db
            .read_json(
                "SELECT e.id AS execution_id, e.request_id AS request_id,
                        t.registration_id AS registration_id, e.state AS state,
                        e.attempt_count AS attempt_count, e.started_at AS started_at,
                        e.finished_at AS finished_at, e.next_retry_at AS next_retry_at,
                        e.exit_code AS exit_code, e.failure_reason AS failure_reason,
                        (SELECT a.id FROM attempts a
                         WHERE a.execution_id = e.id
                         ORDER BY a.attempt_no DESC LIMIT 1) AS run_id
                 FROM executions e
                 JOIN task_definitions t ON t.id = e.task_id
                 WHERE e.id = ?1",
                &[&execution_id],
            )
            .map_err(TaskError::from)?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        let text = |key: &str| -> Result<String, TaskError> {
            row.get(key)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| {
                    TaskError::new(
                        TaskErrorCode::Storage,
                        format!("execution snapshot field `{key}` is missing"),
                    )
                })
        };
        let opt_text = |key: &str| -> Option<String> {
            row.get(key).and_then(Value::as_str).map(str::to_owned)
        };
        let state = repo::parse_execution_state(&text("state")?)
            .map_err(|error| TaskError::new(TaskErrorCode::Storage, error.to_string()))?;
        let failure_reason = match opt_text("failure_reason") {
            Some(raw) => Some(
                repo::parse_failure_reason(&raw)
                    .map_err(|error| TaskError::new(TaskErrorCode::Storage, error.to_string()))?,
            ),
            None => None,
        };
        let attempt = row
            .get("attempt_count")
            .and_then(Value::as_i64)
            .and_then(|value| u32::try_from(value).ok())
            .unwrap_or(0);
        Ok(Some(ExecutionSnapshot {
            request_id: text("request_id")?,
            execution_id: text("execution_id")?,
            registration_id: text("registration_id")?,
            revision: self.execution_revision(execution_id),
            status: state,
            attempt,
            run_id: opt_text("run_id"),
            started_at: opt_text("started_at"),
            finished_at: opt_text("finished_at"),
            next_retry_at: opt_text("next_retry_at"),
            exit_code: row.get("exit_code").and_then(Value::as_i64),
            stage: None,
            progress: None,
            failure_reason,
        }))
    }

    fn cancel_request(
        self: &Arc<Self>,
        request_id: &str,
    ) -> Result<RequestView, TaskError> {
        let record = repo::load_request(&self.db, request_id)
            .map_err(TaskError::from)?
            .ok_or_else(|| {
                TaskError::not_found(format!("request `{request_id}` was not found"))
            })?;
        let lock = self.target_lock(&record.registration_id);
        let guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let record = repo::load_request(&self.db, request_id)
            .map_err(TaskError::from)?
            .ok_or_else(|| {
                TaskError::not_found(format!("request `{request_id}` was not found"))
            })?;
        match record.status {
            RequestStatus::Cancelled => return Ok(record.view()),
            RequestStatus::Queued => {}
            other => {
                return Err(TaskError::conflict(format!(
                    "request `{request_id}` in status {other:?} cannot be cancelled"
                )))
            }
        }
        let now_ts = format_ts(self.clock.now());
        let updated = self
            .db
            .with_write_txn(|tx| {
                let Some(current) = repo::load_request_tx(tx, request_id)? else {
                    return Err(task_error_to_db(TaskError::not_found(format!(
                        "request `{request_id}` was not found"
                    ))));
                };
                if current.status == RequestStatus::Cancelled {
                    return Ok(current);
                }
                if current.status != RequestStatus::Queued {
                    return Err(task_error_to_db(TaskError::conflict(format!(
                        "request `{request_id}` is no longer queued"
                    ))));
                }
                if !repo::transition_request_status_tx(
                    tx,
                    request_id,
                    RequestStatus::Queued,
                    RequestStatus::Cancelled,
                    Some(RequestReason::User),
                    &now_ts,
                )? {
                    return Err(task_error_to_db(TaskError::conflict(
                        "request is no longer queued",
                    )));
                }
                repo::insert_activity_tx(
                    tx,
                    "request",
                    request_id,
                    "request_cancelled",
                    "Queued request cancelled",
                    Some(&json!({
                        "registrationId": current.registration_id,
                        "reason": "user"
                    })),
                    &now_ts,
                )?;
                let mut next = current;
                next.status = RequestStatus::Cancelled;
                next.reason = Some(RequestReason::User);
                next.updated_at = now_ts.clone();
                Ok(next)
            })
            .map_err(db_error_to_task)?;
        drop(guard);
        self.clear_frozen(request_id);
        self.queued
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(request_id);
        Ok(updated.view())
    }

    fn stop_execution(
        self: &Arc<Self>,
        execution_id: &str,
    ) -> Result<ExecutionSnapshot, TaskError> {
        self.stop_execution_inner(execution_id)
    }

    fn stop_execution_inner(
        self: &Arc<Self>,
        execution_id: &str,
    ) -> Result<ExecutionSnapshot, TaskError> {
        let lock = self.exec_lock(execution_id);
        let guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let now_ts = format_ts(self.clock.now());
        let outcome = self
            .db
            .with_write_txn(|tx| {
                let Some(mut execution) = repo::load_execution_tx(tx, execution_id)? else {
                    return Err(task_error_to_db(TaskError::not_found(format!(
                        "execution `{execution_id}` was not found"
                    ))));
                };
                if execution.state.is_terminal() {
                    return Err(task_error_to_db(TaskError::conflict(format!(
                        "execution `{execution_id}` already finished"
                    ))));
                }
                let registration_id: String = tx.query_row(
                    "SELECT t.registration_id FROM executions e
                     JOIN task_definitions t ON t.id = e.task_id
                     WHERE e.id = ?1",
                    rusqlite::params![execution_id],
                    |row| row.get(0),
                )?;
                let control = self
                    .runtimes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .get(execution_id)
                    .cloned();
                let immediate_final = execution.state == ExecutionState::WaitingRetry
                    || (execution.state == ExecutionState::Starting
                        && execution.attempt_count == 0
                        && control.is_none());
                if immediate_final {
                    let mut machine = ExecutionStateMachine::from_state(execution.state);
                    machine
                        .transition(ExecutionState::Cancelled)
                        .map_err(|error| DbError::Msg(error.to_string()))?;
                    execution.state = ExecutionState::Cancelled;
                    execution.finished_at = Some(now_ts.clone());
                    execution.next_retry_at = None;
                    execution.failure_reason = Some(FailureReason::UserCancelled);
                    execution.updated_at = now_ts.clone();
                    repo::update_execution_tx(tx, execution_id, &execution)?;
                    repo::insert_activity_tx(
                        tx,
                        "execution",
                        execution_id,
                        "execution_cancelled",
                        "Execution cancelled",
                        Some(&json!({
                            "requestId": execution.request_id,
                            "reason": "user"
                        })),
                        &now_ts,
                    )?;
                    return Ok(StopTxn::Final { registration_id });
                }
                if let Some(control) = &control {
                    control.request_cancel(ProcessCancelReason::User);
                }
                let mut changed = false;
                if execution.state != ExecutionState::Stopping {
                    let mut machine = ExecutionStateMachine::from_state(execution.state);
                    machine
                        .transition(ExecutionState::Stopping)
                        .map_err(|error| DbError::Msg(error.to_string()))?;
                    execution.state = ExecutionState::Stopping;
                    execution.updated_at = now_ts.clone();
                    repo::update_execution_tx(tx, execution_id, &execution)?;
                    repo::insert_activity_tx(
                        tx,
                        "execution",
                        execution_id,
                        "execution_stopping",
                        "Execution stopping",
                        Some(&json!({ "requestId": execution.request_id })),
                        &now_ts,
                    )?;
                    changed = true;
                }
                Ok(StopTxn::Stopping {
                    registration_id,
                    changed,
                })
            })
            .map_err(db_error_to_task)?;

        match outcome {
            StopTxn::Final { registration_id } => {
                self.bump_execution_revision(execution_id);
                self.runtimes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(execution_id);
                self.clear_frozen(execution_id);
                drop(guard);
                let snapshot = self.get_execution(execution_id)?.ok_or_else(|| {
                    TaskError::not_found(format!("execution `{execution_id}` was not found"))
                })?;
                if let Err(error) = self.try_dequeue_for_registration(&registration_id) {
                    tracing::error!(%error, "dequeue after stop failed");
                }
                Ok(snapshot)
            }
            StopTxn::Stopping {
                registration_id: _,
                changed,
            } => {
                if changed {
                    self.bump_execution_revision(execution_id);
                }
                let snapshot = self.get_execution(execution_id)?.ok_or_else(|| {
                    TaskError::not_found(format!("execution `{execution_id}` was not found"))
                })?;
                drop(guard);
                Ok(snapshot)
            }
        }
    }

    fn stop_all(self: &Arc<Self>) -> Result<Vec<ExecutionSnapshot>, TaskError> {
        let rows = self
            .db
            .read_json(
                "SELECT DISTINCT registration_id FROM (
                     SELECT registration_id FROM task_requests WHERE status = 'queued'
                     UNION
                     SELECT t.registration_id
                     FROM executions e
                     JOIN task_definitions t ON t.id = e.task_id
                     WHERE e.state IN ('starting', 'running', 'waiting_retry', 'stopping')
                 ) ORDER BY registration_id",
                &[],
            )
            .map_err(TaskError::from)?;
        let registrations: Vec<String> = rows
            .iter()
            .filter_map(|row| {
                row.get("registration_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .collect();
        let mut snapshots = Vec::new();
        for registration_id in registrations {
            snapshots.extend(self.stop_all_for_registration(&registration_id)?);
        }
        Ok(snapshots)
    }

    fn stop_all_for_registration(
        self: &Arc<Self>,
        registration_id: &str,
    ) -> Result<Vec<ExecutionSnapshot>, TaskError> {
        let now_ts = format_ts(self.clock.now());
        let (queued_cancelled, active_ids) = {
            let lock = self.target_lock(registration_id);
            let guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let result = self
                .db
                .with_write_txn(|tx| {
                    let mut cancelled = None;
                    if let Some(queued) = repo::queued_request_tx(tx, registration_id)? {
                        if repo::transition_request_status_tx(
                            tx,
                            &queued.id,
                            RequestStatus::Queued,
                            RequestStatus::Cancelled,
                            Some(RequestReason::User),
                            &now_ts,
                        )? {
                            repo::insert_activity_tx(
                                tx,
                                "request",
                                &queued.id,
                                "request_cancelled",
                                "Queued request cancelled",
                                Some(&json!({
                                    "registrationId": registration_id,
                                    "reason": "user"
                                })),
                                &now_ts,
                            )?;
                            cancelled = Some(queued.id);
                        }
                    }
                    let active = repo::active_execution_ids_tx(tx, registration_id)?;
                    Ok((cancelled, active))
                })
                .map_err(TaskError::from)?;
            drop(guard);
            result
        };
        if let Some(request_id) = queued_cancelled {
            self.clear_frozen(&request_id);
            self.queued
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&request_id);
        }
        let mut snapshots = Vec::new();
        for execution_id in active_ids {
            match self.stop_execution_inner(&execution_id) {
                Ok(snapshot) => snapshots.push(snapshot),
                Err(error) if error.code == TaskErrorCode::Conflict => {}
                Err(error) => return Err(error),
            }
        }
        Ok(snapshots)
    }

    fn process_due_retries(self: &Arc<Self>) -> Result<usize, TaskError> {
        let now_ts = format_ts(self.clock.now());
        let due = repo::due_retry_ids(&self.db, &now_ts).map_err(TaskError::from)?;
        let mut started = 0;
        for (execution_id, request_id, task_id, registration_id) in due {
            let pending = PendingLaunch {
                execution_id,
                request_id,
                task_id,
                registration_id,
            };
            if self.launch_attempt(pending) {
                started += 1;
            }
        }
        Ok(started)
    }

    fn launch_attempt(self: &Arc<Self>, pending: PendingLaunch) -> bool {
        let lock = self.exec_lock(&pending.execution_id);
        let guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = self.clock.now();
        let now_ts = format_ts(now);
        let begin = self.db.with_write_txn(|tx| {
            let Some(mut execution) = repo::load_execution_tx(tx, &pending.execution_id)? else {
                return Ok(None);
            };
            let attempt_no = match execution.state {
                ExecutionState::Starting if execution.attempt_count == 0 => {
                    let mut machine = ExecutionStateMachine::from_state(execution.state);
                    machine
                        .transition(ExecutionState::Running)
                        .map_err(|error| DbError::Msg(error.to_string()))?;
                    execution.attempt_count + 1
                }
                ExecutionState::WaitingRetry => {
                    let mut machine = ExecutionStateMachine::from_state(execution.state);
                    machine
                        .transition(ExecutionState::Running)
                        .map_err(|error| DbError::Msg(error.to_string()))?;
                    execution.attempt_count + 1
                }
                _ => return Ok(None),
            };
            let run_id = Uuid::new_v4().to_string();
            let log_file = self
                .data_dir
                .join("logs")
                .join("tasks")
                .join(&pending.execution_id)
                .join(&run_id)
                .join("run.log");
            let log_path = log_file.to_string_lossy().into_owned();
            let mut attempt_machine = AttemptStateMachine::new();
            attempt_machine
                .transition(AttemptState::Starting)
                .map_err(|error| DbError::Msg(error.to_string()))?;
            let started_at = execution
                .started_at
                .clone()
                .unwrap_or_else(|| now_ts.clone());
            execution.state = ExecutionState::Running;
            execution.attempt_count = attempt_no;
            execution.started_at = Some(started_at);
            execution.finished_at = None;
            execution.next_retry_at = None;
            execution.exit_code = None;
            execution.failure_reason = None;
            execution.summary = None;
            execution.updated_at = now_ts.clone();
            repo::insert_attempt_tx(
                tx,
                &run_id,
                &pending.execution_id,
                attempt_no,
                attempt_machine.state(),
                Some(&now_ts),
                Some(&log_path),
                &now_ts,
                &now_ts,
            )?;
            repo::update_execution_tx(tx, &pending.execution_id, &execution)?;
            repo::insert_activity_tx(
                tx,
                "execution",
                &pending.execution_id,
                "attempt_started",
                "Attempt started",
                Some(&json!({
                    "requestId": pending.request_id,
                    "attempt": attempt_no,
                    "runId": run_id
                })),
                &now_ts,
            )?;
            Ok(Some(PendingAttempt {
                execution_id: pending.execution_id.clone(),
                request_id: pending.request_id.clone(),
                task_id: pending.task_id.clone(),
                registration_id: pending.registration_id.clone(),
                attempt_no,
                run_id,
                started_at: now,
            }))
        });
        let pending_attempt = match begin {
            Ok(Some(attempt)) => attempt,
            Ok(None) => return false,
            Err(error) => {
                tracing::error!(%error, execution_id = %pending.execution_id, "failed to begin attempt");
                return false;
            }
        };
        self.bump_execution_revision(&pending_attempt.execution_id);
        let control = Arc::new(RunControl::default());
        self.runtimes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(pending_attempt.execution_id.clone(), control.clone());
        drop(guard);
        let inner = self.clone();
        let thread_pending = pending_attempt.clone();
        let thread_control = control.clone();
        match std::thread::Builder::new()
            .name(format!("pm-task-attempt-{}", pending_attempt.attempt_no))
            .spawn(move || inner.run_attempt_worker(thread_pending, thread_control))
        {
            Ok(_) => true,
            Err(error) => {
                self.runtimes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&pending_attempt.execution_id);
                self.finish_attempt(
                    &pending_attempt,
                    &control,
                    ExecutorOutcome::SpawnFailed {
                        message: format!("cannot start task worker thread: {error}"),
                    },
                );
                true
            }
        }
    }

    fn run_attempt_worker(
        self: Arc<Self>,
        pending: PendingAttempt,
        control: Arc<RunControl>,
    ) {
        let job = match self.build_attempt_job(&pending) {
            Ok(job) => job,
            Err(message) => {
                self.finish_attempt(
                    &pending,
                    &control,
                    ExecutorOutcome::SpawnFailed { message },
                );
                return;
            }
        };
        if control.is_cancelled() {
            cleanup_run_dir(&job.run_dir);
            self.finish_attempt(
                &pending,
                &control,
                ExecutorOutcome::Exited { exit_code: 0 },
            );
            return;
        }
        let inner_started = self.clone();
        let pending_started = pending.clone();
        let on_started = move || {
            inner_started.mark_attempt_running(&pending_started);
        };
        let outcome = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.executor.execute(job.clone(), control.clone(), &on_started)
        })) {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(error)) => ExecutorOutcome::Failed {
                message: error.message,
            },
            Err(_) => ExecutorOutcome::SpawnFailed {
                message: "script executor panicked".to_string(),
            },
        };
        cleanup_run_dir(&job.run_dir);
        self.finish_attempt(&pending, &control, outcome);
    }

    fn mark_attempt_running(&self, pending: &PendingAttempt) {
        let lock = self.exec_lock(&pending.execution_id);
        let guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let now_ts = format_ts(self.clock.now());
        let changed = self.db.with_write_txn(|tx| {
            let Some(attempt) =
                repo::load_attempt_tx(tx, &pending.execution_id, pending.attempt_no)?
            else {
                return Ok(false);
            };
            if attempt.state.is_terminal() {
                return Ok(false);
            }
            let mut machine = AttemptStateMachine::from_state(attempt.state);
            if attempt.state == AttemptState::Starting {
                machine
                    .transition(AttemptState::Running)
                    .map_err(|error| DbError::Msg(error.to_string()))?;
            } else if attempt.state != AttemptState::Running {
                return Ok(false);
            }
            repo::update_attempt_state_tx(tx, &attempt.id, machine.state(), &now_ts)?;
            repo::insert_activity_tx(
                tx,
                "execution",
                &pending.execution_id,
                "attempt_running",
                "Attempt running",
                Some(&json!({
                    "attempt": pending.attempt_no,
                    "runId": attempt.id
                })),
                &now_ts,
            )?;
            Ok(true)
        });
        drop(guard);
        match changed {
            Ok(true) => {
                self.bump_execution_revision(&pending.execution_id);
            }
            Ok(false) => {}
            Err(error) => {
                tracing::error!(%error, execution_id = %pending.execution_id, "failed to mark attempt running");
            }
        }
    }

    fn build_attempt_job(&self, pending: &PendingAttempt) -> Result<AttemptJob, String> {
        let frozen = self
            .frozen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&pending.execution_id)
            .cloned()
            .ok_or_else(|| "frozen input snapshot is missing".to_string())?;
        let inputs = frozen.resolved().map_err(|error| error.message)?;
        let request = repo::load_request(&self.db, &pending.request_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "request record is missing".to_string())?;
        let target = repo::load_target(&self.db, &pending.registration_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "task target is missing".to_string())?;
        if !target.is_runnable() {
            return Err("task target is no longer runnable".to_string());
        }
        let manifest_json = target
            .manifest_json
            .as_deref()
            .ok_or_else(|| "manifest snapshot is missing".to_string())?;
        let manifest = parse_manifest_bytes(manifest_json.as_bytes()).map_err(|e| e.message)?;
        let negotiated = manifest.negotiate(&self.host).map_err(|e| e.message)?;
        let entry = manifest
            .entry
            .as_ref()
            .ok_or_else(|| "manifest has no task entry".to_string())?;
        let package_dir = PathBuf::from(&target.package_path);
        let resolved_executable = resolve_executable(
            &package_dir,
            &entry.executable,
            &WindowsPathEnv::from_current_process(),
        )
        .map_err(|e| e.message)?;
        let working_dir = resolve_working_directory(&package_dir, &entry.working_directory)
            .map_err(|e| e.message)?;
        let run_id = pending.run_id.clone();
        let run_dir = self.data_dir.join("runs").join(&run_id);
        fs::create_dir_all(&run_dir)
            .map_err(|error| format!("cannot create run directory: {error}"))?;
        let log_dir = self
            .data_dir
            .join("logs")
            .join("tasks")
            .join(&pending.execution_id)
            .join(&run_id);
        let log_file = log_dir.join("run.log");
        let context_file = run_dir.join("context.json");
        let cancel_file = run_dir.join("cancel.requested");
        let registration_uuid = Uuid::parse_str(&pending.registration_id)
            .map_err(|error| format!("invalid registration id: {error}"))?;
        let run_uuid =
            Uuid::parse_str(&run_id).map_err(|error| format!("invalid run id: {error}"))?;
        let execution_uuid = Uuid::parse_str(&pending.execution_id)
            .map_err(|error| format!("invalid execution id: {error}"))?;
        let base = ContextBase::new(
            env!("CARGO_PKG_VERSION"),
            registration_uuid,
            run_uuid,
            pending.started_at,
            "zh-CN",
            "UTC",
            ContextPaths::new(
                package_dir.to_string_lossy().into_owned(),
                run_dir.to_string_lossy().into_owned(),
                log_dir.to_string_lossy().into_owned(),
                cancel_file.to_string_lossy().into_owned(),
            ),
            u32::try_from(target.stop_grace_seconds).unwrap_or(10),
        );
        let trigger = trigger_input(&request)?;
        let context = build_task_context(
            &manifest,
            &negotiated,
            &base,
            &ExecutionInput::new(execution_uuid, pending.attempt_no)
                .with_request_id(pending.request_id.clone()),
            &trigger,
            &inputs,
        )
        .map_err(|error| error.message)?;
        let context_json =
            serde_json::to_string_pretty(&context).map_err(|error| error.to_string())?;
        if let Err(error) = fs::write(&context_file, context_json.as_bytes()) {
            cleanup_run_dir(&run_dir);
            return Err(format!("cannot write context.json: {error}"));
        }
        let environment =
            build_environment(&manifest, &negotiated, &base, &context_file.to_string_lossy());
        let args = entry.args.clone();
        Ok(AttemptJob {
            execution_id: pending.execution_id.clone(),
            request_id: pending.request_id.clone(),
            registration_id: pending.registration_id.clone(),
            task_id: pending.task_id.clone(),
            attempt_no: pending.attempt_no,
            run_id,
            manifest,
            negotiated,
            resolved_executable,
            args,
            working_dir,
            package_dir,
            run_dir,
            context_file,
            cancel_file,
            log_file,
            environment,
            context_json,
            frozen_inputs: inputs,
            trigger_type: request.trigger_type,
            timeout_seconds: target.timeout_seconds,
            stop_grace_seconds: target.stop_grace_seconds,
        })
    }

    fn finish_attempt(
        self: &Arc<Self>,
        pending: &PendingAttempt,
        control: &Arc<RunControl>,
        outcome: ExecutorOutcome,
    ) {
        let lock = self.exec_lock(&pending.execution_id);
        let guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = self.clock.now();
        let now_ts = format_ts(now);
        let execution_id = pending.execution_id.clone();
        let result = self.db.with_write_txn(|tx| {
            let Some(mut execution) = repo::load_execution_tx(tx, &execution_id)? else {
                return Ok(FinishTxn::Gone);
            };
            if execution.state.is_terminal() {
                return Ok(FinishTxn::Gone);
            }
            let Some(mut attempt) =
                repo::load_attempt_tx(tx, &execution_id, pending.attempt_no)?
            else {
                return Ok(FinishTxn::Gone);
            };
            let registration_id = pending.registration_id.clone();

            let exit_code = match &outcome {
                ExecutorOutcome::Exited { exit_code } => Some(*exit_code),
                _ => None,
            };
            let summary = match &outcome {
                ExecutorOutcome::SpawnFailed { message } | ExecutorOutcome::Failed { message } => {
                    Some(message.clone())
                }
                _ => None,
            };
            let (terminal_state, failure_reason) = match control.cancel_reason() {
                Some(ProcessCancelReason::Timeout) => {
                    (AttemptState::TimedOut, FailureReason::TimedOut)
                }
                Some(
                    ProcessCancelReason::User
                    | ProcessCancelReason::Shutdown
                    | ProcessCancelReason::Restart,
                ) => (AttemptState::Cancelled, FailureReason::UserCancelled),
                None => match &outcome {
                    ExecutorOutcome::Exited { exit_code } if *exit_code == 0 => {
                        (AttemptState::Succeeded, FailureReason::NonZeroExit)
                    }
                    ExecutorOutcome::Exited { .. } => {
                        (AttemptState::Failed, FailureReason::NonZeroExit)
                    }
                    ExecutorOutcome::SpawnFailed { .. } => {
                        (AttemptState::Failed, FailureReason::SpawnFailed)
                    }
                    ExecutorOutcome::TimedOut => {
                        (AttemptState::TimedOut, FailureReason::TimedOut)
                    }
                    ExecutorOutcome::Failed { .. } => {
                        (AttemptState::Failed, FailureReason::NonZeroExit)
                    }
                },
            };
            let succeeded = terminal_state == AttemptState::Succeeded;

            let mut attempt_machine = AttemptStateMachine::from_state(attempt.state);
            if attempt.state == AttemptState::Starting
                && matches!(
                    terminal_state,
                    AttemptState::Succeeded | AttemptState::TimedOut
                )
            {
                attempt_machine
                    .transition(AttemptState::Running)
                    .map_err(|error| DbError::Msg(error.to_string()))?;
            }
            attempt_machine
                .transition(terminal_state)
                .map_err(|error| DbError::Msg(error.to_string()))?;
            repo::finish_attempt_tx(
                tx,
                &attempt.id,
                attempt_machine.state(),
                exit_code,
                if succeeded { None } else { Some(failure_reason) },
                summary.as_deref(),
                &now_ts,
                &now_ts,
            )?;
            attempt.state = attempt_machine.state();

            if succeeded {
                let mut machine = ExecutionStateMachine::from_state(execution.state);
                machine
                    .transition(ExecutionState::Succeeded)
                    .map_err(|error| DbError::Msg(error.to_string()))?;
                execution.state = ExecutionState::Succeeded;
                execution.finished_at = Some(now_ts.clone());
                execution.next_retry_at = None;
                execution.exit_code = exit_code;
                execution.failure_reason = None;
                execution.summary = summary;
                execution.updated_at = now_ts.clone();
                repo::update_execution_tx(tx, &execution_id, &execution)?;
                repo::insert_activity_tx(
                    tx,
                    "execution",
                    &execution_id,
                    "execution_succeeded",
                    "Execution succeeded",
                    Some(&json!({
                        "requestId": pending.request_id,
                        "attempt": pending.attempt_no
                    })),
                    &now_ts,
                )?;
                return Ok(FinishTxn::Terminal { registration_id });
            }

            // A stop that landed between classification and completion always
            // wins as a user cancellation (never retried).
            let failure_reason = if execution.state == ExecutionState::Stopping {
                FailureReason::UserCancelled
            } else {
                failure_reason
            };
            let policy = match repo::load_target_tx(tx, &registration_id)? {
                Some(target) => TaskRetryPolicy {
                    timeout_seconds: target.timeout_seconds,
                    max_retries: target.max_retries,
                    retry_interval_seconds: target.retry_interval_seconds,
                    stop_grace_seconds: target.stop_grace_seconds,
                    max_parallel_executions: target.max_parallel_executions,
                },
                None => TaskRetryPolicy {
                    timeout_seconds: None,
                    max_retries: 0,
                    retry_interval_seconds: 30,
                    stop_grace_seconds: 10,
                    max_parallel_executions: 4,
                },
            };
            let decision = policy.decide(pending.attempt_no, failure_reason);
            match decision {
                RetryDecision::Schedule { delay_secs } if execution.state != ExecutionState::Stopping => {
                    let mut machine = ExecutionStateMachine::from_state(execution.state);
                    machine
                        .transition(ExecutionState::WaitingRetry)
                        .map_err(|error| DbError::Msg(error.to_string()))?;
                    let next_retry_at =
                        format_ts(now + Duration::seconds(delay_secs.min(i64::MAX as u64) as i64));
                    execution.state = ExecutionState::WaitingRetry;
                    execution.finished_at = None;
                    execution.next_retry_at = Some(next_retry_at.clone());
                    execution.exit_code = exit_code;
                    execution.failure_reason = Some(failure_reason);
                    execution.summary = summary;
                    execution.updated_at = now_ts.clone();
                    repo::update_execution_tx(tx, &execution_id, &execution)?;
                    repo::insert_activity_tx(
                        tx,
                        "execution",
                        &execution_id,
                        "execution_waiting_retry",
                        "Execution waiting for retry",
                        Some(&json!({
                            "requestId": pending.request_id,
                            "attempt": pending.attempt_no,
                            "failureReason": repo::failure_reason_str(failure_reason),
                            "nextRetryAt": next_retry_at
                        })),
                        &now_ts,
                    )?;
                    Ok(FinishTxn::WaitingRetry)
                }
                decision => {
                    let final_state = match decision {
                        RetryDecision::Finalize { state } => state,
                        RetryDecision::Schedule { .. } => ExecutionState::Cancelled,
                    };
                    let mut machine = ExecutionStateMachine::from_state(execution.state);
                    machine
                        .transition(final_state)
                        .map_err(|error| DbError::Msg(error.to_string()))?;
                    execution.state = final_state;
                    execution.finished_at = Some(now_ts.clone());
                    execution.next_retry_at = None;
                    execution.exit_code = exit_code;
                    execution.failure_reason = Some(failure_reason);
                    execution.summary = summary;
                    execution.updated_at = now_ts.clone();
                    repo::update_execution_tx(tx, &execution_id, &execution)?;
                    let (kind, message) = match final_state {
                        ExecutionState::Failed => ("execution_failed", "Execution failed"),
                        ExecutionState::TimedOut => ("execution_timed_out", "Execution timed out"),
                        ExecutionState::Cancelled => ("execution_cancelled", "Execution cancelled"),
                        ExecutionState::Interrupted => {
                            ("execution_interrupted", "Execution interrupted")
                        }
                        _ => ("execution_finished", "Execution finished"),
                    };
                    repo::insert_activity_tx(
                        tx,
                        "execution",
                        &execution_id,
                        kind,
                        message,
                        Some(&json!({
                            "requestId": pending.request_id,
                            "attempt": pending.attempt_no,
                            "failureReason": repo::failure_reason_str(failure_reason)
                        })),
                        &now_ts,
                    )?;
                    Ok(FinishTxn::Terminal { registration_id })
                }
            }
        });
        drop(guard);

        match result {
            Ok(FinishTxn::Gone) => {}
            Ok(FinishTxn::WaitingRetry) => {
                self.bump_execution_revision(&execution_id);
                self.runtimes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&execution_id);
            }
            Ok(FinishTxn::Terminal { registration_id }) => {
                self.bump_execution_revision(&execution_id);
                self.runtimes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&execution_id);
                self.clear_frozen(&execution_id);
                if let Err(error) = self.try_dequeue_for_registration(&registration_id) {
                    tracing::error!(%error, "dequeue after execution finish failed");
                }
            }
            Err(error) => {
                tracing::error!(%error, execution_id = %execution_id, "failed to finish attempt");
            }
        }
    }

    fn try_dequeue_for_registration(
        self: &Arc<Self>,
        registration_id: &str,
    ) -> Result<(), TaskError> {
        let lock = self.target_lock(registration_id);
        let launch = {
            let guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let outcome = self.dequeue_under_lock(registration_id)?;
            drop(guard);
            outcome
        };
        if let Some(pending) = launch {
            self.launch_attempt(pending);
        }
        Ok(())
    }

    fn dequeue_under_lock(
        &self,
        registration_id: &str,
    ) -> Result<Option<PendingLaunch>, TaskError> {
        let now_ts = format_ts(self.clock.now());
        let outcome = self
            .db
            .with_write_txn(|tx| {
                let Some(queued) = repo::queued_request_tx(tx, registration_id)? else {
                    return Ok(DequeueTxn::None);
                };
                let cancel = |tx: &rusqlite::Transaction<'_>,
                              reason: RequestReason|
                 -> Result<DequeueTxn, DbError> {
                    repo::transition_request_status_tx(
                        tx,
                        &queued.id,
                        RequestStatus::Queued,
                        RequestStatus::Cancelled,
                        Some(reason),
                        &now_ts,
                    )?;
                    repo::insert_activity_tx(
                        tx,
                        "request",
                        &queued.id,
                        "request_cancelled",
                        "Queued request cancelled on dequeue",
                        Some(&json!({
                            "registrationId": registration_id,
                            "reason": reason.as_str()
                        })),
                        &now_ts,
                    )?;
                    Ok(DequeueTxn::Cancelled {
                        request_id: queued.id.clone(),
                    })
                };
                let Some(target) = repo::load_target_tx(tx, registration_id)? else {
                    return cancel(tx, RequestReason::PackageChanged);
                };
                if target.package_generation != queued.package_generation
                    || target.removed_at.is_some()
                    || !target.available
                {
                    return cancel(tx, RequestReason::PackageChanged);
                }
                if !target.trusted {
                    return cancel(tx, RequestReason::AuthorizationChanged);
                }
                let principal = Principal::new(queued.principal_type, queued.principal_id.clone());
                if self.authorizer.authorize(&principal, registration_id).is_err() {
                    return cancel(tx, RequestReason::AuthorizationChanged);
                }
                let snapshot = self
                    .queued
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .get(&queued.id)
                    .cloned();
                let Some(snapshot) = snapshot else {
                    return cancel(tx, RequestReason::ValidationFailed);
                };
                if snapshot.registration_id != registration_id
                    || snapshot.package_generation != target.package_generation
                    || snapshot.authorization_revision != target.authorization_revision
                {
                    return cancel(tx, RequestReason::AuthorizationChanged);
                }
                let frozen = self
                    .frozen
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .get(&queued.id)
                    .cloned();
                let Some(frozen) = frozen else {
                    return cancel(tx, RequestReason::ValidationFailed);
                };
                let resolved = match frozen.resolved() {
                    Ok(resolved) => resolved,
                    Err(_) => return cancel(tx, RequestReason::ValidationFailed),
                };
                let manifest_json = match target.manifest_json.as_deref() {
                    Some(json) => json,
                    None => return cancel(tx, RequestReason::ValidationFailed),
                };
                let manifest = match parse_manifest_bytes(manifest_json.as_bytes()) {
                    Ok(manifest) if manifest.kind == ScriptKind::Task => manifest,
                    _ => return cancel(tx, RequestReason::ValidationFailed),
                };
                if manifest.negotiate(&self.host).is_err() {
                    return cancel(tx, RequestReason::ValidationFailed);
                }
                if resolve_task_inputs(&manifest, &resolved).is_err() {
                    return cancel(tx, RequestReason::ValidationFailed);
                }
                let execution_id = Uuid::new_v4().to_string();
                if !repo::transition_request_status_tx(
                    tx,
                    &queued.id,
                    RequestStatus::Queued,
                    RequestStatus::Started,
                    None,
                    &now_ts,
                )? {
                    return Err(DbError::Msg(
                        "queued request changed during dequeue".to_string(),
                    ));
                }
                repo::insert_execution_tx(
                    tx,
                    &execution_id,
                    &target.task_id,
                    &queued.id,
                    ExecutionState::Starting,
                    0,
                    Some(&now_ts),
                    &now_ts,
                    &now_ts,
                )?;
                repo::link_execution_to_request_tx(tx, &queued.id, &execution_id, &now_ts)?;
                repo::insert_activity_tx(
                    tx,
                    "request",
                    &queued.id,
                    "request_dequeued",
                    "Queued request assigned an execution",
                    Some(&json!({
                        "registrationId": registration_id,
                        "executionId": execution_id
                    })),
                    &now_ts,
                )?;
                repo::insert_activity_tx(
                    tx,
                    "execution",
                    &execution_id,
                    "execution_created",
                    "Execution created",
                    Some(&json!({
                        "requestId": queued.id,
                        "registrationId": registration_id
                    })),
                    &now_ts,
                )?;
                Ok(DequeueTxn::Launch {
                    pending: PendingLaunch {
                        execution_id,
                        request_id: queued.id.clone(),
                        task_id: target.task_id.clone(),
                        registration_id: registration_id.to_string(),
                    },
                    frozen,
                })
            })
            .map_err(db_error_to_task)?;

        match outcome {
            DequeueTxn::None => Ok(None),
            DequeueTxn::Cancelled { request_id } => {
                self.clear_frozen(&request_id);
                self.queued
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&request_id);
                Ok(None)
            }
            DequeueTxn::Launch { pending, frozen } => {
                self.queued
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&pending.request_id);
                self.frozen
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&pending.request_id);
                self.frozen
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(pending.execution_id.clone(), frozen);
                self.bump_execution_revision(&pending.execution_id);
                Ok(Some(pending))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::registration_service::{
        RegisterRequest, RegistrationService, TaskPolicy,
    };
    use crate::platform::windows::credentials::{CredentialError, SecretProtector};
    use rusqlite::params;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use serde_json::json;
    use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
    use std::sync::{Barrier, Condvar};
    use std::time::Duration as TestDuration;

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
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "pm-task-{label}-{}",
                Uuid::new_v4()
            ));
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
            let root = std::env::temp_dir().join(format!(
                "pm-task-pkg-{label}-{}",
                Uuid::new_v4()
            ));
            fs::create_dir_all(&root).unwrap();
            fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
            fs::write(root.join("run.exe"), "").unwrap();
            Self { root }
        }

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
    }

    impl TestAuthorizer {
        fn new() -> Self {
            Self {
                allowed: AtomicBool::new(true),
            }
        }

        fn set_allowed(&self, allowed: bool) {
            self.allowed.store(allowed, Ordering::SeqCst);
        }
    }

    impl TaskAuthorizer for TestAuthorizer {
        fn authorize(&self, _principal: &Principal, _registration_id: &str) -> Result<(), TaskError> {
            if self.allowed.load(Ordering::SeqCst) {
                Ok(())
            } else {
                Err(TaskError::forbidden("permission denied by test authorizer"))
            }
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
                    panic!("timed out waiting for {count} executor entries (got {})", *entered);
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

    // -- Admission / queue / overlap ----------------------------------------

    #[test]
    fn admission_creates_request_execution_activity_and_revision_atomically() {
        let env = TempEnv::new("admit");
        let clock = Arc::new(TestClock::new(t0()));
        let authorizer = Arc::new(TestAuthorizer::new());
        let executor = Arc::new(ScriptedExecutor::new(vec![started_success()]));
        let (_pkg, reg) = register_task(&env, "admit", TaskPolicy::default());
        let service = env.service(components(clock, authorizer, executor.clone()));

        let before = env.db.current_revision().unwrap();
        let receipt = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")))
            .unwrap();
        assert_eq!(receipt.outcome, RequestOutcome::Started);
        let execution_id = receipt.execution_id.clone().expect("started has execution");
        assert!(env.db.current_revision().unwrap() > before);

        let view = service.get_request(&receipt.request_id).unwrap().unwrap();
        assert_eq!(view.status, RequestStatus::Started);
        assert_eq!(view.registration_id, reg);
        assert_eq!(view.execution_id.as_deref(), Some(execution_id.as_str()));
        assert_eq!(view.reason, None);

        let linked = env
            .db
            .read_json(
                "SELECT COUNT(*) AS n FROM task_requests r
                 JOIN executions e ON e.request_id = r.id
                 WHERE r.id = ?1 AND r.execution_id = e.id",
                &[&receipt.request_id],
            )
            .unwrap();
        assert_eq!(linked[0]["n"].as_i64(), Some(1));

        let snapshot = wait_for_execution(&service, &execution_id, |s| s.status.is_terminal());
        assert_eq!(snapshot.status, ExecutionState::Succeeded);
        assert_eq!(snapshot.attempt, 1);
        assert_eq!(snapshot.exit_code, Some(0));
        assert_eq!(snapshot.request_id, receipt.request_id);
        assert!(snapshot.revision > 1);
        assert!(snapshot.started_at.is_some());
        assert!(snapshot.finished_at.is_some());
        assert!(snapshot.run_id.is_some());
        assert_eq!(executor.calls(), 1);

        let kinds = activity_kinds(&env.db);
        for kind in [
            "request_admitted",
            "execution_created",
            "attempt_started",
            "attempt_running",
            "execution_succeeded",
        ] {
            assert!(
                kinds.iter().any(|k| k == kind),
                "missing activity `{kind}` in {kinds:?}"
            );
        }

        let attempts = env
            .db
            .read_json("SELECT attempt_no, state, exit_code FROM attempts", &[])
            .unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0]["attempt_no"].as_i64(), Some(1));
        assert_eq!(attempts[0]["state"].as_str(), Some("succeeded"));
        assert_eq!(attempts[0]["exit_code"].as_i64(), Some(0));

        let jobs = executor.jobs();
        assert_eq!(jobs.len(), 1);
        assert!(!jobs[0].context_file.exists());
        assert!(!jobs[0].run_dir.exists());
        assert!(!service.has_frozen_input(&execution_id));
        assert_eq!(service.frozen_input_count(), 0);
    }

    #[test]
    fn overlap_skip_records_skipped_request_without_execution() {
        let env = TempEnv::new("skip");
        let clock = Arc::new(TestClock::new(t0()));
        let authorizer = Arc::new(TestAuthorizer::new());
        let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block]));
        let (_pkg, reg) = register_task(&env, "skip", TaskPolicy::default());
        let service = env.service(components(clock, authorizer, executor.clone()));

        let first = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")))
            .unwrap();
        let first_exec = first.execution_id.clone().unwrap();
        executor.wait_entered(1);

        let skipped = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")))
            .unwrap();
        assert_eq!(skipped.outcome, RequestOutcome::Skipped);
        assert_eq!(skipped.execution_id, None);
        let view = service.get_request(&skipped.request_id).unwrap().unwrap();
        assert_eq!(view.status, RequestStatus::Skipped);
        assert_eq!(view.reason, Some(RequestReason::Overlap));
        assert_eq!(view.execution_id, None);
        assert!(!service.has_frozen_input(&skipped.request_id));
        assert_eq!(count(&env.db, "task_requests"), 2);
        assert_eq!(count(&env.db, "executions"), 1);
        assert_eq!(count(&env.db, "attempts"), 1);
        assert_eq!(executor.calls(), 1);
        assert!(activity_kinds(&env.db).iter().any(|k| k == "request_skipped"));

        executor.release(
            &first_exec,
            1,
            ExecutorOutcome::Exited { exit_code: 0 },
        );
        wait_for_execution(&service, &first_exec, |s| s.status == ExecutionState::Succeeded);
    }

    #[test]
    fn queue_one_replaces_old_request_and_cancel_request_is_scoped_and_idempotent() {
        let env = TempEnv::new("queue-replace");
        let clock = Arc::new(TestClock::new(t0()));
        let authorizer = Arc::new(TestAuthorizer::new());
        let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block]));
        let (_pkg, reg) = register_task(
            &env,
            "queue-replace",
            policy(OverlapPolicy::QueueOne, 0, 30),
        );
        let service = env.service(components(clock, authorizer, executor.clone()));

        let first = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")))
            .unwrap();
        let first_exec = first.execution_id.clone().unwrap();
        executor.wait_entered(1);

        let second = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")).with_input("name", json!("second")))
            .unwrap();
        assert_eq!(second.outcome, RequestOutcome::Queued);
        assert!(service.has_frozen_input(&second.request_id));
        let second_view = service.get_request(&second.request_id).unwrap().unwrap();
        assert_eq!(second_view.status, RequestStatus::Queued);
        assert_eq!(second_view.execution_id, None);

        let third = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")).with_input("name", json!("third")))
            .unwrap();
        assert_eq!(third.outcome, RequestOutcome::Queued);
        assert_eq!(count(&env.db, "task_requests"), 3);
        assert_eq!(count(&env.db, "executions"), 1);
        assert_eq!(executor.calls(), 1);

        let replaced = service.get_request(&second.request_id).unwrap().unwrap();
        assert_eq!(replaced.status, RequestStatus::Replaced);
        assert_eq!(replaced.reason, None);
        assert_eq!(replaced.execution_id, None);
        assert!(!service.has_frozen_input(&second.request_id));
        assert!(service.has_frozen_input(&third.request_id));
        let third_view = service.get_request(&third.request_id).unwrap().unwrap();
        assert_eq!(third_view.status, RequestStatus::Queued);

        let cancelled = service.cancel_request(&third.request_id).unwrap();
        assert_eq!(cancelled.status, RequestStatus::Cancelled);
        assert_eq!(cancelled.reason, Some(RequestReason::User));
        assert_eq!(cancelled.execution_id, None);
        let again = service.cancel_request(&third.request_id).unwrap();
        assert_eq!(again, cancelled);
        assert!(!service.has_frozen_input(&third.request_id));

        // cancelRequest never cancels an Execution and conflicts with non-queued states.
        let conflict_first = service.cancel_request(&first.request_id).unwrap_err();
        assert_eq!(conflict_first.code, TaskErrorCode::Conflict);
        assert_eq!(
            service.get_request(&first.request_id).unwrap().unwrap().status,
            RequestStatus::Started
        );
        let still_running = service.get_execution(&first_exec).unwrap().unwrap();
        assert_eq!(still_running.status, ExecutionState::Running);
        let conflict_replaced = service.cancel_request(&second.request_id).unwrap_err();
        assert_eq!(conflict_replaced.code, TaskErrorCode::Conflict);

        let stopping = service.stop_execution(&first_exec).unwrap();
        assert_eq!(stopping.status, ExecutionState::Stopping);
        let stopped = wait_for_execution(&service, &first_exec, |s| s.status.is_terminal());
        assert_eq!(stopped.status, ExecutionState::Cancelled);
        assert_eq!(stopped.failure_reason(), Some(FailureReason::UserCancelled));
        assert_eq!(executor.calls(), 1);
        assert_eq!(count(&env.db, "executions"), 1);
        assert!(!service.has_frozen_input(&first_exec));
        let kinds = activity_kinds(&env.db);
        for kind in ["request_queued", "request_replaced", "request_cancelled"] {
            assert!(kinds.iter().any(|k| k == kind), "missing {kind}");
        }
    }

    #[test]
    fn queued_request_dequeues_after_active_ends_with_frozen_inputs() {
        let env = TempEnv::new("dequeue");
        let clock = Arc::new(TestClock::new(t0()));
        let authorizer = Arc::new(TestAuthorizer::new());
        let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block, Step::Block]));
        let (_pkg, reg) = register_task(
            &env,
            "dequeue",
            policy(OverlapPolicy::QueueOne, 0, 30),
        );
        let service = env.service(components(clock, authorizer, executor.clone()));

        let first = service
            .submit(
                SubmitRequest::new(&reg, Principal::user("alice"))
                    .with_input("name", json!("first")),
            )
            .unwrap();
        let first_exec = first.execution_id.clone().unwrap();
        executor.wait_entered(1);

        let queued = service
            .submit(
                SubmitRequest::new(&reg, Principal::user("alice"))
                    .with_input("name", json!("queued-value"))
                    .with_input("count", json!(7)),
            )
            .unwrap();
        assert_eq!(queued.outcome, RequestOutcome::Queued);
        assert!(service.has_frozen_input(&queued.request_id));

        executor.release(&first_exec, 1, ExecutorOutcome::Exited { exit_code: 0 });
        let started = wait_for_request(&service, &queued.request_id, |view| {
            view.status == RequestStatus::Started && view.execution_id.is_some()
        });
        let second_exec = started.execution_id.clone().unwrap();
        executor.wait_entered(2);
        let snapshot = wait_for_execution(&service, &second_exec, |s| {
            s.status == ExecutionState::Running && s.attempt == 1
        });
        assert_eq!(snapshot.request_id, queued.request_id);
        assert_eq!(count(&env.db, "executions"), 2);
        assert!(!service.has_frozen_input(&queued.request_id));
        assert!(service.has_frozen_input(&second_exec));

        let jobs = executor.jobs();
        assert_eq!(jobs.len(), 2);
        assert!(jobs[1].context_json.contains("queued-value"));
        assert!(jobs[1].context_json.contains('7'));

        executor.release(&second_exec, 1, ExecutorOutcome::Exited { exit_code: 0 });
        wait_for_execution(&service, &second_exec, |s| s.status == ExecutionState::Succeeded);
        assert!(!service.has_frozen_input(&second_exec));
        assert_eq!(service.frozen_input_count(), 0);
        let kinds = activity_kinds(&env.db);
        assert!(kinds.iter().any(|k| k == "request_dequeued"));
    }

    #[test]
    fn dequeue_rechecks_package_generation() {
        let env = TempEnv::new("dequeue-gen");
        let clock = Arc::new(TestClock::new(t0()));
        let authorizer = Arc::new(TestAuthorizer::new());
        let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block]));
        let (_pkg, reg) = register_task(
            &env,
            "dequeue-gen",
            policy(OverlapPolicy::QueueOne, 0, 30),
        );
        let service = env.service(components(clock, authorizer, executor.clone()));

        let first = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")))
            .unwrap();
        let first_exec = first.execution_id.clone().unwrap();
        executor.wait_entered(1);
        let queued = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")).with_input("name", json!("q")))
            .unwrap();
        assert_eq!(queued.outcome, RequestOutcome::Queued);

        env.db
            .with_write_txn(|tx| {
                tx.execute(
                    "UPDATE registered_scripts
                     SET package_generation = package_generation + 1
                     WHERE id = ?1",
                    params![reg],
                )?;
                Ok(())
            })
            .unwrap();

        executor.release(&first_exec, 1, ExecutorOutcome::Exited { exit_code: 0 });
        let view = wait_for_request(&service, &queued.request_id, |v| v.status.is_terminal());
        assert_eq!(view.status, RequestStatus::Cancelled);
        assert_eq!(view.reason, Some(RequestReason::PackageChanged));
        assert_eq!(view.execution_id, None);
        assert_eq!(count(&env.db, "executions"), 1);
        assert_eq!(executor.calls(), 1);
        assert!(!service.has_frozen_input(&queued.request_id));
        assert_eq!(service.frozen_input_count(), 0);
    }

    #[test]
    fn dequeue_rechecks_authorization_and_authorization_revision() {
        // (a) authorizer now denies.
        let env = TempEnv::new("dequeue-auth");
        let clock = Arc::new(TestClock::new(t0()));
        let authorizer = Arc::new(TestAuthorizer::new());
        let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block]));
        let (_pkg, reg) = register_task(
            &env,
            "dequeue-auth",
            policy(OverlapPolicy::QueueOne, 0, 30),
        );
        let service = env.service(components(clock, authorizer.clone(), executor.clone()));
        let first = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")))
            .unwrap();
        let first_exec = first.execution_id.clone().unwrap();
        executor.wait_entered(1);
        let queued = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")))
            .unwrap();
        authorizer.set_allowed(false);
        executor.release(&first_exec, 1, ExecutorOutcome::Exited { exit_code: 0 });
        let view = wait_for_request(&service, &queued.request_id, |v| v.status.is_terminal());
        assert_eq!(view.status, RequestStatus::Cancelled);
        assert_eq!(view.reason, Some(RequestReason::AuthorizationChanged));
        assert_eq!(count(&env.db, "executions"), 1);
        assert_eq!(executor.calls(), 1);

        // (b) authorization revision changed while queued.
        let env = TempEnv::new("dequeue-auth-rev");
        let clock = Arc::new(TestClock::new(t0()));
        let authorizer = Arc::new(TestAuthorizer::new());
        let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block]));
        let (_pkg, reg) = register_task(
            &env,
            "dequeue-auth-rev",
            policy(OverlapPolicy::QueueOne, 0, 30),
        );
        let service = env.service(components(clock, authorizer, executor.clone()));
        let first = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")))
            .unwrap();
        let first_exec = first.execution_id.clone().unwrap();
        executor.wait_entered(1);
        let queued = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")))
            .unwrap();
        env.db
            .with_write_txn(|tx| {
                tx.execute(
                    "UPDATE registered_scripts
                     SET authorization_revision = authorization_revision + 1
                     WHERE id = ?1",
                    params![reg],
                )?;
                Ok(())
            })
            .unwrap();
        executor.release(&first_exec, 1, ExecutorOutcome::Exited { exit_code: 0 });
        let view = wait_for_request(&service, &queued.request_id, |v| v.status.is_terminal());
        assert_eq!(view.status, RequestStatus::Cancelled);
        assert_eq!(view.reason, Some(RequestReason::AuthorizationChanged));
        assert_eq!(count(&env.db, "executions"), 1);
        assert_eq!(executor.calls(), 1);
    }

    #[test]
    fn dequeue_revalidates_path_inputs_and_cancels_validation_failed() {
        let env = TempEnv::new("dequeue-path");
        let clock = Arc::new(TestClock::new(t0()));
        let authorizer = Arc::new(TestAuthorizer::new());
        let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block]));
        let (_pkg, reg) = register_package(
            &env,
            "dequeue-path",
            manifest_with_file_input("pm.test.dequeue-path"),
            policy(OverlapPolicy::QueueOne, 0, 30),
        );
        let service = env.service(components(clock, authorizer, executor.clone()));
        let first = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")))
            .unwrap();
        let first_exec = first.execution_id.clone().unwrap();
        executor.wait_entered(1);
        let input_path = env.root.join("source.txt");
        fs::write(&input_path, "data").unwrap();
        let queued = service
            .submit(
                SubmitRequest::new(&reg, Principal::user("alice"))
                    .with_input("source", json!(input_path.to_string_lossy())),
            )
            .unwrap();
        assert_eq!(queued.outcome, RequestOutcome::Queued);
        fs::remove_file(&input_path).unwrap();
        executor.release(&first_exec, 1, ExecutorOutcome::Exited { exit_code: 0 });
        let view = wait_for_request(&service, &queued.request_id, |v| v.status.is_terminal());
        assert_eq!(view.status, RequestStatus::Cancelled);
        assert_eq!(view.reason, Some(RequestReason::ValidationFailed));
        assert_eq!(count(&env.db, "executions"), 1);
        assert_eq!(executor.calls(), 1);
        assert!(!service.has_frozen_input(&queued.request_id));
    }

    #[test]
    fn admission_denies_unauthorized_without_request_dedup_or_revision() {
        let env = TempEnv::new("denied");
        let clock = Arc::new(TestClock::new(t0()));
        let authorizer = Arc::new(TestAuthorizer::new());
        authorizer.set_allowed(false);
        let executor = Arc::new(ScriptedExecutor::new(vec![]));
        let (_pkg, reg) = register_task(&env, "denied", TaskPolicy::default());
        let service = env.service(components(clock, authorizer, executor.clone()));
        let before = env.db.current_revision().unwrap();
        let error = service
            .submit(
                SubmitRequest::new(&reg, Principal::user("alice"))
                    .with_idempotency_key("denied_key"),
            )
            .unwrap_err();
        assert_eq!(error.code, TaskErrorCode::Forbidden);
        assert_eq!(count(&env.db, "task_requests"), 0);
        assert_eq!(count(&env.db, "request_dedup"), 0);
        assert_eq!(count(&env.db, "executions"), 0);
        assert_eq!(executor.calls(), 0);
        assert_eq!(env.db.current_revision().unwrap(), before);
        assert!(!env.key_path.exists());

        assert_eq!(service.get_request("missing").unwrap(), None);
        assert_eq!(service.cancel_request("missing").unwrap_err().code, TaskErrorCode::NotFound);
        assert_eq!(service.stop_execution("missing").unwrap_err().code, TaskErrorCode::NotFound);
    }

    // -- Idempotency ---------------------------------------------------------

    #[test]
    fn idempotency_equivalent_inputs_return_original_receipt_and_conflict_on_different() {
        let env = TempEnv::new("idem");
        let clock = Arc::new(TestClock::new(t0()));
        let authorizer = Arc::new(TestAuthorizer::new());
        let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block, Step::Block]));
        let (_pkg, reg) = register_task(
            &env,
            "idem",
            policy(OverlapPolicy::QueueOne, 0, 30),
        );
        let service = env.service(components(clock, authorizer, executor.clone()));
        let principal = Principal::user("alice");

        let mut inputs_a = Map::new();
        inputs_a.insert("name".into(), json!("alpha"));
        inputs_a.insert("count".into(), json!(3));
        let mut inputs_b = Map::new();
        inputs_b.insert("count".into(), json!(3));
        inputs_b.insert("name".into(), json!("alpha"));

        let first = service
            .submit(
                SubmitRequest::new(&reg, principal.clone())
                    .with_inputs(inputs_a.clone())
                    .with_idempotency_key("same-key"),
            )
            .unwrap();
        let first_exec = first.execution_id.clone().unwrap();
        executor.wait_entered(1);

        let replay = service
            .submit(
                SubmitRequest::new(&reg, principal.clone())
                    .with_inputs(inputs_b)
                    .with_idempotency_key("same-key"),
            )
            .unwrap();
        assert_eq!(replay, first);
        assert_eq!(count(&env.db, "task_requests"), 1);
        assert_eq!(count(&env.db, "request_dedup"), 1);
        assert_eq!(count(&env.db, "executions"), 1);
        assert_eq!(executor.calls(), 1);

        let conflict = service
            .submit(
                SubmitRequest::new(&reg, principal.clone())
                    .with_input("name", json!("different"))
                    .with_idempotency_key("same-key"),
            )
            .unwrap_err();
        assert_eq!(conflict.code, TaskErrorCode::Conflict);
        assert_eq!(count(&env.db, "task_requests"), 1);

        let dedup_rows = env
            .db
            .read_json("SELECT input_hmac, receipt_json FROM request_dedup", &[])
            .unwrap();
        let hmac = dedup_rows[0]["input_hmac"].as_str().unwrap();
        assert_eq!(hmac.len(), 64);
        assert!(hmac.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(!hmac.contains("alpha"));
        let receipt_json = dedup_rows[0]["receipt_json"].as_str().unwrap();
        assert!(receipt_json.contains(&first.request_id));
        assert!(!receipt_json.contains("alpha"));

        // Original queued receipt is replayed even after the request was replaced.
        let queued = service
            .submit(
                SubmitRequest::new(&reg, principal.clone())
                    .with_input("name", json!("queued-keyed"))
                    .with_idempotency_key("queued-key"),
            )
            .unwrap();
        assert_eq!(queued.outcome, RequestOutcome::Queued);
        let replacement = service
            .submit(SubmitRequest::new(&reg, principal.clone()))
            .unwrap();
        assert_eq!(replacement.outcome, RequestOutcome::Queued);
        let replaced_view = service.get_request(&queued.request_id).unwrap().unwrap();
        assert_eq!(replaced_view.status, RequestStatus::Replaced);

        let replay_after_replace = service
            .submit(
                SubmitRequest::new(&reg, principal.clone())
                    .with_input("name", json!("queued-keyed"))
                    .with_idempotency_key("queued-key"),
            )
            .unwrap();
        assert_eq!(replay_after_replace, queued);
        let still_replaced = service.get_request(&queued.request_id).unwrap().unwrap();
        assert_eq!(still_replaced.status, RequestStatus::Replaced);
        assert_eq!(count(&env.db, "task_requests"), 3);
        assert_eq!(count(&env.db, "request_dedup"), 2);

        // Same key in a different scope (principal) is independent.
        let other_scope = service
            .submit(
                SubmitRequest::new(&reg, Principal::user("bob"))
                    .with_input("name", json!("alpha"))
                    .with_idempotency_key("same-key"),
            )
            .unwrap();
        assert_eq!(other_scope.outcome, RequestOutcome::Queued);
        assert_ne!(other_scope.request_id, first.request_id);
        assert_eq!(count(&env.db, "task_requests"), 4);
        assert_eq!(count(&env.db, "request_dedup"), 3);

        executor.release(&first_exec, 1, ExecutorOutcome::Exited { exit_code: 0 });
        wait_for_execution(&service, &first_exec, |s| s.status == ExecutionState::Succeeded);
    }

    #[test]
    fn idempotency_key_expires_after_24_hours() {
        let env = TempEnv::new("idem-expiry");
        let clock = Arc::new(TestClock::new(t0()));
        let authorizer = Arc::new(TestAuthorizer::new());
        let executor = Arc::new(ScriptedExecutor::new(vec![started_success(), started_success()]));
        let (_pkg, reg) = register_task(&env, "idem-expiry", TaskPolicy::default());
        let service = env.service(components(clock.clone(), authorizer, executor.clone()));
        let principal = Principal::user("alice");

        let first = service
            .submit(
                SubmitRequest::new(&reg, principal.clone())
                    .with_idempotency_key("expire-key"),
            )
            .unwrap();
        let first_exec = first.execution_id.clone().unwrap();
        wait_for_execution(&service, &first_exec, |s| s.status == ExecutionState::Succeeded);
        let dedup = env
            .db
            .read_json("SELECT created_at, created_at AS c, expires_at FROM request_dedup", &[])
            .unwrap();
        assert_eq!(dedup[0]["created_at"].as_str(), Some(ts(t0()).as_str()));
        assert_eq!(
            dedup[0]["expires_at"].as_str(),
            Some(ts(t0() + Duration::hours(24)).as_str())
        );

        clock.advance_secs(23 * 3600);
        let replay = service
            .submit(
                SubmitRequest::new(&reg, principal.clone())
                    .with_idempotency_key("expire-key"),
            )
            .unwrap();
        assert_eq!(replay, first);
        assert_eq!(count(&env.db, "task_requests"), 1);

        clock.set(t0() + Duration::hours(24) + Duration::seconds(1));
        let fresh = service
            .submit(
                SubmitRequest::new(&reg, principal.clone())
                    .with_idempotency_key("expire-key"),
            )
            .unwrap();
        assert_eq!(fresh.outcome, RequestOutcome::Started);
        assert_ne!(fresh.request_id, first.request_id);
        assert_ne!(fresh.execution_id, first.execution_id);
        let fresh_exec = fresh.execution_id.clone().unwrap();
        wait_for_execution(&service, &fresh_exec, |s| s.status == ExecutionState::Succeeded);
        assert_eq!(count(&env.db, "task_requests"), 2);
        assert_eq!(count(&env.db, "request_dedup"), 1);
        let dedup = env
            .db
            .read_json("SELECT request_id FROM request_dedup", &[])
            .unwrap();
        assert_eq!(dedup[0]["request_id"].as_str(), Some(fresh.request_id.as_str()));
        assert_eq!(executor.calls(), 2);
    }

    #[test]
    fn idempotency_survives_restart_with_dpapi_protected_key() {
        let mut env = TempEnv::new("idem-restart");
        let clock = Arc::new(TestClock::new(t0()));
        let authorizer = Arc::new(TestAuthorizer::new());
        let executor1 = Arc::new(ScriptedExecutor::new(vec![started_success()]));
        let (_pkg, reg) = register_task(&env, "idem-restart", TaskPolicy::default());
        let principal = Principal::user("alice");
        let receipt = {
            let service = env.service(components(clock.clone(), authorizer.clone(), executor1.clone()));
            let receipt = service
                .submit(
                    SubmitRequest::new(&reg, principal.clone())
                        .with_input("name", json!("restart"))
                        .with_input("count", json!(2))
                        .with_idempotency_key("restart-key"),
                )
                .unwrap();
            let exec_id = receipt.execution_id.clone().unwrap();
            wait_for_execution(&service, &exec_id, |s| s.status == ExecutionState::Succeeded);
            receipt
        };
        assert!(env.key_path.exists());
        drop(executor1);
        env.reopen_db();
        let executor2 = Arc::new(ScriptedExecutor::new(vec![]));
        let service2 = env.service(components(clock, authorizer, executor2.clone()));
        let mut equivalent = Map::new();
        equivalent.insert("count".into(), json!(2));
        equivalent.insert("name".into(), json!("restart"));
        let replay = service2
            .submit(
                SubmitRequest::new(&reg, principal.clone())
                    .with_inputs(equivalent)
                    .with_idempotency_key("restart-key"),
            )
            .unwrap();
        assert_eq!(replay, receipt);
        assert_eq!(count(&env.db, "task_requests"), 1);
        assert_eq!(count(&env.db, "request_dedup"), 1);
        assert_eq!(count(&env.db, "executions"), 1);
        assert_eq!(count(&env.db, "attempts"), 1);
        assert_eq!(executor2.calls(), 0);

        let conflict = service2
            .submit(
                SubmitRequest::new(&reg, principal)
                    .with_input("name", json!("changed"))
                    .with_idempotency_key("restart-key"),
            )
            .unwrap_err();
        assert_eq!(conflict.code, TaskErrorCode::Conflict);
        assert_eq!(count(&env.db, "task_requests"), 1);
    }

    struct FailingProtector;

    impl SecretProtector for FailingProtector {
        fn protect(&self, _plaintext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            Err(CredentialError::Protect("dpapi unavailable".into()))
        }

        fn unprotect(&self, _ciphertext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            Err(CredentialError::Unprotect("dpapi unavailable".into()))
        }
    }

    #[test]
    fn unavailable_key_store_rejects_keyed_admission_and_replay_without_bypassing_dedup() {
        let env = TempEnv::new("idem-unavailable");
        let clock = Arc::new(TestClock::new(t0()));
        let authorizer = Arc::new(TestAuthorizer::new());
        let executor = Arc::new(ScriptedExecutor::new(vec![started_success(), started_success()]));
        let (_pkg, reg) = register_task(&env, "idem-unavailable", TaskPolicy::default());
        let principal = Principal::user("alice");

        // Key unavailable at first admission: keyed submit is rejected, no
        // request, execution or dedup row is created.
        let failing_store = Arc::new(RequestKeyStore::with_protector(
            &env.key_path,
            Arc::new(FailingProtector),
        ));
        let degraded = env.service_with_key_store(
            failing_store.clone(),
            components(clock.clone(), authorizer.clone(), executor.clone()),
        );
        let error = degraded
            .submit(
                SubmitRequest::new(&reg, principal.clone())
                    .with_idempotency_key("unavailable-key"),
            )
            .unwrap_err();
        assert_eq!(error.code, TaskErrorCode::IdempotencyUnavailable);
        assert_eq!(count(&env.db, "task_requests"), 0);
        assert_eq!(count(&env.db, "request_dedup"), 0);
        assert_eq!(executor.calls(), 0);
        assert!(!env.key_path.exists());

        // Unkeyed submissions do not depend on the key.
        let unkeyed = degraded
            .submit(SubmitRequest::new(&reg, principal.clone()))
            .unwrap();
        assert_eq!(unkeyed.outcome, RequestOutcome::Started);
        let unkeyed_exec = unkeyed.execution_id.clone().unwrap();
        wait_for_execution(&degraded, &unkeyed_exec, |s| s.status == ExecutionState::Succeeded);

        // Admit with a working key store, then simulate a restart where DPAPI
        // is unavailable: replay must be rejected instead of bypassing dedup.
        let working = env.service(components(
            clock.clone(),
            authorizer.clone(),
            executor.clone(),
        ));
        let receipt = working
            .submit(
                SubmitRequest::new(&reg, principal.clone())
                    .with_idempotency_key("replay-key"),
            )
            .unwrap();
        let receipt_exec = receipt.execution_id.clone().unwrap();
        wait_for_execution(&working, &receipt_exec, |s| s.status == ExecutionState::Succeeded);
        assert!(env.key_path.exists());
        let calls_before = executor.calls();
        let requests_before = count(&env.db, "task_requests");
        let dedup_before = count(&env.db, "request_dedup");

        let degraded_replay = env.service_with_key_store(
            failing_store,
            components(clock.clone(), authorizer.clone(), executor.clone()),
        );
        let error = degraded_replay
            .submit(
                SubmitRequest::new(&reg, principal.clone())
                    .with_idempotency_key("replay-key"),
            )
            .unwrap_err();
        assert_eq!(error.code, TaskErrorCode::IdempotencyUnavailable);
        assert_eq!(count(&env.db, "task_requests"), requests_before);
        assert_eq!(count(&env.db, "request_dedup"), dedup_before);
        assert_eq!(executor.calls(), calls_before);

        // Corrupting the protected key file also fails closed.
        fs::write(&env.key_path, b"corrupted-key-material").unwrap();
        let corrupt_service = env.service(components(clock, authorizer, executor.clone()));
        let error = corrupt_service
            .submit(
                SubmitRequest::new(&reg, principal)
                    .with_idempotency_key("replay-key"),
            )
            .unwrap_err();
        assert_eq!(error.code, TaskErrorCode::IdempotencyUnavailable);
        assert_eq!(count(&env.db, "task_requests"), requests_before);
        assert_eq!(executor.calls(), calls_before);
    }

    #[test]
    fn concurrent_duplicate_submissions_commit_once() {
        let env = TempEnv::new("idem-concurrent");
        let clock = Arc::new(TestClock::new(t0()));
        let authorizer = Arc::new(TestAuthorizer::new());
        let executor = Arc::new(ScriptedExecutor::new(vec![started_success()]));
        let (_pkg, reg) = register_task(&env, "idem-concurrent", TaskPolicy::default());
        let service = env.service(components(clock, authorizer, executor.clone()));
        let barrier = Arc::new(Barrier::new(8));

        let results: Vec<Result<RequestReceipt, TaskError>> = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for _ in 0..8 {
                let barrier = barrier.clone();
                let service = &service;
                let reg = reg.clone();
                handles.push(scope.spawn(move || {
                    barrier.wait();
                    service.submit(
                        SubmitRequest::new(&reg, Principal::user("alice"))
                            .with_input("name", json!("concurrent"))
                            .with_idempotency_key("concurrent-key"),
                    )
                }));
            }
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });

        let first = results[0].clone().expect("first submit");
        assert_eq!(first.outcome, RequestOutcome::Started);
        for result in &results {
            assert_eq!(result.as_ref().unwrap(), &first);
        }
        assert_eq!(count(&env.db, "task_requests"), 1);
        assert_eq!(count(&env.db, "request_dedup"), 1);
        assert_eq!(count(&env.db, "executions"), 1);
        let exec_id = first.execution_id.clone().unwrap();
        wait_for_execution(&service, &exec_id, |s| s.status == ExecutionState::Succeeded);
        assert_eq!(count(&env.db, "attempts"), 1);
        assert_eq!(executor.calls(), 1);
    }

    #[test]
    fn secret_inputs_stay_in_memory_only_are_passed_in_context_and_cleared() {
        let env = TempEnv::new("secret");
        let clock = Arc::new(TestClock::new(t0()));
        let authorizer = Arc::new(TestAuthorizer::new());
        let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block]));
        let (_pkg, reg) = register_task(
            &env,
            "secret",
            policy(OverlapPolicy::QueueOne, 0, 30),
        );
        let service = env.service(components(clock, authorizer, executor.clone()));
        let secret = "TopSecret-Value-9f3a";
        let queued_secret = "QueuedSecret-Value-77b1";

        let first = service
            .submit(
                SubmitRequest::new(&reg, Principal::user("alice"))
                    .with_input("name", json!("visible"))
                    .with_input("secretToken", json!(secret)),
            )
            .unwrap();
        let first_exec = first.execution_id.clone().unwrap();
        executor.wait_entered(1);
        assert!(service.has_frozen_input(&first_exec));

        let jobs = executor.jobs();
        assert_eq!(jobs.len(), 1);
        assert!(jobs[0].context_json.contains(secret));
        assert!(jobs[0].context_file.exists());
        let context_text = fs::read_to_string(&jobs[0].context_file).unwrap();
        assert!(context_text.contains(secret));

        assert!(!db_contains(&env.db, secret));
        let digest_row = env
            .db
            .read_json("SELECT inputs_digest FROM task_requests WHERE id = ?1", &[&first.request_id])
            .unwrap();
        let digest = digest_row[0]["inputs_digest"].as_str().unwrap();
        assert!(digest.contains("secretToken"));
        assert!(!digest.contains(secret));
        assert!(!digest.contains("visible"));

        let queued = service
            .submit(
                SubmitRequest::new(&reg, Principal::user("alice"))
                    .with_input("secretToken", json!(queued_secret)),
            )
            .unwrap();
        assert_eq!(queued.outcome, RequestOutcome::Queued);
        assert!(service.has_frozen_input(&queued.request_id));
        assert_eq!(executor.calls(), 1);
        assert!(!db_contains(&env.db, queued_secret));

        let cancelled = service.cancel_request(&queued.request_id).unwrap();
        assert_eq!(cancelled.status, RequestStatus::Cancelled);
        assert!(!service.has_frozen_input(&queued.request_id));
        assert!(!db_contains(&env.db, queued_secret));

        executor.release(&first_exec, 1, ExecutorOutcome::Exited { exit_code: 0 });
        wait_for_execution(&service, &first_exec, |s| s.status == ExecutionState::Succeeded);
        assert!(!service.has_frozen_input(&first_exec));
        assert!(!jobs[0].context_file.exists());
        assert!(!jobs[0].run_dir.exists());
        assert_eq!(service.frozen_input_count(), 0);
        assert!(!db_contains(&env.db, secret));

        // Raw SQLite files never held either secret value.
        let db_files = [
            env.db_path.clone(),
            PathBuf::from(format!("{}-wal", env.db_path.display())),
            PathBuf::from(format!("{}-shm", env.db_path.display())),
        ];
        assert!(!raw_files_contain(&db_files, secret));
        assert!(!raw_files_contain(&db_files, queued_secret));
    }

    // -- Parallelism / retries / lifecycle ----------------------------------

    #[test]
    fn parallel_limit_counts_waiting_retry_and_skips_when_full() {
        let env = TempEnv::new("parallel");
        let clock = Arc::new(TestClock::new(t0()));
        let authorizer = Arc::new(TestAuthorizer::new());
        let executor = Arc::new(ScriptedExecutor::new(vec![
            Step::Block,
            Step::Block,
            started_success(),
        ]));
        let (_pkg, reg) = register_task(
            &env,
            "parallel",
            parallel_policy(1, 1, 5),
        );
        let service = env.service(components(clock.clone(), authorizer, executor.clone()));

        let first = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")))
            .unwrap();
        let first_exec = first.execution_id.clone().unwrap();
        executor.wait_entered(1);

        let second = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")))
            .unwrap();
        assert_eq!(second.outcome, RequestOutcome::Skipped);
        assert_eq!(
            service.get_request(&second.request_id).unwrap().unwrap().reason,
            Some(RequestReason::ParallelLimit)
        );

        executor.release(&first_exec, 1, ExecutorOutcome::Exited { exit_code: 2 });
        let waiting = wait_for_execution(&service, &first_exec, |s| {
            s.status == ExecutionState::WaitingRetry
        });
        assert_eq!(waiting.attempt, 1);
        assert_eq!(waiting.next_retry_at.as_deref(), Some(ts(t0() + Duration::seconds(5)).as_str()));
        let attempts = env
            .db
            .read_json("SELECT state, failure_reason, exit_code FROM attempts ORDER BY attempt_no", &[])
            .unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0]["state"].as_str(), Some("failed"));
        assert_eq!(attempts[0]["failure_reason"].as_str(), Some("non_zero_exit"));
        assert_eq!(attempts[0]["exit_code"].as_i64(), Some(2));

        // waiting_retry still occupies concurrency: new trigger is skipped.
        let third = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")))
            .unwrap();
        assert_eq!(third.outcome, RequestOutcome::Skipped);
        assert_eq!(
            service.get_request(&third.request_id).unwrap().unwrap().reason,
            Some(RequestReason::ParallelLimit)
        );
        assert!(service.has_frozen_input(&first_exec));

        // Not due yet: no retry attempt.
        clock.advance_secs(4);
        assert_eq!(service.process_due_retries().unwrap(), 0);
        assert_eq!(count(&env.db, "attempts"), 1);

        clock.advance_secs(1);
        assert_eq!(service.process_due_retries().unwrap(), 1);
        assert_eq!(service.process_due_retries().unwrap(), 0);
        executor.wait_entered(2);
        let retrying = wait_for_execution(&service, &first_exec, |s| {
            s.status == ExecutionState::Running && s.attempt == 2
        });
        assert_eq!(retrying.next_retry_at, None);

        let fourth = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")))
            .unwrap();
        assert_eq!(fourth.outcome, RequestOutcome::Skipped);
        assert_eq!(count(&env.db, "attempts"), 2);
        assert_eq!(count(&env.db, "executions"), 1);

        executor.release(&first_exec, 2, ExecutorOutcome::Exited { exit_code: 0 });
        wait_for_execution(&service, &first_exec, |s| s.status == ExecutionState::Succeeded);
        assert!(!service.has_frozen_input(&first_exec));
        assert_eq!(count(&env.db, "attempts"), 2);
        let attempts = env
            .db
            .read_json("SELECT attempt_no, state FROM attempts ORDER BY attempt_no", &[])
            .unwrap();
        assert_eq!(attempts[0]["state"].as_str(), Some("failed"));
        assert_eq!(attempts[1]["state"].as_str(), Some("succeeded"));

        let fifth = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")))
            .unwrap();
        assert_eq!(fifth.outcome, RequestOutcome::Started);
        let fifth_exec = fifth.execution_id.clone().unwrap();
        wait_for_execution(&service, &fifth_exec, |s| s.status == ExecutionState::Succeeded);
        assert!(activity_kinds(&env.db).iter().any(|k| k == "request_skipped"));
        assert!(activity_kinds(&env.db).iter().any(|k| k == "execution_waiting_retry"));
    }

    #[test]
    fn retry_on_nonzero_and_timeout_uses_frozen_inputs_then_succeeds() {
        let env = TempEnv::new("retry");
        let clock = Arc::new(TestClock::new(t0()));
        let authorizer = Arc::new(TestAuthorizer::new());
        let executor = Arc::new(ScriptedExecutor::new(vec![
            Step::Immediate(ExecutorOutcome::Exited { exit_code: 2 }),
            Step::Immediate(ExecutorOutcome::TimedOut),
            started_success(),
        ]));
        let (_pkg, reg) = register_task(
            &env,
            "retry",
            policy(OverlapPolicy::Skip, 2, 5),
        );
        let service = env.service(components(clock.clone(), authorizer, executor.clone()));

        let receipt = service
            .submit(
                SubmitRequest::new(&reg, Principal::user("alice"))
                    .with_input("name", json!("frozen-name")),
            )
            .unwrap();
        let exec_id = receipt.execution_id.clone().unwrap();
        let first_wait = wait_for_execution(&service, &exec_id, |s| {
            s.status == ExecutionState::WaitingRetry && s.attempt == 1
        });
        assert_eq!(
            first_wait.next_retry_at.as_deref(),
            Some(ts(t0() + Duration::seconds(5)).as_str())
        );
        assert!(service.has_frozen_input(&exec_id));

        // Simulate the manifest snapshot's default changing: retries must use
        // the frozen snapshot, never re-read defaults.
        let stored_manifest: String = {
            let rows = env
                .db
                .read_json("SELECT manifest_json FROM registered_scripts WHERE id = ?1", &[&reg])
                .unwrap();
            rows[0]["manifest_json"].as_str().unwrap().to_string()
        };
        let mut mutated: Value = serde_json::from_str(&stored_manifest).unwrap();
        mutated["inputs"][0]["default"] = json!("changed-default");
        env.db
            .with_write_txn(|tx| {
                tx.execute(
                    "UPDATE registered_scripts SET manifest_json = ?1 WHERE id = ?2",
                    params![mutated.to_string(), reg],
                )?;
                Ok(())
            })
            .unwrap();

        clock.advance_secs(5);
        assert_eq!(service.process_due_retries().unwrap(), 1);
        let second_wait = wait_for_execution(&service, &exec_id, |s| {
            s.status == ExecutionState::WaitingRetry && s.attempt == 2
        });
        assert_eq!(second_wait.failure_reason(), Some(FailureReason::TimedOut));
        assert_eq!(
            second_wait.next_retry_at.as_deref(),
            Some(ts(t0() + Duration::seconds(10)).as_str())
        );
        let attempts = env
            .db
            .read_json(
                "SELECT attempt_no, state, failure_reason FROM attempts ORDER BY attempt_no",
                &[],
            )
            .unwrap();
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0]["state"].as_str(), Some("failed"));
        assert_eq!(attempts[0]["failure_reason"].as_str(), Some("non_zero_exit"));
        assert_eq!(attempts[1]["state"].as_str(), Some("timed_out"));
        assert_eq!(attempts[1]["failure_reason"].as_str(), Some("timed_out"));

        let jobs = executor.jobs();
        assert_eq!(jobs.len(), 2);
        assert!(jobs[0].context_json.contains("frozen-name"));
        assert!(jobs[1].context_json.contains("frozen-name"));
        assert!(!jobs[1].context_json.contains("changed-default"));
        assert_eq!(jobs[0].execution_id, jobs[1].execution_id);
        assert_eq!(jobs[0].request_id, jobs[1].request_id);
        assert_ne!(jobs[0].run_id, jobs[1].run_id);
        assert_eq!(jobs[1].attempt_no, 2);

        clock.advance_secs(5);
        assert_eq!(service.process_due_retries().unwrap(), 1);
        let final_snap = wait_for_execution(&service, &exec_id, |s| {
            s.status == ExecutionState::Succeeded
        });
        assert_eq!(final_snap.attempt, 3);
        assert_eq!(final_snap.exit_code, Some(0));
        assert_eq!(final_snap.failure_reason(), None);
        assert!(!service.has_frozen_input(&exec_id));
        assert_eq!(service.frozen_input_count(), 0);
        let attempts = env
            .db
            .read_json("SELECT attempt_no, state FROM attempts ORDER BY attempt_no", &[])
            .unwrap();
        let states: Vec<&str> = attempts
            .iter()
            .map(|row| row["state"].as_str().unwrap())
            .collect();
        assert_eq!(states, vec!["failed", "timed_out", "succeeded"]);
        assert_eq!(count(&env.db, "executions"), 1);
        assert_eq!(count(&env.db, "task_requests"), 1);
        assert_eq!(executor.calls(), 3);
    }

    #[test]
    fn retries_exhausted_finalize_failed_timed_out_and_spawn_failure_retries() {
        let env = TempEnv::new("exhaust");
        let clock = Arc::new(TestClock::new(t0()));
        let authorizer = Arc::new(TestAuthorizer::new());
        let executor = Arc::new(ScriptedExecutor::new(vec![
            Step::Immediate(ExecutorOutcome::Exited { exit_code: 2 }),
            Step::Immediate(ExecutorOutcome::Exited { exit_code: 3 }),
            Step::Immediate(ExecutorOutcome::TimedOut),
            Step::Immediate(ExecutorOutcome::SpawnFailed {
                message: "spawn boom".into(),
            }),
            started_success(),
        ]));
        let (_pkg_a, reg_a) = register_task(&env, "exhaust-a", policy(OverlapPolicy::Skip, 1, 1));
        let (_pkg_b, reg_b) = register_task(&env, "exhaust-b", policy(OverlapPolicy::Skip, 0, 1));
        let (_pkg_c, reg_c) = register_task(&env, "exhaust-c", policy(OverlapPolicy::Skip, 1, 2));
        let service = env.service(components(clock.clone(), authorizer, executor.clone()));

        // Non-zero exit, one retry allowed, second failure finalizes Failed.
        let a = service
            .submit(SubmitRequest::new(&reg_a, Principal::user("alice")))
            .unwrap();
        let a_exec = a.execution_id.clone().unwrap();
        wait_for_execution(&service, &a_exec, |s| s.status == ExecutionState::WaitingRetry);
        clock.advance_secs(1);
        assert_eq!(service.process_due_retries().unwrap(), 1);
        let a_final = wait_for_execution(&service, &a_exec, |s| s.status.is_terminal());
        assert_eq!(a_final.status, ExecutionState::Failed);
        assert_eq!(a_final.failure_reason(), Some(FailureReason::NonZeroExit));
        assert_eq!(a_final.exit_code, Some(3));
        assert_eq!(a_final.attempt, 2);
        assert!(!service.has_frozen_input(&a_exec));

        // Timeout with no retries finalizes timed_out.
        let b = service
            .submit(SubmitRequest::new(&reg_b, Principal::user("alice")))
            .unwrap();
        let b_exec = b.execution_id.clone().unwrap();
        let b_final = wait_for_execution(&service, &b_exec, |s| s.status.is_terminal());
        assert_eq!(b_final.status, ExecutionState::TimedOut);
        assert_eq!(b_final.failure_reason(), Some(FailureReason::TimedOut));
        assert_eq!(b_final.exit_code, None);
        assert_eq!(count(&env.db, "attempts"), 3);

        // Spawn failure is retryable (doc/01 §6.2).
        let c = service
            .submit(SubmitRequest::new(&reg_c, Principal::user("alice")))
            .unwrap();
        let c_exec = c.execution_id.clone().unwrap();
        let c_wait = wait_for_execution(&service, &c_exec, |s| {
            s.status == ExecutionState::WaitingRetry
        });
        assert_eq!(c_wait.failure_reason(), Some(FailureReason::SpawnFailed));
        assert_eq!(c_wait.exit_code, None);
        clock.advance_secs(2);
        assert_eq!(service.process_due_retries().unwrap(), 1);
        let c_final = wait_for_execution(&service, &c_exec, |s| s.status.is_terminal());
        assert_eq!(c_final.status, ExecutionState::Succeeded);
        assert_eq!(c_final.attempt, 2);
        let c_attempts = env
            .db
            .read_json(
                "SELECT attempt_no, state, failure_reason FROM attempts
                 WHERE execution_id = ?1 ORDER BY attempt_no",
                &[&c_exec],
            )
            .unwrap();
        assert_eq!(c_attempts.len(), 2);
        assert_eq!(c_attempts[0]["state"].as_str(), Some("failed"));
        assert_eq!(c_attempts[0]["failure_reason"].as_str(), Some("spawn_failed"));
        assert_eq!(c_attempts[1]["state"].as_str(), Some("succeeded"));
    }

    #[test]
    fn stop_execution_cancels_waiting_retry_and_prevents_new_attempt() {
        let env = TempEnv::new("stop-wait");
        let clock = Arc::new(TestClock::new(t0()));
        let authorizer = Arc::new(TestAuthorizer::new());
        let executor = Arc::new(ScriptedExecutor::new(vec![
            Step::Immediate(ExecutorOutcome::Exited { exit_code: 2 }),
        ]));
        let (_pkg, reg) = register_task(&env, "stop-wait", policy(OverlapPolicy::Skip, 3, 5));
        let service = env.service(components(clock.clone(), authorizer, executor.clone()));

        let receipt = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")))
            .unwrap();
        let exec_id = receipt.execution_id.clone().unwrap();
        wait_for_execution(&service, &exec_id, |s| s.status == ExecutionState::WaitingRetry);
        assert!(service.has_frozen_input(&exec_id));
        assert_eq!(service.process_due_retries().unwrap(), 0);

        let snap = service.stop_execution(&exec_id).unwrap();
        assert_eq!(snap.status, ExecutionState::Cancelled);
        assert_eq!(snap.failure_reason(), Some(FailureReason::UserCancelled));
        assert_eq!(snap.next_retry_at, None);
        assert!(snap.finished_at.is_some());
        assert!(!service.has_frozen_input(&exec_id));

        clock.advance_secs(3600);
        assert_eq!(service.process_due_retries().unwrap(), 0);
        assert_eq!(count(&env.db, "attempts"), 1);
        assert_eq!(executor.calls(), 1);
        let err = service.stop_execution(&exec_id).unwrap_err();
        assert_eq!(err.code, TaskErrorCode::Conflict);
        let final_view = service.get_request(&receipt.request_id).unwrap().unwrap();
        assert_eq!(final_view.status, RequestStatus::Started);
    }

    #[test]
    fn stop_running_execution_cancels_attempt_and_dequeues_next_request() {
        let env = TempEnv::new("stop-run");
        let clock = Arc::new(TestClock::new(t0()));
        let authorizer = Arc::new(TestAuthorizer::new());
        let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block, Step::Block]));
        let (_pkg, reg) = register_task(
            &env,
            "stop-run",
            policy(OverlapPolicy::QueueOne, 2, 5),
        );
        let service = env.service(components(clock.clone(), authorizer, executor.clone()));

        let first = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")))
            .unwrap();
        let first_exec = first.execution_id.clone().unwrap();
        executor.wait_entered(1);
        let queued = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")))
            .unwrap();
        assert_eq!(queued.outcome, RequestOutcome::Queued);

        let stopping = service.stop_execution(&first_exec).unwrap();
        assert_eq!(stopping.status, ExecutionState::Stopping);
        let first_final = wait_for_execution(&service, &first_exec, |s| s.status.is_terminal());
        assert_eq!(first_final.status, ExecutionState::Cancelled);
        assert_eq!(first_final.failure_reason(), Some(FailureReason::UserCancelled));
        assert_eq!(first_final.attempt, 1);

        let started = wait_for_request(&service, &queued.request_id, |v| {
            v.status == RequestStatus::Started && v.execution_id.is_some()
        });
        let second_exec = started.execution_id.clone().unwrap();
        executor.wait_entered(2);
        assert!(!service.has_frozen_input(&first_exec));
        assert!(service.has_frozen_input(&second_exec));
        wait_for_execution(&service, &second_exec, |s| {
            s.status == ExecutionState::Running && s.attempt == 1
        });

        // A stop signal is never retried.
        clock.advance_secs(60);
        assert_eq!(service.process_due_retries().unwrap(), 0);
        assert_eq!(count(&env.db, "attempts"), 2);
        let first_attempts = env
            .db
            .read_json(
                "SELECT state, failure_reason FROM attempts WHERE execution_id = ?1",
                &[&first_exec],
            )
            .unwrap();
        assert_eq!(first_attempts.len(), 1);
        assert_eq!(first_attempts[0]["state"].as_str(), Some("cancelled"));
        assert_eq!(first_attempts[0]["failure_reason"].as_str(), Some("user_cancelled"));

        executor.release(&second_exec, 1, ExecutorOutcome::Exited { exit_code: 0 });
        wait_for_execution(&service, &second_exec, |s| s.status == ExecutionState::Succeeded);
        assert!(!service.has_frozen_input(&second_exec));
        assert_eq!(service.frozen_input_count(), 0);
    }

    #[test]
    fn process_wait_never_holds_a_transaction_or_target_lock_and_retry_is_not_duplicated() {
        let env = TempEnv::new("no-txn");
        let clock = Arc::new(TestClock::new(t0()));
        let authorizer = Arc::new(TestAuthorizer::new());
        let executor = Arc::new(ScriptedExecutor::new(vec![
            Step::Block,
            Step::Block,
            started_success(),
        ]));
        let (_pkg, reg) = register_task(
            &env,
            "no-txn",
            policy(OverlapPolicy::QueueOne, 1, 5),
        );
        let service = env.service(components(clock.clone(), authorizer, executor.clone()));

        let receipt = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")))
            .unwrap();
        let exec_id = receipt.execution_id.clone().unwrap();
        executor.wait_entered(1);

        // While the attempt is blocked in the executor, an independent
        // SQLite connection can still commit a write transaction (no open
        // transaction / no busy lock held by the service across process wait).
        let other = Database::open_file(&env.db_path).unwrap();
        let started_at = Instant::now();
        other
            .with_write_txn(|tx| {
                tx.execute(
                    "INSERT INTO settings (key, value_json) VALUES ('probe', '1')",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        assert!(started_at.elapsed() < TestDuration::from_secs(2));

        // Admission for the same target is not blocked on the running process
        // (queue_one accepts a queued request immediately).
        let queued = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")))
            .unwrap();
        assert_eq!(queued.outcome, RequestOutcome::Queued);
        // process_due_retries is a no-op for an actively running execution.
        assert_eq!(service.process_due_retries().unwrap(), 0);
        assert_eq!(count(&env.db, "attempts"), 1);

        executor.release(&exec_id, 1, ExecutorOutcome::Exited { exit_code: 2 });
        wait_for_execution(&service, &exec_id, |s| {
            s.status == ExecutionState::WaitingRetry && s.attempt == 1
        });

        // Even if process_due_retries is called twice after the due instant,
        // only one retry attempt is created.
        clock.advance_secs(5);
        let first = service.process_due_retries().unwrap();
        let second = service.process_due_retries().unwrap();
        assert_eq!(first, 1);
        assert_eq!(second, 0);
        executor.wait_entered(2);
        wait_for_execution(&service, &exec_id, |s| {
            s.status == ExecutionState::Running && s.attempt == 2
        });
        assert_eq!(count(&env.db, "attempts"), 2);
        // Retry began, then the queued request dequeues only after the retry
        // execution reaches a terminal state (waiting_retry occupies the slot).
        let still_queued = service.get_request(&queued.request_id).unwrap().unwrap();
        assert_eq!(still_queued.status, RequestStatus::Queued);
        assert_eq!(count(&env.db, "executions"), 1);

        executor.release(&exec_id, 2, ExecutorOutcome::Exited { exit_code: 0 });
        wait_for_execution(&service, &exec_id, |s| s.status == ExecutionState::Succeeded);
        let dequeued = wait_for_request(&service, &queued.request_id, |v| {
            v.status == RequestStatus::Started && v.execution_id.is_some()
        });
        let queued_exec = dequeued.execution_id.clone().unwrap();
        wait_for_execution(&service, &queued_exec, |s| s.status == ExecutionState::Succeeded);
        assert_eq!(count(&env.db, "executions"), 2);
        assert_eq!(count(&env.db, "attempts"), 3);
    }

    #[test]
    fn stop_all_cancels_queued_request_then_stops_active_executions() {
        let env = TempEnv::new("stop-all");
        let clock = Arc::new(TestClock::new(t0()));
        let authorizer = Arc::new(TestAuthorizer::new());
        let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block]));
        let (_pkg, reg) = register_task(
            &env,
            "stop-all",
            policy(OverlapPolicy::QueueOne, 0, 30),
        );
        let service = env.service(components(clock, authorizer, executor.clone()));

        let first = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")))
            .unwrap();
        let first_exec = first.execution_id.clone().unwrap();
        executor.wait_entered(1);
        let queued = service
            .submit(SubmitRequest::new(&reg, Principal::user("alice")))
            .unwrap();
        assert_eq!(queued.outcome, RequestOutcome::Queued);

        let stopped = service.stop_all_for_registration(&reg).unwrap();
        assert_eq!(stopped.len(), 1);
        assert!(matches!(
            stopped[0].status,
            ExecutionState::Stopping | ExecutionState::Cancelled
        ));
        let queued_view = service.get_request(&queued.request_id).unwrap().unwrap();
        assert_eq!(queued_view.status, RequestStatus::Cancelled);
        assert_eq!(queued_view.reason, Some(RequestReason::User));
        assert!(!service.has_frozen_input(&queued.request_id));

        let final_snap = wait_for_execution(&service, &first_exec, |s| s.status.is_terminal());
        assert_eq!(final_snap.status, ExecutionState::Cancelled);
        // The cancelled queue slot was never dequeued.
        assert_eq!(count(&env.db, "executions"), 1);
        assert_eq!(count(&env.db, "attempts"), 1);
        assert_eq!(service.frozen_input_count(), 0);
        assert!(service.stop_all().unwrap().is_empty());
    }
}
