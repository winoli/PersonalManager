//! SQL repository for task requests, idempotency tombstones, executions and
//! attempts (doc/03 §28.1–§28.2, doc/02 §10.4, §13.1).
//!
//! All state changes run on a caller-owned `with_write_txn` transaction so
//! request/execution/attempt state, Activity projections and the global
//! read-model revision commit atomically. Frozen input values never enter
//! this layer: only the redacted `inputs_digest` and the keyed HMAC live in
//! SQLite.

use crate::domain::request_state::{CancelReason, RequestOutcome, RequestStatus, SkipReason};
use crate::domain::types::{
    AttemptState, ExecutionState, FailureReason, OverlapPolicy,
};
use crate::infrastructure::db::{Database, DbError, ReadRow};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;

// ---------------------------------------------------------------------------
// Small persistence enums / value objects
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalType {
    User,
    System,
    ExternalCaller,
    Plugin,
}

impl PrincipalType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::System => "system",
            Self::ExternalCaller => "external_caller",
            Self::Plugin => "plugin",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "user" => Some(Self::User),
            "system" => Some(Self::System),
            "external_caller" => Some(Self::ExternalCaller),
            "plugin" => Some(Self::Plugin),
            _ => None,
        }
    }
}

/// Immutable caller identity: the subject key for authorization and
/// idempotency scope.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Principal {
    pub principal_type: PrincipalType,
    pub principal_id: String,
}

impl Principal {
    pub fn new(principal_type: PrincipalType, principal_id: impl Into<String>) -> Self {
        Self {
            principal_type,
            principal_id: principal_id.into(),
        }
    }

    pub fn user(principal_id: impl Into<String>) -> Self {
        Self::new(PrincipalType::User, principal_id)
    }

    pub fn system(principal_id: impl Into<String>) -> Self {
        Self::new(PrincipalType::System, principal_id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum TriggerType {
    Manual,
    Schedule,
    Api,
    Mcp,
    Plugin,
}

impl TriggerType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Schedule => "schedule",
            Self::Api => "api",
            Self::Mcp => "mcp",
            Self::Plugin => "plugin",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "manual" => Some(Self::Manual),
            "schedule" => Some(Self::Schedule),
            "api" => Some(Self::Api),
            "mcp" => Some(Self::Mcp),
            "plugin" => Some(Self::Plugin),
            _ => None,
        }
    }
}

/// Request skip/cancel reason persisted in `task_requests.reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum RequestReason {
    Overlap,
    ParallelLimit,
    User,
    Shutdown,
    Recovery,
    AuthorizationChanged,
    PackageChanged,
    ValidationFailed,
}

impl RequestReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Overlap => "overlap",
            Self::ParallelLimit => "parallel_limit",
            Self::User => "user",
            Self::Shutdown => "shutdown",
            Self::Recovery => "recovery",
            Self::AuthorizationChanged => "authorization_changed",
            Self::PackageChanged => "package_changed",
            Self::ValidationFailed => "validation_failed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "overlap" => Some(Self::Overlap),
            "parallel_limit" => Some(Self::ParallelLimit),
            "user" => Some(Self::User),
            "shutdown" => Some(Self::Shutdown),
            "recovery" => Some(Self::Recovery),
            "authorization_changed" => Some(Self::AuthorizationChanged),
            "package_changed" => Some(Self::PackageChanged),
            "validation_failed" => Some(Self::ValidationFailed),
            _ => None,
        }
    }
}

impl From<SkipReason> for RequestReason {
    fn from(reason: SkipReason) -> Self {
        match reason {
            SkipReason::Overlap => Self::Overlap,
            SkipReason::ParallelLimit => Self::ParallelLimit,
        }
    }
}

impl From<CancelReason> for RequestReason {
    fn from(reason: CancelReason) -> Self {
        match reason {
            CancelReason::User => Self::User,
            CancelReason::Shutdown => Self::Shutdown,
            CancelReason::Recovery => Self::Recovery,
            CancelReason::AuthorizationChanged => Self::AuthorizationChanged,
            CancelReason::PackageChanged => Self::PackageChanged,
            CancelReason::ValidationFailed => Self::ValidationFailed,
        }
    }
}

pub fn parse_execution_state(raw: &str) -> Result<ExecutionState, DbError> {
    match raw {
        "starting" => Ok(ExecutionState::Starting),
        "running" => Ok(ExecutionState::Running),
        "waiting_retry" => Ok(ExecutionState::WaitingRetry),
        "stopping" => Ok(ExecutionState::Stopping),
        "succeeded" => Ok(ExecutionState::Succeeded),
        "failed" => Ok(ExecutionState::Failed),
        "timed_out" => Ok(ExecutionState::TimedOut),
        "cancelled" => Ok(ExecutionState::Cancelled),
        "interrupted" => Ok(ExecutionState::Interrupted),
        other => Err(DbError::Msg(format!("unknown execution state `{other}`"))),
    }
}

fn parse_attempt_state(raw: &str) -> Result<AttemptState, DbError> {
    match raw {
        "created" => Ok(AttemptState::Created),
        "starting" => Ok(AttemptState::Starting),
        "running" => Ok(AttemptState::Running),
        "stopping" => Ok(AttemptState::Stopping),
        "succeeded" => Ok(AttemptState::Succeeded),
        "failed" => Ok(AttemptState::Failed),
        "timed_out" => Ok(AttemptState::TimedOut),
        "cancelled" => Ok(AttemptState::Cancelled),
        "interrupted" => Ok(AttemptState::Interrupted),
        other => Err(DbError::Msg(format!("unknown attempt state `{other}`"))),
    }
}

