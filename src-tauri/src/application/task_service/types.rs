//! Shared task-service types: errors, execution seams, public DTOs and
//! in-memory runtime state definitions.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use zeroize::Zeroizing;

use super::execution::{ProcessExecutor, ScriptExecutor};
use super::state::RunControl;
use crate::application::ai_gateway::AiGateway;
use crate::application::request_repository::{Principal, TriggerType};
use crate::domain::types::{ExecutionState, FailureReason};
use crate::infrastructure::db::{Database, DbError};
use crate::platform::windows::credentials::RequestKeyStore;
use crate::protocol::event_parser::EventKind;
use crate::protocol::manifest_loader::HostSupport;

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

pub(super) fn task_error_to_db(error: TaskError) -> DbError {
    DbError::Msg(format!("TASKERR:{}:{}", error.code.as_str(), error.message))
}

pub(super) fn db_error_to_task(error: DbError) -> TaskError {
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

pub(super) type TaskEventSink = Arc<dyn Fn(EventKind) + Send + Sync>;

/// Execution snapshot change listener registered by runtime layers (watch).
pub type ExecutionListener = Arc<dyn Fn(&str) + Send + Sync>;

// ---------------------------------------------------------------------------
// Public request / snapshot types
// ---------------------------------------------------------------------------

/// Schedule high-water commit accompanying a scheduled request admission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleAcceptance {
    pub schedule_id: String,
    pub expected_spec_json: String,
    pub scheduled_at: String,
    pub next_occurrence_utc: String,
}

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct StageInfo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ProgressInfo {
    pub current: f64,
    pub total: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Runtime stage/progress update derived from one protocol event
/// (doc/03 §11–§12, §28.3).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExecutionUpdate {
    pub stage: Option<StageInfo>,
    pub progress: Option<ProgressInfo>,
}

impl ExecutionUpdate {
    pub fn from_event(kind: &EventKind) -> Option<Self> {
        match kind {
            EventKind::Status(event) => Some(Self {
                stage: Some(StageInfo {
                    phase: event.phase.clone(),
                    message: Some(event.message.clone()),
                }),
                progress: None,
            }),
            EventKind::Progress(event) => Some(Self {
                stage: None,
                progress: Some(ProgressInfo {
                    current: event.current,
                    total: Some(event.total),
                    message: event.message.clone(),
                }),
            }),
            _ => None,
        }
    }
}

/// `getExecution` snapshot (doc/03 §28.3). Stage/progress are populated by
/// the runtime/watch layer (Task 2.3); this service reports them as null.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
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
    /// Optional local AI gateway used to inject run-scoped `PM_AI_TOKEN`
    /// environment variables and revoke them when the attempt finishes.
    pub ai_gateway: Option<AiGateway>,
}

impl TaskComponents {
    pub fn new() -> Self {
        Self {
            clock: Arc::new(SystemClock),
            authorizer: Arc::new(AllowAllAuthorizer),
            executor: Arc::new(ProcessExecutor),
            host: HostSupport::v1_3_default(),
            ai_gateway: None,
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

    pub fn with_ai_gateway(mut self, gateway: AiGateway) -> Self {
        self.ai_gateway = Some(gateway);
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
pub(super) struct FrozenInput {
    pub(super) canonical: Zeroizing<Vec<u8>>,
    /// Package generation frozen at admission; retries must not run a newer
    /// package generation (doc/03 §30.2).
    pub(super) package_generation: i64,
    /// Authorization revision frozen at admission; retries re-verify it.
    pub(super) authorization_revision: i64,
}

impl FrozenInput {
    pub(super) fn from_resolved(
        resolved: &Map<String, Value>,
        package_generation: i64,
        authorization_revision: i64,
    ) -> Result<Self, TaskError> {
        let bytes = serde_json::to_vec(resolved)
            .map_err(|e| TaskError::new(TaskErrorCode::Internal, e.to_string()))?;
        Ok(Self {
            canonical: Zeroizing::new(bytes),
            package_generation,
            authorization_revision,
        })
    }

    pub(super) fn resolved(&self) -> Result<Map<String, Value>, TaskError> {
        serde_json::from_slice(&self.canonical)
            .map_err(|e| TaskError::new(TaskErrorCode::Internal, e.to_string()))
    }
}

#[derive(Clone)]
pub(super) struct QueuedSnapshot {
    pub(super) registration_id: String,
    pub(super) package_generation: i64,
    pub(super) authorization_revision: i64,
}

#[derive(Debug, Clone)]
pub(super) struct AttemptUpdateState {
    pub(super) attempt_no: u32,
    pub(super) stage: Option<StageInfo>,
    pub(super) progress: Option<ProgressInfo>,
    pub(super) closed: bool,
}

#[cfg(test)]
#[derive(Default)]
pub(super) struct TestHooks {
    pub(super) submit_after_commit: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    pub(super) dequeue_after_commit: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

pub(super) struct TaskServiceInner {
    pub(super) db: Arc<Database>,
    pub(super) data_dir: PathBuf,
    pub(super) key_store: Arc<RequestKeyStore>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) authorizer: Arc<dyn TaskAuthorizer>,
    pub(super) executor: Arc<dyn ScriptExecutor>,
    pub(super) host: HostSupport,
    pub(super) ai_gateway: Option<AiGateway>,
    pub(super) target_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    pub(super) exec_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    pub(super) frozen: Mutex<HashMap<String, FrozenInput>>,
    pub(super) queued: Mutex<HashMap<String, QueuedSnapshot>>,
    pub(super) runtimes: Mutex<HashMap<String, Arc<RunControl>>>,
    pub(super) revisions: Mutex<HashMap<String, u64>>,
    pub(super) attempt_updates: Mutex<HashMap<String, AttemptUpdateState>>,
    pub(super) listeners: Mutex<Vec<(u64, ExecutionListener)>>,
    pub(super) next_listener_id: AtomicU64,
    pub(super) shutting_down: AtomicBool,
    #[cfg(test)]
    pub(super) hooks: TestHooks,
}

/// Cloneable application service handle. All workers hold the shared inner
/// state; no database transaction is ever held across a process wait.
#[derive(Clone)]
pub struct TaskService {
    pub(super) inner: Arc<TaskServiceInner>,
}

#[derive(Clone)]
pub(super) struct PendingLaunch {
    pub(super) execution_id: String,
    pub(super) request_id: String,
    pub(super) task_id: String,
    pub(super) registration_id: String,
}

#[derive(Clone)]
pub(super) struct PendingAttempt {
    pub(super) execution_id: String,
    pub(super) request_id: String,
    pub(super) task_id: String,
    pub(super) registration_id: String,
    pub(super) attempt_no: u32,
    pub(super) run_id: String,
    pub(super) started_at: DateTime<Utc>,
}

pub(super) fn format_ts(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Millis, true)
}