pub fn parse_failure_reason(raw: &str) -> Result<FailureReason, DbError> {
    match raw {
        "non_zero_exit" => Ok(FailureReason::NonZeroExit),
        "spawn_failed" => Ok(FailureReason::SpawnFailed),
        "timed_out" => Ok(FailureReason::TimedOut),
        "user_cancelled" => Ok(FailureReason::UserCancelled),
        "client_interrupted" => Ok(FailureReason::ClientInterrupted),
        other => Err(DbError::Msg(format!("unknown failure reason `{other}`"))),
    }
}

pub fn execution_state_str(state: ExecutionState) -> &'static str {
    match state {
        ExecutionState::Starting => "starting",
        ExecutionState::Running => "running",
        ExecutionState::WaitingRetry => "waiting_retry",
        ExecutionState::Stopping => "stopping",
        ExecutionState::Succeeded => "succeeded",
        ExecutionState::Failed => "failed",
        ExecutionState::TimedOut => "timed_out",
        ExecutionState::Cancelled => "cancelled",
        ExecutionState::Interrupted => "interrupted",
    }
}

pub fn attempt_state_str(state: AttemptState) -> &'static str {
    match state {
        AttemptState::Created => "created",
        AttemptState::Starting => "starting",
        AttemptState::Running => "running",
        AttemptState::Stopping => "stopping",
        AttemptState::Succeeded => "succeeded",
        AttemptState::Failed => "failed",
        AttemptState::TimedOut => "timed_out",
        AttemptState::Cancelled => "cancelled",
        AttemptState::Interrupted => "interrupted",
    }
}

pub fn failure_reason_str(reason: FailureReason) -> &'static str {
    match reason {
        FailureReason::NonZeroExit => "non_zero_exit",
        FailureReason::SpawnFailed => "spawn_failed",
        FailureReason::TimedOut => "timed_out",
        FailureReason::UserCancelled => "user_cancelled",
        FailureReason::ClientInterrupted => "client_interrupted",
    }
}

pub fn overlap_policy_str(policy: OverlapPolicy) -> &'static str {
    match policy {
        OverlapPolicy::Skip => "skip",
        OverlapPolicy::QueueOne => "queue_one",
        OverlapPolicy::Parallel => "parallel",
    }
}

fn parse_overlap_policy(raw: &str) -> Result<OverlapPolicy, DbError> {
    match raw {
        "skip" => Ok(OverlapPolicy::Skip),
        "queue_one" => Ok(OverlapPolicy::QueueOne),
        "parallel" => Ok(OverlapPolicy::Parallel),
        other => Err(DbError::Msg(format!("unknown overlap policy `{other}`"))),
    }
}

pub fn request_outcome_str(outcome: RequestOutcome) -> &'static str {
    match outcome {
        RequestOutcome::Started => "started",
        RequestOutcome::Queued => "queued",
        RequestOutcome::Skipped => "skipped",
    }
}

pub fn request_status_str(status: RequestStatus) -> &'static str {
    match status {
        RequestStatus::Queued => "queued",
        RequestStatus::Started => "started",
        RequestStatus::Replaced => "replaced",
        RequestStatus::Cancelled => "cancelled",
        RequestStatus::Skipped => "skipped",
    }
}

fn parse_request_outcome(raw: &str) -> Result<RequestOutcome, DbError> {
    match raw {
        "started" => Ok(RequestOutcome::Started),
        "queued" => Ok(RequestOutcome::Queued),
        "skipped" => Ok(RequestOutcome::Skipped),
        other => Err(DbError::Msg(format!("unknown request outcome `{other}`"))),
    }
}

fn parse_request_status(raw: &str) -> Result<RequestStatus, DbError> {
    match raw {
        "queued" => Ok(RequestStatus::Queued),
        "started" => Ok(RequestStatus::Started),
        "replaced" => Ok(RequestStatus::Replaced),
        "cancelled" => Ok(RequestStatus::Cancelled),
        "skipped" => Ok(RequestStatus::Skipped),
        other => Err(DbError::Msg(format!("unknown request status `{other}`"))),
    }
}

// ---------------------------------------------------------------------------
// DTOs / records
// ---------------------------------------------------------------------------

/// Immutable initial receipt returned at admission and replayed for a
/// matching idempotency key (doc/03 §28.1–§28.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RequestReceipt {
    pub request_id: String,
    pub outcome: RequestOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
}

impl RequestReceipt {
    pub fn started(request_id: impl Into<String>, execution_id: impl Into<String>) -> Self {
        Self {
            request_id: request_id.into(),
            outcome: RequestOutcome::Started,
            execution_id: Some(execution_id.into()),
        }
    }

    pub fn queued(request_id: impl Into<String>) -> Self {
        Self {
            request_id: request_id.into(),
            outcome: RequestOutcome::Queued,
            execution_id: None,
        }
    }

    pub fn skipped(request_id: impl Into<String>) -> Self {
        Self {
            request_id: request_id.into(),
            outcome: RequestOutcome::Skipped,
            execution_id: None,
        }
    }
}

/// `getRequest` view (doc/03 §28.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RequestView {
    pub request_id: String,
    pub registration_id: String,
    pub status: RequestStatus,
    pub created_at: String,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<RequestReason>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TaskRequestRecord {
    pub id: String,
    pub registration_id: String,
    pub trigger_type: TriggerType,
    pub principal_type: PrincipalType,
    pub principal_id: String,
    pub package_generation: i64,
    pub scheduled_at: Option<String>,
    pub inputs_digest: Option<String>,
    pub outcome: RequestOutcome,
    pub status: RequestStatus,
    pub reason: Option<RequestReason>,
    pub execution_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl TaskRequestRecord {
    pub fn receipt(&self) -> RequestReceipt {
        RequestReceipt {
            request_id: self.id.clone(),
            outcome: self.outcome,
            execution_id: self.execution_id.clone(),
        }
    }

    pub fn view(&self) -> RequestView {
        RequestView {
            request_id: self.id.clone(),
            registration_id: self.registration_id.clone(),
            status: self.status,
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
            execution_id: self.execution_id.clone(),
            reason: self.reason,
        }
    }
}

/// Idempotency tombstone row (`request_dedup`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DedupRecord {
    pub id: String,
    pub principal_type: PrincipalType,
    pub principal_id: String,
    pub registration_id: String,
    pub idempotency_key: String,
    pub input_hmac: String,
    pub receipt_json: String,
    pub request_id: Option<String>,
    pub created_at: String,
    pub expires_at: String,
}

/// A runnable task target: registration snapshot metadata + explicit policy.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskTarget {
    pub task_id: String,
    pub registration_id: String,
    pub display_name: String,
    pub package_path: String,
    pub package_generation: i64,
    pub authorization_revision: i64,
    pub available: bool,
    pub trusted: bool,
    pub removed_at: Option<String>,
    pub manifest_json: Option<String>,
    pub timeout_seconds: Option<u64>,
    pub max_retries: u32,
    pub retry_interval_seconds: u64,
    pub stop_grace_seconds: u64,
    pub overlap_policy: OverlapPolicy,
    pub max_parallel_executions: u32,
}

impl TaskTarget {
    pub fn is_runnable(&self) -> bool {
        self.available && self.trusted && self.removed_at.is_none()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExecutionRecord {
    pub id: String,
    pub task_id: String,
    pub request_id: String,
    pub state: ExecutionState,
    pub attempt_count: u32,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub next_retry_at: Option<String>,
    pub exit_code: Option<i64>,
    pub failure_reason: Option<FailureReason>,
    pub summary: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AttemptRecord {
    pub id: String,
    pub execution_id: String,
    pub attempt_no: u32,
    pub state: AttemptState,
    pub exit_code: Option<i64>,
    pub failure_reason: Option<FailureReason>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub log_path: Option<String>,
    pub summary: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

// ---------------------------------------------------------------------------
// Row mappers
// ---------------------------------------------------------------------------

fn bad_column(column: usize, message: String) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        column,
        rusqlite::types::Type::Text,
        Box::new(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            message,
        )),
    )
}

fn row_request(row: &rusqlite::Row<'_>) -> rusqlite::Result<TaskRequestRecord> {
    let trigger_raw: String = row.get(2)?;
    let principal_raw: String = row.get(3)?;
    let outcome_raw: String = row.get(8)?;
    let status_raw: String = row.get(9)?;
    let reason_raw: Option<String> = row.get(10)?;
    Ok(TaskRequestRecord {
        id: row.get(0)?,
        registration_id: row.get(1)?,
        trigger_type: TriggerType::parse(&trigger_raw)
            .ok_or_else(|| bad_column(2, format!("bad trigger `{trigger_raw}`")))?,
        principal_type: PrincipalType::parse(&principal_raw)
            .ok_or_else(|| bad_column(3, format!("bad principal `{principal_raw}`")))?,
        principal_id: row.get(4)?,
        package_generation: row.get(5)?,
        scheduled_at: row.get(6)?,
        inputs_digest: row.get(7)?,
        outcome: parse_request_outcome(&outcome_raw)
            .map_err(|e| bad_column(8, e.to_string()))?,
        status: parse_request_status(&status_raw)
            .map_err(|e| bad_column(9, e.to_string()))?,
        reason: match reason_raw {
            Some(raw) => Some(RequestReason::parse(&raw).ok_or_else(|| {
                bad_column(10, format!("bad request reason `{raw}`"))
            })?),
            None => None,
        },
        execution_id: row.get(11)?,
        created_at: row.get(12)?,
        updated_at: row.get(13)?,
    })
}

fn row_request_from_read(row: &ReadRow) -> Result<TaskRequestRecord, DbError> {
    let text = |key: &str| -> Result<String, DbError> {
        row.get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| DbError::Msg(format!("task_requests.{key} missing")))
    };
    let opt_text = |key: &str| -> Result<Option<String>, DbError> {
        match row.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(value)) => Ok(Some(value.clone())),
            Some(_) => Err(DbError::Msg(format!("task_requests.{key} is not text"))),
        }
    };
    let trigger_raw = text("trigger_type")?;
    let principal_raw = text("principal_type")?;
    let outcome_raw = text("outcome")?;
    let status_raw = text("status")?;
    let reason = match opt_text("reason")? {
        Some(raw) => Some(
            RequestReason::parse(&raw)
                .ok_or_else(|| DbError::Msg(format!("bad request reason `{raw}`")))?,
        ),
        None => None,
    };
    Ok(TaskRequestRecord {
        id: text("id")?,
        registration_id: text("registration_id")?,
        trigger_type: TriggerType::parse(&trigger_raw)
            .ok_or_else(|| DbError::Msg(format!("bad trigger `{trigger_raw}`")))?,
        principal_type: PrincipalType::parse(&principal_raw)
            .ok_or_else(|| DbError::Msg(format!("bad principal `{principal_raw}`")))?,
        principal_id: text("principal_id")?,
        package_generation: row
            .get("package_generation")
            .and_then(Value::as_i64)
            .ok_or_else(|| DbError::Msg("task_requests.package_generation missing".into()))?,
        scheduled_at: opt_text("scheduled_at")?,
        inputs_digest: opt_text("inputs_digest")?,
        outcome: parse_request_outcome(&outcome_raw)?,
        status: parse_request_status(&status_raw)?,
        reason,
        execution_id: opt_text("execution_id")?,
        created_at: text("created_at")?,
        updated_at: text("updated_at")?,
    })
}

const REQUEST_COLUMNS: &str = "id, registration_id, trigger_type, principal_type, principal_id, \
    package_generation, scheduled_at, inputs_digest, outcome, status, reason, execution_id, \
    created_at, updated_at";

fn row_execution(row: &rusqlite::Row<'_>) -> rusqlite::Result<ExecutionRecord> {
    let state_raw: String = row.get(3)?;
    let exit_code: Option<i64> = row.get(8)?;
    let failure_raw: Option<String> = row.get(9)?;
    let attempt_raw: i64 = row.get(4)?;
    Ok(ExecutionRecord {
        id: row.get(0)?,
        task_id: row.get(1)?,
        request_id: row.get(2)?,
        state: parse_execution_state(&state_raw).map_err(|e| bad_column(3, e.to_string()))?,
        attempt_count: u32::try_from(attempt_raw)
            .map_err(|_| bad_column(4, format!("bad attempt_count {attempt_raw}")))?,
        started_at: row.get(5)?,
        finished_at: row.get(6)?,
        next_retry_at: row.get(7)?,
        exit_code,
        failure_reason: match failure_raw {
            Some(raw) => Some(
                parse_failure_reason(&raw).map_err(|e| bad_column(9, e.to_string()))?,
            ),
            None => None,
        },
        summary: row.get(10)?,
        created_at: row.get(11)?,
        updated_at: row.get(12)?,
    })
}

const EXECUTION_COLUMNS: &str = "id, task_id, request_id, state, attempt_count, started_at, \
    finished_at, next_retry_at, exit_code, failure_reason, summary, created_at, updated_at";

fn row_attempt(row: &rusqlite::Row<'_>) -> rusqlite::Result<AttemptRecord> {
    let state_raw: String = row.get(3)?;
    let failure_raw: Option<String> = row.get(5)?;
    let attempt_raw: i64 = row.get(2)?;
    Ok(AttemptRecord {
        id: row.get(0)?,
        execution_id: row.get(1)?,
        attempt_no: u32::try_from(attempt_raw)
            .map_err(|_| bad_column(2, format!("bad attempt_no {attempt_raw}")))?,
        state: parse_attempt_state(&state_raw).map_err(|e| bad_column(3, e.to_string()))?,
        exit_code: row.get(4)?,
        failure_reason: match failure_raw {
            Some(raw) => Some(
                parse_failure_reason(&raw).map_err(|e| bad_column(5, e.to_string()))?,
            ),
            None => None,
        },
        started_at: row.get(6)?,
        finished_at: row.get(7)?,
        log_path: row.get(8)?,
        summary: row.get(9)?,
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
    })
}

const ATTEMPT_COLUMNS: &str = "id, execution_id, attempt_no, state, exit_code, failure_reason, \
    started_at, finished_at, log_path, summary, created_at, updated_at";

// ---------------------------------------------------------------------------
// Reads
// ---------------------------------------------------------------------------

pub fn load_request(db: &Database, request_id: &str) -> Result<Option<TaskRequestRecord>, DbError> {
    let sql = format!("SELECT {REQUEST_COLUMNS} FROM task_requests WHERE id = ?1");
    let rows = db.read_json(&sql, &[&request_id])?;
    rows.first().map(row_request_from_read).transpose()
}

pub fn queued_request(
    db: &Database,
    registration_id: &str,
) -> Result<Option<TaskRequestRecord>, DbError> {
    let sql = format!(
        "SELECT {REQUEST_COLUMNS} FROM task_requests \
         WHERE registration_id = ?1 AND status = 'queued' LIMIT 1"
    );
    let rows = db.read_json(&sql, &[&registration_id])?;
    rows.first().map(row_request_from_read).transpose()
}

pub fn load_request_tx(
    conn: &Connection,
    request_id: &str,
) -> Result<Option<TaskRequestRecord>, DbError> {
    let sql = format!("SELECT {REQUEST_COLUMNS} FROM task_requests WHERE id = ?1");
    conn.query_row(&sql, params![request_id], row_request)
        .optional()
        .map_err(DbError::from)
}

pub fn queued_request_tx(
    conn: &Connection,
    registration_id: &str,
) -> Result<Option<TaskRequestRecord>, DbError> {
    let sql = format!(
        "SELECT {REQUEST_COLUMNS} FROM task_requests \
         WHERE registration_id = ?1 AND status = 'queued' LIMIT 1"
    );
    conn.query_row(&sql, params![registration_id], row_request)
        .optional()
        .map_err(DbError::from)
}

pub fn load_target_tx(
    conn: &Connection,
    registration_id: &str,
) -> Result<Option<TaskTarget>, DbError> {
    conn.query_row(
        "SELECT t.id, t.registration_id, t.display_name, r.path, r.package_generation,
                r.authorization_revision, r.available, r.trusted, r.removed_at, r.manifest_json,
                t.timeout_seconds, t.max_retries, t.retry_interval_seconds, t.stop_grace_seconds,
                t.overlap_policy, t.max_parallel_executions
         FROM task_definitions t
         JOIN registered_scripts r ON r.id = t.registration_id
         WHERE t.registration_id = ?1 AND r.kind = 'task'
         LIMIT 1",
        params![registration_id],
        |row| {
            let available: i64 = row.get(6)?;
            let trusted: i64 = row.get(7)?;
            let timeout: Option<i64> = row.get(10)?;
            let max_retries: i64 = row.get(11)?;
            let retry_interval: i64 = row.get(12)?;
            let stop_grace: i64 = row.get(13)?;
            let overlap_raw: String = row.get(14)?;
            let max_parallel: i64 = row.get(15)?;
            Ok(TaskTarget {
                task_id: row.get(0)?,
                registration_id: row.get(1)?,
                display_name: row.get(2)?,
                package_path: row.get(3)?,
                package_generation: row.get(4)?,
                authorization_revision: row.get(5)?,
                available: available != 0,
                trusted: trusted != 0,
                removed_at: row.get(8)?,
                manifest_json: row.get(9)?,
                timeout_seconds: timeout.and_then(|v| u64::try_from(v).ok()),
                max_retries: u32::try_from(max_retries)
                    .map_err(|_| bad_column(11, "bad max_retries".into()))?,
                retry_interval_seconds: u64::try_from(retry_interval)
                    .map_err(|_| bad_column(12, "bad retry_interval_seconds".into()))?,
                stop_grace_seconds: u64::try_from(stop_grace)
                    .map_err(|_| bad_column(13, "bad stop_grace_seconds".into()))?,
                overlap_policy: parse_overlap_policy(&overlap_raw)
                    .map_err(|e| bad_column(14, e.to_string()))?,
                max_parallel_executions: u32::try_from(max_parallel)
                    .map_err(|_| bad_column(15, "bad max_parallel_executions".into()))?,
            })
        },
    )
    .optional()
    .map_err(DbError::from)
}

/// Read-only target load (used when building an attempt context outside a
/// write transaction).
pub fn load_target(db: &Database, registration_id: &str) -> Result<Option<TaskTarget>, DbError> {
    let rows = db.read_json(
        "SELECT t.id AS task_id, t.registration_id AS registration_id,
                t.display_name AS display_name, r.path AS package_path,
                r.package_generation AS package_generation,
                r.authorization_revision AS authorization_revision,
                r.available AS available, r.trusted AS trusted,
                r.removed_at AS removed_at, r.manifest_json AS manifest_json,
                t.timeout_seconds AS timeout_seconds, t.max_retries AS max_retries,
                t.retry_interval_seconds AS retry_interval_seconds,
                t.stop_grace_seconds AS stop_grace_seconds,
                t.overlap_policy AS overlap_policy,
                t.max_parallel_executions AS max_parallel_executions
         FROM task_definitions t
         JOIN registered_scripts r ON r.id = t.registration_id
         WHERE t.registration_id = ?1 AND r.kind = 'task'
         LIMIT 1",
        &[&registration_id],
    )?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let text = |key: &str| -> Result<String, DbError> {
        row.get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| DbError::Msg(format!("target.{key} missing")))
    };
    let int = |key: &str| -> Result<i64, DbError> {
        row.get(key)
            .and_then(Value::as_i64)
            .ok_or_else(|| DbError::Msg(format!("target.{key} missing")))
    };
    let flag = |key: &str| -> Result<bool, DbError> { Ok(int(key)? != 0) };
    let overlap_raw = text("overlap_policy")?;
    let overlap_policy = match overlap_raw.as_str() {
        "skip" => OverlapPolicy::Skip,
        "queue_one" => OverlapPolicy::QueueOne,
        "parallel" => OverlapPolicy::Parallel,
        other => return Err(DbError::Msg(format!("bad overlap policy `{other}`"))),
    };
    Ok(Some(TaskTarget {
        task_id: text("task_id")?,
        registration_id: text("registration_id")?,
        display_name: text("display_name")?,
        package_path: text("package_path")?,
        package_generation: int("package_generation")?,
        authorization_revision: int("authorization_revision")?,
        available: flag("available")?,
        trusted: flag("trusted")?,
        removed_at: row
            .get("removed_at")
            .and_then(Value::as_str)
            .map(str::to_owned),
        manifest_json: row
            .get("manifest_json")
            .and_then(Value::as_str)
            .map(str::to_owned),
        timeout_seconds: row
            .get("timeout_seconds")
            .and_then(Value::as_i64)
            .and_then(|v| u64::try_from(v).ok()),
        max_retries: u32::try_from(int("max_retries")?)
            .map_err(|_| DbError::Msg("bad max_retries".into()))?,
        retry_interval_seconds: u64::try_from(int("retry_interval_seconds")?)
            .map_err(|_| DbError::Msg("bad retry_interval_seconds".into()))?,
        stop_grace_seconds: u64::try_from(int("stop_grace_seconds")?)
            .map_err(|_| DbError::Msg("bad stop_grace_seconds".into()))?,
        overlap_policy,
        max_parallel_executions: u32::try_from(int("max_parallel_executions")?)
            .map_err(|_| DbError::Msg("bad max_parallel_executions".into()))?,
    }))
}

/// Read-only execution load (precondition checks outside a write transaction).
pub fn load_execution(
    db: &Database,
    execution_id: &str,
) -> Result<Option<ExecutionRecord>, DbError> {
    let sql = format!("SELECT {EXECUTION_COLUMNS} FROM executions WHERE id = ?1");
    let rows = db.read_json(&sql, &[&execution_id])?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let text = |key: &str| -> Result<String, DbError> {
        row.get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| DbError::Msg(format!("executions.{key} missing")))
    };
    let opt_text = |key: &str| -> Option<String> {
        row.get(key).and_then(Value::as_str).map(str::to_owned)
    };
    let attempt_raw = row
        .get("attempt_count")
        .and_then(Value::as_i64)
        .ok_or_else(|| DbError::Msg("executions.attempt_count missing".into()))?;
    let state = parse_execution_state(&text("state")?)?;
    let failure_reason = match opt_text("failure_reason") {
        Some(raw) => Some(parse_failure_reason(&raw)?),
        None => None,
    };
    Ok(Some(ExecutionRecord {
        id: text("id")?,
        task_id: text("task_id")?,
        request_id: text("request_id")?,
        state,
        attempt_count: u32::try_from(attempt_raw).map_err(|_| {
            DbError::Msg(format!("bad attempt_count {attempt_raw}"))
        })?,
        started_at: opt_text("started_at"),
        finished_at: opt_text("finished_at"),
        next_retry_at: opt_text("next_retry_at"),
        exit_code: row.get("exit_code").and_then(Value::as_i64),
        failure_reason,
        summary: opt_text("summary"),
        created_at: text("created_at")?,
        updated_at: text("updated_at")?,
    }))
}

pub fn load_execution_tx(
    conn: &Connection,
    execution_id: &str,
) -> Result<Option<ExecutionRecord>, DbError> {
    let sql = format!("SELECT {EXECUTION_COLUMNS} FROM executions WHERE id = ?1");
    conn.query_row(&sql, params![execution_id], row_execution)
        .optional()
        .map_err(DbError::from)
}

pub fn load_attempt_tx(
    conn: &Connection,
    execution_id: &str,
    attempt_no: u32,
) -> Result<Option<AttemptRecord>, DbError> {
    let sql = format!(
        "SELECT {ATTEMPT_COLUMNS} FROM attempts WHERE execution_id = ?1 AND attempt_no = ?2"
    );
    conn.query_row(&sql, params![execution_id, attempt_no as i64], row_attempt)
        .optional()
        .map_err(DbError::from)
}

/// Attempts ordered by attempt number (tests/diagnostics).
pub fn list_attempts_tx(
    conn: &Connection,
    execution_id: &str,
) -> Result<Vec<AttemptRecord>, DbError> {
    let sql = format!(
        "SELECT {ATTEMPT_COLUMNS} FROM attempts WHERE execution_id = ?1 ORDER BY attempt_no ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![execution_id], row_attempt)?;
    let mut attempts = Vec::new();
    for row in rows {
        attempts.push(row?);
    }
    Ok(attempts)
}

/// Active Execution count for overlap/parallel decisions. `waiting_retry`
/// occupies capacity (doc/01 §6.2).
pub fn active_execution_count_tx(conn: &Connection, task_id: &str) -> Result<usize, DbError> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM executions
         WHERE task_id = ?1
           AND state IN ('starting', 'running', 'waiting_retry', 'stopping')",
        params![task_id],
        |row| row.get(0),
    )?;
    Ok(count.max(0) as usize)
}

/// Waiting-retry executions whose retry instant is at or before `now_ts`:
/// `(execution_id, request_id, task_id, registration_id)`.
pub fn due_retry_ids(
    db: &Database,
    now_ts: &str,
) -> Result<Vec<(String, String, String, String)>, DbError> {
    let rows = db.read_json(
        "SELECT e.id AS execution_id, e.request_id AS request_id, e.task_id AS task_id,
                t.registration_id AS registration_id
         FROM executions e
         JOIN task_definitions t ON t.id = e.task_id
         WHERE e.state = 'waiting_retry'
           AND e.next_retry_at IS NOT NULL
           AND e.next_retry_at <= ?1
         ORDER BY e.next_retry_at ASC, e.created_at ASC",
        &[&now_ts],
    )?;
    let mut result = Vec::new();
    for row in rows {
        let field = |key: &str| -> Result<String, DbError> {
            row.get(key)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| DbError::Msg(format!("{key} missing")))
        };
        result.push((
            field("execution_id")?,
            field("request_id")?,
            field("task_id")?,
            field("registration_id")?,
        ));
    }
    Ok(result)
}

/// Active Execution ids for one registration (doc/02 §10.4 all-stop).
pub fn active_execution_ids_tx(
    conn: &Connection,
    registration_id: &str,
) -> Result<Vec<String>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT e.id FROM executions e
         JOIN task_definitions t ON t.id = e.task_id
         WHERE t.registration_id = ?1
           AND e.state IN ('starting', 'running', 'waiting_retry', 'stopping')
         ORDER BY e.created_at ASC",
    )?;
    let rows = stmt.query_map(params![registration_id], |row| row.get::<_, String>(0))?;
    let mut ids = Vec::new();
    for row in rows {
        ids.push(row?);
    }
    Ok(ids)
}

// ---------------------------------------------------------------------------
// Idempotency tombstones
// ---------------------------------------------------------------------------

pub fn find_dedup(
    db: &Database,
    principal: &Principal,
    registration_id: &str,
    idempotency_key: &str,
) -> Result<Option<DedupRecord>, DbError> {
    let rows = db.read_json(
        "SELECT id, principal_type, principal_id, registration_id, idempotency_key,
                input_hmac, receipt_json, request_id, created_at, expires_at
         FROM request_dedup
         WHERE principal_type = ?1 AND principal_id = ?2
           AND registration_id = ?3 AND idempotency_key = ?4
         LIMIT 1",
        &[
            &principal.principal_type.as_str(),
            &principal.principal_id,
            &registration_id,
            &idempotency_key,
        ],
    )?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let text = |key: &str| -> Result<String, DbError> {
        row.get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| DbError::Msg(format!("request_dedup.{key} missing")))
    };
    let principal_raw = text("principal_type")?;
    Ok(Some(DedupRecord {
        id: text("id")?,
        principal_type: PrincipalType::parse(&principal_raw)
            .ok_or_else(|| DbError::Msg("bad dedup principal_type".into()))?,
        principal_id: text("principal_id")?,
        registration_id: text("registration_id")?,
        idempotency_key: text("idempotency_key")?,
        input_hmac: text("input_hmac")?,
        receipt_json: text("receipt_json")?,
        request_id: row
            .get("request_id")
            .and_then(Value::as_str)
            .map(str::to_owned),
        created_at: text("created_at")?,
        expires_at: text("expires_at")?,
    }))
}

pub fn find_dedup_tx(
    conn: &Connection,
    principal: &Principal,
    registration_id: &str,
    idempotency_key: &str,
) -> Result<Option<DedupRecord>, DbError> {
    let principal_raw = principal.principal_type.as_str();
    conn.query_row(
        "SELECT id, principal_type, principal_id, registration_id, idempotency_key,
                input_hmac, receipt_json, request_id, created_at, expires_at
         FROM request_dedup
         WHERE principal_type = ?1 AND principal_id = ?2
           AND registration_id = ?3 AND idempotency_key = ?4
         LIMIT 1",
        params![
            principal_raw,
            principal.principal_id,
            registration_id,
            idempotency_key
        ],
        |row| {
            let ptype_raw: String = row.get(1)?;
            Ok((
                row.get::<_, String>(0)?,
                ptype_raw,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, String>(8)?,
                row.get::<_, String>(9)?,
            ))
        },
    )
    .optional()?
    .map(|raw| {
        let principal_type = PrincipalType::parse(&raw.1)
            .ok_or_else(|| DbError::Msg("bad dedup principal_type".into()))?;
        Ok(DedupRecord {
            id: raw.0,
            principal_type,
            principal_id: raw.2,
            registration_id: raw.3,
            idempotency_key: raw.4,
            input_hmac: raw.5,
            receipt_json: raw.6,
            request_id: raw.7,
            created_at: raw.8,
            expires_at: raw.9,
        })
    })
    .transpose()
}

#[allow(clippy::too_many_arguments)]
pub fn insert_dedup_tx(
    conn: &Connection,
    principal: &Principal,
    registration_id: &str,
    idempotency_key: &str,
    input_hmac: &str,
    receipt_json: &str,
    request_id: &str,
    created_at: &str,
    expires_at: &str,
) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO request_dedup
             (id, principal_type, principal_id, registration_id, idempotency_key,
              input_hmac, receipt_json, request_id, created_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            uuid::Uuid::new_v4().to_string(),
            principal.principal_type.as_str(),
            principal.principal_id,
            registration_id,
            idempotency_key,
            input_hmac,
            receipt_json,
            request_id,
            created_at,
            expires_at
        ],
    )?;
    Ok(())
}

pub fn delete_dedup_tx(conn: &Connection, id: &str) -> Result<(), DbError> {
    conn.execute("DELETE FROM request_dedup WHERE id = ?1", params![id])?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Writes: requests, executions, attempts, activities
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub fn insert_request_tx(
    conn: &Connection,
    id: &str,
    registration_id: &str,
    trigger_type: TriggerType,
    principal: &Principal,
    package_generation: i64,
    scheduled_at: Option<&str>,
    inputs_digest: Option<&str>,
    outcome: RequestOutcome,
    status: RequestStatus,
    reason: Option<RequestReason>,
    created_at: &str,
    updated_at: &str,
) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO task_requests
             (id, registration_id, trigger_type, principal_type, principal_id,
              package_generation, scheduled_at, inputs_digest, outcome, status, reason,
              execution_id, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, NULL, ?12, ?13)",
        params![
            id,
            registration_id,
            trigger_type.as_str(),
            principal.principal_type.as_str(),
            principal.principal_id,
            package_generation,
            scheduled_at,
            inputs_digest,
            request_outcome_str(outcome),
            request_status_str(status),
            reason.map(RequestReason::as_str),
            created_at,
            updated_at
        ],
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn insert_execution_tx(
    conn: &Connection,
    id: &str,
    task_id: &str,
    request_id: &str,
    state: ExecutionState,
    attempt_count: u32,
    started_at: Option<&str>,
    created_at: &str,
    updated_at: &str,
) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO executions
             (id, task_id, request_id, state, attempt_count, started_at, finished_at,
              next_retry_at, exit_code, failure_reason, summary, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, NULL, NULL, NULL, NULL, ?7, ?8)",
        params![
            id,
            task_id,
            request_id,
            execution_state_str(state),
            attempt_count as i64,
            started_at,
            created_at,
            updated_at
        ],
    )?;
    Ok(())
}

/// Link a started request to the Execution created for it in the same
/// transaction. For admission-time starts the request row already has status
/// `started`; for dequeues the status moves `queued -> started` first.
pub fn link_execution_to_request_tx(
    conn: &Connection,
    request_id: &str,
    execution_id: &str,
    updated_at: &str,
) -> Result<(), DbError> {
    let changed = conn.execute(
        "UPDATE task_requests
         SET execution_id = ?2, updated_at = ?3
         WHERE id = ?1 AND status = 'started' AND execution_id IS NULL",
        params![request_id, execution_id, updated_at],
    )?;
    if changed != 1 {
        return Err(DbError::Msg(format!(
            "request `{request_id}` cannot link execution `{execution_id}`"
        )));
    }
    Ok(())
}

pub fn transition_request_status_tx(
    conn: &Connection,
    request_id: &str,
    from: RequestStatus,
    to: RequestStatus,
    reason: Option<RequestReason>,
    updated_at: &str,
) -> Result<bool, DbError> {
    let changed = conn.execute(
        "UPDATE task_requests
         SET status = ?3, reason = ?4, updated_at = ?5
         WHERE id = ?1 AND status = ?2",
        params![
            request_id,
            request_status_str(from),
            request_status_str(to),
            reason.map(RequestReason::as_str),
            updated_at
        ],
    )?;
    Ok(changed == 1)
}

pub fn update_execution_tx(
    conn: &Connection,
    execution_id: &str,
    execution: &ExecutionRecord,
) -> Result<(), DbError> {
    let changed = conn.execute(
        "UPDATE executions
         SET state = ?2, attempt_count = ?3, started_at = ?4, finished_at = ?5,
             next_retry_at = ?6, exit_code = ?7, failure_reason = ?8, summary = ?9,
             updated_at = ?10
         WHERE id = ?1",
        params![
            execution_id,
            execution_state_str(execution.state),
            execution.attempt_count as i64,
            execution.started_at,
            execution.finished_at,
            execution.next_retry_at,
            execution.exit_code,
            execution.failure_reason.map(failure_reason_str),
            execution.summary,
            execution.updated_at
        ],
    )?;
    if changed != 1 {
        return Err(DbError::Msg(format!(
            "execution `{execution_id}` does not exist"
        )));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn insert_attempt_tx(
    conn: &Connection,
    id: &str,
    execution_id: &str,
    attempt_no: u32,
    state: AttemptState,
    started_at: Option<&str>,
    log_path: Option<&str>,
    created_at: &str,
    updated_at: &str,
) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO attempts
             (id, execution_id, attempt_no, state, exit_code, failure_reason, started_at,
              finished_at, log_path, summary, results_truncated, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, NULL, NULL, ?5, NULL, ?6, NULL, 0, ?7, ?8)",
        params![
            id,
            execution_id,
            attempt_no as i64,
            attempt_state_str(state),
            started_at,
            log_path,
            created_at,
            updated_at
        ],
    )?;
    Ok(())
}

pub fn update_attempt_state_tx(
    conn: &Connection,
    attempt_id: &str,
    state: AttemptState,
    updated_at: &str,
) -> Result<bool, DbError> {
    let changed = conn.execute(
        "UPDATE attempts SET state = ?2, updated_at = ?3 WHERE id = ?1",
        params![attempt_id, attempt_state_str(state), updated_at],
    )?;
    Ok(changed == 1)
}

/// Terminal update payload for [`finish_attempt_tx`].
pub struct AttemptFinish<'a> {
    pub state: AttemptState,
    pub exit_code: Option<i64>,
    pub failure_reason: Option<FailureReason>,
    pub summary: Option<&'a str>,
    pub finished_at: &'a str,
    pub updated_at: &'a str,
}

pub fn finish_attempt_tx(
    conn: &Connection,
    attempt_id: &str,
    finish: &AttemptFinish<'_>,
) -> Result<bool, DbError> {
    let changed = conn.execute(
        "UPDATE attempts
         SET state = ?2, exit_code = ?3, failure_reason = ?4, summary = ?5,
             finished_at = ?6, updated_at = ?7
         WHERE id = ?1",
        params![
            attempt_id,
            attempt_state_str(finish.state),
            finish.exit_code,
            finish.failure_reason.map(failure_reason_str),
            finish.summary,
            finish.finished_at,
            finish.updated_at
        ],
    )?;
    Ok(changed == 1)
}

pub fn insert_activity_tx(
    conn: &Connection,
    entity_type: &str,
    entity_id: &str,
    kind: &str,
    message: &str,
    payload: Option<&Value>,
    created_at: &str,
) -> Result<(), DbError> {
    let payload_json = payload.map(Value::to_string);
    conn.execute(
        "INSERT INTO activities
             (entity_type, entity_id, kind, message, payload_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![entity_type, entity_id, kind, message, payload_json, created_at],
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Schedules (doc/01 §6.2.1, doc/02 §10.2/§13.1, doc/03 §28)
// ---------------------------------------------------------------------------

fn parse_schedule_timestamp(raw: &str) -> Result<DateTime<Utc>, DbError> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|error| DbError::Msg(format!("invalid schedule timestamp `{raw}`: {error}")))
}

/// Atomically accept one scheduled occurrence: verify the schedule is still
/// enabled with the expected spec and that its UTC high-water mark is
/// strictly before `scheduled_at`, then advance `last_scheduled_at`,
/// `last_occurrence_utc` and `next_occurrence_utc`. Returns `false` when the
/// occurrence was already handled/changed so the caller's transaction rolls
/// back without creating a duplicate request.
pub fn accept_schedule_occurrence_tx(
    conn: &Connection,
    schedule_id: &str,
    expected_spec_json: &str,
    scheduled_at: &str,
    next_occurrence_utc: &str,
    updated_at: &str,
) -> Result<bool, DbError> {
    let row: Option<(String, i64, Option<String>)> = conn
        .query_row(
            "SELECT spec_json, enabled, last_scheduled_at FROM schedules WHERE id = ?1",
            params![schedule_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((spec_json, enabled, last_scheduled_at)) = row else {
        return Ok(false);
    };
    if enabled == 0 || spec_json != expected_spec_json {
        return Ok(false);
    }
    let scheduled = parse_schedule_timestamp(scheduled_at)?;
    if let Some(previous) = last_scheduled_at {
        if scheduled <= parse_schedule_timestamp(&previous)? {
            return Ok(false);
        }
    }
    let changed = conn.execute(
        "UPDATE schedules
         SET last_scheduled_at = ?2, last_occurrence_utc = ?2,
             next_occurrence_utc = ?3, updated_at = ?4
         WHERE id = ?1",
        params![schedule_id, scheduled_at, next_occurrence_utc, updated_at],
    )?;
    Ok(changed == 1)
}

/// Persist the recomputed next occurrence without touching the high-water
/// mark. The spec is re-checked so an edited plan cannot be overwritten by a
/// stale computation.
pub fn update_schedule_next_tx(
    conn: &Connection,
    schedule_id: &str,
    expected_spec_json: &str,
    next_occurrence_utc: Option<&str>,
    updated_at: &str,
) -> Result<bool, DbError> {
    let changed = conn.execute(
        "UPDATE schedules
         SET next_occurrence_utc = ?3, updated_at = ?4
         WHERE id = ?1 AND spec_json = ?2",
        params![schedule_id, expected_spec_json, next_occurrence_utc, updated_at],
    )?;
    Ok(changed == 1)
}
