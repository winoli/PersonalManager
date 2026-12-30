//! Request / execution / service-session history paging and managed log
//! tailing (doc/01 §6.7, doc/02 §8.3, §9.3, §13–14, doc/04 §4.3–4.4, §6.1).
//!
//! History queries reuse the read-only `Database::read_json` path and the
//! v1.3 request/execution/attempt/session tables. Log reads are strictly
//! scoped by the stored run identity: the caller selects only a `runId`
//! (attempt id) or `sessionId`, the database binds it to its execution /
//! session, and the file is derived from the managed layout under
//! `<dataDir>/logs`. Arbitrary paths are never accepted: a stored `log_path`
//! that does not match the expected layout, a reparse point on any path
//! segment, or a non-regular terminal file is rejected as `Forbidden`.
//!
//! Reads are bounded: pages scan at most [`LOG_SCAN_BUDGET`] bytes through
//! fixed [`LOG_READ_CHUNK`] blocks, single displayed lines are capped at
//! [`MAX_LOG_LINE_BYTES`], and the file is never read into memory as a whole.

use crate::application::read_models::{ReadyLinkDto, StructuredEventDto};
use crate::application::request_repository::RequestReason;
use crate::domain::request_state::{RequestOutcome, RequestStatus};
use crate::domain::service_state::ServiceState;
use crate::domain::types::{AttemptState, ExecutionState, FailureReason};
use crate::infrastructure::db::{Database, DbError, ReadRow};
use crate::runtime::log_writer::{RunLogScope, DEFAULT_RUN_LOG_MAX_BYTES, LOG_TRUNCATION_MARKER};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Limits
// ---------------------------------------------------------------------------

pub const DEFAULT_HISTORY_LIMIT: u32 = 50;
pub const MAX_HISTORY_LIMIT: u32 = 200;
pub const DEFAULT_LOG_LIMIT: u32 = 200;
pub const MAX_LOG_LIMIT: u32 = 500;
/// Fixed read block used when scanning log files.
pub const LOG_READ_CHUNK: u64 = 64 * 1024;
/// Maximum displayed text bytes per log line; longer lines are truncated.
pub const MAX_LOG_LINE_BYTES: usize = 64 * 1024;
/// Maximum bytes one page may scan before returning a resumable cursor.
pub const LOG_SCAN_BUDGET: u64 = 4 * 1024 * 1024;

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryErrorCode {
    Validation,
    NotFound,
    Forbidden,
    Storage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryError {
    pub code: HistoryErrorCode,
    pub message: String,
    pub detail: Option<String>,
}

impl HistoryError {
    pub fn validation(message: impl Into<String>) -> Self {
        Self {
            code: HistoryErrorCode::Validation,
            message: message.into(),
            detail: None,
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self {
            code: HistoryErrorCode::NotFound,
            message: message.into(),
            detail: None,
        }
    }

    pub fn forbidden(message: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            code: HistoryErrorCode::Forbidden,
            message: message.into(),
            detail: Some(detail.into()),
        }
    }

    pub fn storage(message: impl Into<String>) -> Self {
        Self {
            code: HistoryErrorCode::Storage,
            message: message.into(),
            detail: None,
        }
    }
}

impl fmt::Display for HistoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for HistoryError {}

impl From<DbError> for HistoryError {
    fn from(error: DbError) -> Self {
        Self::storage(error.to_string())
    }
}

fn io_storage(error: std::io::Error) -> HistoryError {
    HistoryError::storage(format!("managed log I/O failed: {error}"))
}

// ---------------------------------------------------------------------------
// History queries / DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, specta::Type)]
#[serde(rename_all = "camelCase", default)]
pub struct RequestHistoryQuery {
    pub status: Option<RequestStatus>,
    pub before_id: Option<i64>,
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RequestHistoryAttempt {
    pub run_id: String,
    pub attempt_no: u32,
    pub state: AttemptState,
    pub exit_code: Option<i64>,
    pub failure_reason: Option<FailureReason>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub duration_ms: Option<i64>,
    pub summary: Option<String>,
    pub results_truncated: bool,
    pub log_available: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RequestHistoryExecution {
    pub execution_id: String,
    pub state: ExecutionState,
    pub attempt_count: u32,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub next_retry_at: Option<String>,
    pub exit_code: Option<i64>,
    pub failure_reason: Option<FailureReason>,
    pub summary: Option<String>,
    pub duration_ms: Option<i64>,
    pub attempts: Vec<RequestHistoryAttempt>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RequestHistoryItem {
    pub request_id: String,
    pub registration_id: String,
    pub trigger_type: String,
    pub principal_type: String,
    pub principal_id: String,
    pub scheduled_at: Option<String>,
    pub inputs_summary: Option<String>,
    pub outcome: RequestOutcome,
    pub status: RequestStatus,
    pub reason: Option<RequestReason>,
    pub created_at: String,
    pub updated_at: String,
    pub execution: Option<RequestHistoryExecution>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RequestHistoryPage {
    pub revision: i64,
    pub items: Vec<RequestHistoryItem>,
    pub next_cursor: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, specta::Type)]
#[serde(rename_all = "camelCase", default)]
pub struct ExecutionHistoryQuery {
    pub state: Option<ExecutionState>,
    pub before_id: Option<i64>,
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionHistoryItem {
    pub execution_id: String,
    pub request_id: String,
    pub registration_id: String,
    pub task_name: String,
    pub state: ExecutionState,
    pub attempt_count: u32,
    pub run_id: Option<String>,
    pub trigger_type: String,
    pub principal_type: String,
    pub principal_id: String,
    pub inputs_summary: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub next_retry_at: Option<String>,
    pub exit_code: Option<i64>,
    pub failure_reason: Option<FailureReason>,
    pub summary: Option<String>,
    pub duration_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionHistoryPage {
    pub revision: i64,
    pub items: Vec<ExecutionHistoryItem>,
    pub next_cursor: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, specta::Type)]
#[serde(rename_all = "camelCase", default)]
pub struct ServiceSessionHistoryQuery {
    pub state: Option<ServiceState>,
    pub before_id: Option<i64>,
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ServiceSessionHistoryItem {
    pub session_id: String,
    pub service_definition_id: String,
    pub registration_id: String,
    pub state: ServiceState,
    pub trigger_type: String,
    pub caller_id: Option<String>,
    pub pid: Option<i64>,
    pub started_at: Option<String>,
    pub ready_at: Option<String>,
    pub finished_at: Option<String>,
    pub duration_ms: Option<i64>,
    pub exit_code: Option<i64>,
    pub summary: Option<String>,
    pub recovery_chain_id: Option<String>,
    pub restart_attempt: u32,
    pub ready_url: Option<String>,
    pub ready_message: Option<String>,
    pub ready_links: Vec<ReadyLinkDto>,
    pub log_available: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ServiceSessionHistoryPage {
    pub revision: i64,
    pub items: Vec<ServiceSessionHistoryItem>,
    pub next_cursor: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ServiceSessionDetail {
    pub revision: i64,
    pub session: ServiceSessionHistoryItem,
    pub structured_events: Vec<StructuredEventDto>,
}

// ---------------------------------------------------------------------------
// Log queries / DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum LogPageDirection {
    Backward,
    Forward,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum LogStream {
    Stdout,
    Stderr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum LoggingState {
    Ok,
    Degraded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, specta::Type)]
#[serde(rename_all = "camelCase", default)]
pub struct LogPageQuery {
    pub stream: Option<LogStream>,
    pub before_offset: Option<u64>,
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, specta::Type)]
#[serde(rename_all = "camelCase", default)]
pub struct LogTailQuery {
    pub stream: Option<LogStream>,
    pub after_offset: Option<u64>,
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LogEntryDto {
    /// Stable line identity: the line's starting byte offset.
    pub seq: u64,
    /// The line's starting byte offset in the log file.
    pub offset: u64,
    pub stream: LogStream,
    pub text: String,
    pub timestamp: Option<String>,
    pub line_truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LogPage {
    pub direction: LogPageDirection,
    pub entries: Vec<LogEntryDto>,
    pub byte_cursor: u64,
    pub next_cursor: Option<u64>,
    pub eof: bool,
    pub log_available: bool,
    pub logging_state: LoggingState,
    pub degraded_reason: Option<String>,
    pub truncated: bool,
    pub truncated_at: Option<String>,
    pub total_bytes: u64,
    pub byte_limit: u64,
    pub summary: Option<String>,
}

// ---------------------------------------------------------------------------
// Service
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct HistoryService {
    db: Arc<Database>,
    data_dir: PathBuf,
}

const REQUEST_HISTORY_SELECT: &str = "SELECT rowid AS cursor_id, id AS request_id, registration_id,
        trigger_type, principal_type, principal_id, scheduled_at, inputs_digest,
        outcome, status, reason, execution_id, created_at, updated_at
 FROM task_requests";

const EXECUTION_HISTORY_SELECT: &str = "SELECT e.rowid AS cursor_id, e.id AS execution_id,
        e.request_id AS request_id, t.registration_id AS registration_id,
        t.display_name AS task_name, e.state AS state, e.attempt_count AS attempt_count,
        e.started_at AS started_at, e.finished_at AS finished_at,
        e.next_retry_at AS next_retry_at, e.exit_code AS exit_code,
        e.failure_reason AS failure_reason, e.summary AS summary,
        r.trigger_type AS trigger_type, r.principal_type AS principal_type,
        r.principal_id AS principal_id, r.inputs_digest AS inputs_summary,
        (SELECT a.id FROM attempts a WHERE a.execution_id = e.id
         ORDER BY a.attempt_no DESC, a.id DESC LIMIT 1) AS run_id
 FROM executions e
 JOIN task_definitions t ON t.id = e.task_id
 JOIN task_requests r ON r.id = e.request_id";

const SESSION_HISTORY_SELECT: &str = "SELECT s.rowid AS cursor_id, s.id AS session_id,
        s.service_id AS service_definition_id, d.registration_id AS registration_id,
        s.state AS state, s.trigger_type AS trigger_type, s.caller_id AS caller_id,
        s.pid AS pid, s.started_at AS started_at, s.ready_at AS ready_at,
        s.finished_at AS finished_at, s.exit_code AS exit_code, s.summary AS summary,
        s.recovery_chain_id AS recovery_chain_id,
        COALESCE(c.restart_attempt, 0) AS restart_attempt,
        s.ready_addresses_json AS ready_addresses_json, s.log_path AS log_path
 FROM service_sessions s
 JOIN service_definitions d ON d.id = s.service_id
 LEFT JOIN recovery_chains c ON c.id = s.recovery_chain_id";

#[derive(Debug, Clone)]
enum ManagedLogKind {
    Run {
        execution_id: String,
        run_id: String,
    },
    Service {
        session_id: String,
    },
}

impl ManagedLogKind {
    fn expected_path(&self, logs_root: &Path) -> Option<PathBuf> {
        match self {
            ManagedLogKind::Run {
                execution_id,
                run_id,
            } => {
                let execution_id = Uuid::parse_str(execution_id).ok()?;
                let run_id = Uuid::parse_str(run_id).ok()?;
                Some(
                    RunLogScope::Task {
                        execution_id,
                        run_id,
                    }
                    .log_file(logs_root),
                )
            }
            ManagedLogKind::Service { session_id } => {
                let session_id = Uuid::parse_str(session_id).ok()?;
                Some(RunLogScope::Service { session_id }.log_file(logs_root))
            }
        }
    }
}

enum LogResolution {
    Available(PathBuf),
    Missing,
}

struct LogSubject {
    kind: ManagedLogKind,
    stored_path: Option<String>,
    summary: Option<String>,
}

struct ScanOutcome {
    entries: Vec<LogEntryDto>,
    byte_cursor: u64,
    eof: bool,
}

impl HistoryService {
    pub fn new(db: Arc<Database>, data_dir: PathBuf) -> Self {
        Self { db, data_dir }
    }

    fn logs_root(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    // -- Task request history ----------------------------------------------

    pub fn request_history(
        &self,
        registration_id: &str,
        query: &RequestHistoryQuery,
    ) -> Result<RequestHistoryPage, HistoryError> {
        self.ensure_registration_kind(registration_id, "task")?;
        let limit = history_limit(query.limit);
        let status = match query.status {
            Some(status) => Some(stored_enum_str(&status)?),
            None => None,
        };
        let status_ref = status.as_deref();
        let before = query.before_id;
        let fetch = (limit + 1) as i64;
        let sql = format!(
            "{REQUEST_HISTORY_SELECT}
             WHERE registration_id = ?1
               AND (?2 IS NULL OR status = ?2)
               AND (?3 IS NULL OR rowid < ?3)
             ORDER BY rowid DESC
             LIMIT ?4"
        );
        let rows = self
            .db
            .read_json(&sql, &[&registration_id, &status_ref, &before, &fetch])?;
        let has_more = rows.len() > limit;
        let mut items = Vec::with_capacity(rows.len().min(limit));
        for row in rows.iter().take(limit) {
            items.push(self.request_item_from_row(row)?);
        }
        Ok(RequestHistoryPage {
            revision: self.db.current_revision()?,
            items,
            next_cursor: next_rowid_cursor(&rows, limit, has_more),
        })
    }

    pub fn request_detail(&self, request_id: &str) -> Result<RequestHistoryItem, HistoryError> {
        let sql = format!("{REQUEST_HISTORY_SELECT} WHERE id = ?1");
        let rows = self.db.read_json(&sql, &[&request_id])?;
        let Some(row) = rows.first() else {
            return Err(HistoryError::not_found(format!(
                "request `{request_id}` was not found"
            )));
        };
        self.request_item_from_row(row)
    }

    fn request_item_from_row(&self, row: &ReadRow) -> Result<RequestHistoryItem, HistoryError> {
        let execution = match opt_text(row, "execution_id").filter(|id| !id.is_empty()) {
            Some(execution_id) => self.request_execution(&execution_id)?,
            None => None,
        };
        let reason = match opt_text(row, "reason") {
            Some(raw) => Some(parse_stored(&raw)?),
            None => None,
        };
        Ok(RequestHistoryItem {
            request_id: text_or(row, "request_id"),
            registration_id: text_or(row, "registration_id"),
            trigger_type: text_or(row, "trigger_type"),
            principal_type: text_or(row, "principal_type"),
            principal_id: text_or(row, "principal_id"),
            scheduled_at: opt_text(row, "scheduled_at"),
            inputs_summary: opt_text(row, "inputs_digest"),
            outcome: parse_stored(&text_or(row, "outcome"))?,
            status: parse_stored(&text_or(row, "status"))?,
            reason,
            created_at: text_or(row, "created_at"),
            updated_at: text_or(row, "updated_at"),
            execution,
        })
    }

    fn request_execution(
        &self,
        execution_id: &str,
    ) -> Result<Option<RequestHistoryExecution>, HistoryError> {
        let rows = self.db.read_json(
            "SELECT id, state, attempt_count, started_at, finished_at, next_retry_at,
                    exit_code, failure_reason, summary
             FROM executions WHERE id = ?1",
            &[&execution_id],
        )?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        let attempt_rows = self.db.read_json(
            "SELECT id, attempt_no, state, exit_code, failure_reason, started_at,
                    finished_at, log_path, summary, results_truncated
             FROM attempts WHERE execution_id = ?1
             ORDER BY attempt_no ASC, id ASC",
            &[&execution_id],
        )?;
        let mut attempts = Vec::with_capacity(attempt_rows.len());
        for attempt in &attempt_rows {
            let run_id = text_or(attempt, "id");
            let log_path = opt_text(attempt, "log_path");
            let started_at = opt_text(attempt, "started_at");
            let finished_at = opt_text(attempt, "finished_at");
            let kind = ManagedLogKind::Run {
                execution_id: execution_id.to_string(),
                run_id: run_id.clone(),
            };
            let log_available = self.log_available_for(&kind, log_path.as_deref());
            attempts.push(RequestHistoryAttempt {
                run_id,
                attempt_no: u32_from(opt_int(attempt, "attempt_no").unwrap_or(0)),
                state: parse_stored(&text_or(attempt, "state"))?,
                exit_code: opt_int(attempt, "exit_code"),
                failure_reason: parse_opt_failure(opt_text(attempt, "failure_reason"))?,
                duration_ms: duration_ms(started_at.as_deref(), finished_at.as_deref()),
                started_at,
                finished_at,
                summary: opt_text(attempt, "summary"),
                results_truncated: flag(attempt, "results_truncated"),
                log_available,
            });
        }
        let started_at = opt_text(row, "started_at");
        let finished_at = opt_text(row, "finished_at");
        Ok(Some(RequestHistoryExecution {
            execution_id: text_or(row, "id"),
            state: parse_stored(&text_or(row, "state"))?,
            attempt_count: u32_from(opt_int(row, "attempt_count").unwrap_or(0)),
            duration_ms: duration_ms(started_at.as_deref(), finished_at.as_deref()),
            started_at,
            finished_at,
            next_retry_at: opt_text(row, "next_retry_at"),
            exit_code: opt_int(row, "exit_code"),
            failure_reason: parse_opt_failure(opt_text(row, "failure_reason"))?,
            summary: opt_text(row, "summary"),
            attempts,
        }))
    }

    // -- Execution history --------------------------------------------------

    pub fn execution_history(
        &self,
        registration_id: &str,
        query: &ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage, HistoryError> {
        self.ensure_registration_kind(registration_id, "task")?;
        let limit = history_limit(query.limit);
        let state = match query.state {
            Some(state) => Some(stored_enum_str(&state)?),
            None => None,
        };
        let state_ref = state.as_deref();
        let before = query.before_id;
        let fetch = (limit + 1) as i64;
        let sql = format!(
            "{EXECUTION_HISTORY_SELECT}
             WHERE t.registration_id = ?1
               AND (?2 IS NULL OR e.state = ?2)
               AND (?3 IS NULL OR e.rowid < ?3)
             ORDER BY e.rowid DESC
             LIMIT ?4"
        );
        let rows = self
            .db
            .read_json(&sql, &[&registration_id, &state_ref, &before, &fetch])?;
        let has_more = rows.len() > limit;
        let mut items = Vec::with_capacity(rows.len().min(limit));
        for row in rows.iter().take(limit) {
            let started_at = opt_text(row, "started_at");
            let finished_at = opt_text(row, "finished_at");
            items.push(ExecutionHistoryItem {
                execution_id: text_or(row, "execution_id"),
                request_id: text_or(row, "request_id"),
                registration_id: text_or(row, "registration_id"),
                task_name: text_or(row, "task_name"),
                state: parse_stored(&text_or(row, "state"))?,
                attempt_count: u32_from(opt_int(row, "attempt_count").unwrap_or(0)),
                run_id: opt_text(row, "run_id"),
                trigger_type: text_or(row, "trigger_type"),
                principal_type: text_or(row, "principal_type"),
                principal_id: text_or(row, "principal_id"),
                inputs_summary: opt_text(row, "inputs_summary"),
                duration_ms: duration_ms(started_at.as_deref(), finished_at.as_deref()),
                started_at,
                finished_at,
                next_retry_at: opt_text(row, "next_retry_at"),
                exit_code: opt_int(row, "exit_code"),
                failure_reason: parse_opt_failure(opt_text(row, "failure_reason"))?,
                summary: opt_text(row, "summary"),
            });
        }
        Ok(ExecutionHistoryPage {
            revision: self.db.current_revision()?,
            items,
            next_cursor: next_rowid_cursor(&rows, limit, has_more),
        })
    }

    // -- Service session history -------------------------------------------

    pub fn service_session_history(
        &self,
        registration_id: &str,
        query: &ServiceSessionHistoryQuery,
    ) -> Result<ServiceSessionHistoryPage, HistoryError> {
        self.ensure_registration_kind(registration_id, "service")?;
        let limit = history_limit(query.limit);
        let state = match query.state {
            Some(state) => Some(stored_enum_str(&state)?),
            None => None,
        };
        let state_ref = state.as_deref();
        let before = query.before_id;
        let fetch = (limit + 1) as i64;
        let sql = format!(
            "{SESSION_HISTORY_SELECT}
             WHERE d.registration_id = ?1
               AND (?2 IS NULL OR s.state = ?2)
               AND (?3 IS NULL OR s.rowid < ?3)
             ORDER BY s.rowid DESC
             LIMIT ?4"
        );
        let rows = self
            .db
            .read_json(&sql, &[&registration_id, &state_ref, &before, &fetch])?;
        let has_more = rows.len() > limit;
        let mut items = Vec::with_capacity(rows.len().min(limit));
        for row in rows.iter().take(limit) {
            items.push(self.service_session_item_from_row(row)?);
        }
        Ok(ServiceSessionHistoryPage {
            revision: self.db.current_revision()?,
            items,
            next_cursor: next_rowid_cursor(&rows, limit, has_more),
        })
    }

    pub fn service_session_detail(
        &self,
        session_id: &str,
    ) -> Result<ServiceSessionDetail, HistoryError> {
        let sql = format!("{SESSION_HISTORY_SELECT} WHERE s.id = ?1");
        let rows = self.db.read_json(&sql, &[&session_id])?;
        let Some(row) = rows.first() else {
            return Err(HistoryError::not_found(format!(
                "service session `{session_id}` was not found"
            )));
        };
        let session = self.service_session_item_from_row(row)?;
        let event_rows = self.db.read_json(
            "SELECT id, seq, event_type, payload_json, created_at
             FROM structured_events WHERE session_id = ?1
             ORDER BY seq ASC, id ASC",
            &[&session_id],
        )?;
        let mut structured_events = Vec::with_capacity(event_rows.len());
        for event in &event_rows {
            let payload = opt_text(event, "payload_json")
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .unwrap_or(Value::Null);
            structured_events.push(StructuredEventDto {
                id: opt_int(event, "id").unwrap_or(0),
                seq: opt_int(event, "seq").unwrap_or(0),
                event_type: text_or(event, "event_type"),
                payload,
                created_at: text_or(event, "created_at"),
            });
        }
        Ok(ServiceSessionDetail {
            revision: self.db.current_revision()?,
            session,
            structured_events,
        })
    }

    fn service_session_item_from_row(
        &self,
        row: &ReadRow,
    ) -> Result<ServiceSessionHistoryItem, HistoryError> {
        let session_id = text_or(row, "session_id");
        let started_at = opt_text(row, "started_at");
        let finished_at = opt_text(row, "finished_at");
        let (ready_url, ready_message, ready_links) =
            parse_ready(opt_text(row, "ready_addresses_json").as_deref())
                .unwrap_or((None, None, Vec::new()));
        let log_path = opt_text(row, "log_path");
        let kind = ManagedLogKind::Service {
            session_id: session_id.clone(),
        };
        let log_available = self.log_available_for(&kind, log_path.as_deref());
        Ok(ServiceSessionHistoryItem {
            session_id,
            service_definition_id: text_or(row, "service_definition_id"),
            registration_id: text_or(row, "registration_id"),
            state: parse_stored(&text_or(row, "state"))?,
            trigger_type: text_or(row, "trigger_type"),
            caller_id: opt_text(row, "caller_id"),
            pid: opt_int(row, "pid"),
            duration_ms: duration_ms(started_at.as_deref(), finished_at.as_deref()),
            started_at,
            ready_at: opt_text(row, "ready_at"),
            finished_at,
            exit_code: opt_int(row, "exit_code"),
            summary: opt_text(row, "summary"),
            recovery_chain_id: opt_text(row, "recovery_chain_id"),
            restart_attempt: u32_from(opt_int(row, "restart_attempt").unwrap_or(0)),
            ready_url,
            ready_message,
            ready_links,
            log_available,
        })
    }

    // -- Managed logs -------------------------------------------------------

    pub fn run_log_page(
        &self,
        run_id: &str,
        query: &LogPageQuery,
    ) -> Result<LogPage, HistoryError> {
        let subject = self.run_log_subject(run_id)?;
        self.read_managed_page(
            subject,
            LogPageDirection::Backward,
            query.stream,
            query.before_offset,
            query.limit,
        )
    }

    pub fn tail_run_log(
        &self,
        run_id: &str,
        query: &LogTailQuery,
    ) -> Result<LogPage, HistoryError> {
        let subject = self.run_log_subject(run_id)?;
        self.read_managed_page(
            subject,
            LogPageDirection::Forward,
            query.stream,
            query.after_offset,
            query.limit,
        )
    }

    pub fn service_log_page(
        &self,
        session_id: &str,
        query: &LogPageQuery,
    ) -> Result<LogPage, HistoryError> {
        let subject = self.service_log_subject(session_id)?;
        self.read_managed_page(
            subject,
            LogPageDirection::Backward,
            query.stream,
            query.before_offset,
            query.limit,
        )
    }

    pub fn tail_service_log(
        &self,
        session_id: &str,
        query: &LogTailQuery,
    ) -> Result<LogPage, HistoryError> {
        let subject = self.service_log_subject(session_id)?;
        self.read_managed_page(
            subject,
            LogPageDirection::Forward,
            query.stream,
            query.after_offset,
            query.limit,
        )
    }

    fn run_log_subject(&self, run_id: &str) -> Result<LogSubject, HistoryError> {
        let rows = self.db.read_json(
            "SELECT execution_id, log_path, summary FROM attempts WHERE id = ?1",
            &[&run_id],
        )?;
        let Some(row) = rows.first() else {
            return Err(HistoryError::not_found(format!(
                "run `{run_id}` was not found"
            )));
        };
        Ok(LogSubject {
            kind: ManagedLogKind::Run {
                execution_id: text_or(row, "execution_id"),
                run_id: run_id.to_string(),
            },
            stored_path: opt_text(row, "log_path"),
            summary: opt_text(row, "summary"),
        })
    }

    fn service_log_subject(&self, session_id: &str) -> Result<LogSubject, HistoryError> {
        let rows = self.db.read_json(
            "SELECT log_path, summary FROM service_sessions WHERE id = ?1",
            &[&session_id],
        )?;
        let Some(row) = rows.first() else {
            return Err(HistoryError::not_found(format!(
                "service session `{session_id}` was not found"
            )));
        };
        Ok(LogSubject {
            kind: ManagedLogKind::Service {
                session_id: session_id.to_string(),
            },
            stored_path: opt_text(row, "log_path"),
            summary: opt_text(row, "summary"),
        })
    }

    fn read_managed_page(
        &self,
        subject: LogSubject,
        direction: LogPageDirection,
        stream: Option<LogStream>,
        offset: Option<u64>,
        limit: Option<u32>,
    ) -> Result<LogPage, HistoryError> {
        let limit = log_limit(limit);
        let resolution = self.resolve_managed_log(&subject.kind, subject.stored_path.as_deref())?;
        let snapshot = match resolution {
            LogResolution::Missing => None,
            LogResolution::Available(path) => match open_log_snapshot(&path) {
                Ok(snapshot) => Some(snapshot),
                Err(OpenLogError::Missing) => None,
                Err(OpenLogError::Other(error)) => return Err(error),
            },
        };
        let Some(snapshot) = snapshot else {
            let requested = offset.unwrap_or(0);
            if requested > 0 {
                return Err(HistoryError::validation(format!(
                    "log cursor {requested} is beyond the log length 0"
                )));
            }
            let next_cursor = match direction {
                LogPageDirection::Backward => None,
                LogPageDirection::Forward => Some(0),
            };
            return Ok(LogPage {
                direction,
                entries: Vec::new(),
                byte_cursor: 0,
                next_cursor,
                eof: true,
                log_available: false,
                logging_state: LoggingState::Ok,
                degraded_reason: None,
                truncated: false,
                truncated_at: None,
                total_bytes: 0,
                byte_limit: DEFAULT_RUN_LOG_MAX_BYTES,
                summary: subject.summary,
            });
        };
        let outcome = match direction {
            LogPageDirection::Backward => {
                let before = offset.unwrap_or(snapshot.total_bytes);
                if before > snapshot.total_bytes {
                    return Err(HistoryError::validation(format!(
                        "log cursor {before} is beyond the log length {}",
                        snapshot.total_bytes
                    )));
                }
                scan_backward(&snapshot, before, stream, limit)?
            }
            LogPageDirection::Forward => {
                let after = offset.unwrap_or(0);
                if after > snapshot.total_bytes {
                    return Err(HistoryError::validation(format!(
                        "log cursor {after} is beyond the log length {}",
                        snapshot.total_bytes
                    )));
                }
                scan_forward(&snapshot, after, stream, limit)?
            }
        };
        let next_cursor = match direction {
            LogPageDirection::Backward => (outcome.byte_cursor > 0).then_some(outcome.byte_cursor),
            LogPageDirection::Forward => Some(outcome.byte_cursor),
        };
        Ok(LogPage {
            direction,
            entries: outcome.entries,
            byte_cursor: outcome.byte_cursor,
            next_cursor,
            eof: outcome.eof,
            log_available: true,
            logging_state: LoggingState::Ok,
            degraded_reason: None,
            truncated: snapshot.truncated,
            truncated_at: snapshot.truncated_at.clone(),
            total_bytes: snapshot.total_bytes,
            byte_limit: DEFAULT_RUN_LOG_MAX_BYTES,
            summary: subject.summary,
        })
    }

    fn ensure_registration_kind(
        &self,
        registration_id: &str,
        kind: &str,
    ) -> Result<(), HistoryError> {
        let rows = self.db.read_json(
            "SELECT kind FROM registered_scripts WHERE id = ?1",
            &[&registration_id],
        )?;
        let Some(row) = rows.first() else {
            return Err(HistoryError::not_found(format!(
                "registration `{registration_id}` was not found"
            )));
        };
        if text_or(row, "kind") != kind {
            return Err(HistoryError::not_found(format!(
                "registration `{registration_id}` is not a {kind} registration"
            )));
        }
        Ok(())
    }

    fn log_available_for(&self, kind: &ManagedLogKind, stored: Option<&str>) -> bool {
        matches!(
            self.resolve_managed_log(kind, stored),
            Ok(LogResolution::Available(_))
        )
    }

    fn resolve_managed_log(
        &self,
        kind: &ManagedLogKind,
        stored_log_path: Option<&str>,
    ) -> Result<LogResolution, HistoryError> {
        let Some(stored) = stored_log_path.filter(|path| !path.is_empty()) else {
            return Ok(LogResolution::Missing);
        };
        let logs_root = self.logs_root();
        let Some(expected) = kind.expected_path(&logs_root) else {
            return Ok(LogResolution::Missing);
        };
        if !paths_match(Path::new(stored), &expected) {
            return Err(HistoryError::forbidden(
                "managed log path does not match the recorded run",
                "log_path_mismatch",
            ));
        }
        match fs::symlink_metadata(&logs_root) {
            Ok(meta) => {
                if is_reparse_point(&meta) {
                    return Err(HistoryError::forbidden(
                        "managed log root is a reparse point",
                        "log_path_reparse",
                    ));
                }
                if !meta.is_dir() {
                    return Err(HistoryError::forbidden(
                        "managed log root is not a directory",
                        "log_path_not_directory",
                    ));
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(LogResolution::Missing),
            Err(error) => return Err(io_storage(error)),
        }
        let Ok(relative) = expected.strip_prefix(&logs_root) else {
            return Err(HistoryError::forbidden(
                "managed log path escapes the log root",
                "log_path_escape",
            ));
        };
        let segments: Vec<_> = relative.components().collect();
        let mut current = logs_root;
        for (index, component) in segments.iter().enumerate() {
            let Component::Normal(segment) = component else {
                return Err(HistoryError::forbidden(
                    "managed log path escapes the log root",
                    "log_path_escape",
                ));
            };
            current.push(segment);
            let is_last = index + 1 == segments.len();
            match fs::symlink_metadata(&current) {
                Ok(meta) => {
                    if is_reparse_point(&meta) {
                        return Err(HistoryError::forbidden(
                            "managed log path contains a reparse point",
                            "log_path_reparse",
                        ));
                    }
                    if is_last {
                        if !meta.is_file() {
                            return Err(HistoryError::forbidden(
                                "managed log path is not a regular file",
                                "log_path_not_file",
                            ));
                        }
                    } else if !meta.is_dir() {
                        return Err(HistoryError::forbidden(
                            "managed log directory is not a directory",
                            "log_path_not_directory",
                        ));
                    }
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    return Ok(LogResolution::Missing)
                }
                Err(error) => return Err(io_storage(error)),
            }
        }
        Ok(LogResolution::Available(current))
    }
}

fn next_rowid_cursor(rows: &[ReadRow], limit: usize, has_more: bool) -> Option<i64> {
    if !has_more {
        return None;
    }
    rows.get(limit - 1).and_then(|row| opt_int(row, "cursor_id"))
}

// ---------------------------------------------------------------------------
// Row helpers (shared with the read-model style)
// ---------------------------------------------------------------------------

fn opt_text(row: &ReadRow, key: &str) -> Option<String> {
    row.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn text_or(row: &ReadRow, key: &str) -> String {
    opt_text(row, key).unwrap_or_default()
}

fn opt_int(row: &ReadRow, key: &str) -> Option<i64> {
    row.get(key).and_then(Value::as_i64)
}

fn flag(row: &ReadRow, key: &str) -> bool {
    opt_int(row, key).unwrap_or(0) != 0
}

fn u32_from(value: i64) -> u32 {
    u32::try_from(value.max(0)).unwrap_or(u32::MAX)
}

fn parse_stored<T: serde::de::DeserializeOwned>(raw: &str) -> Result<T, HistoryError> {
    serde_json::from_value(Value::String(raw.to_string()))
        .map_err(|error| HistoryError::storage(format!("invalid stored enum value `{raw}`: {error}")))
}

fn parse_opt_failure(raw: Option<String>) -> Result<Option<FailureReason>, HistoryError> {
    match raw {
        Some(value) => Ok(Some(parse_stored(&value)?)),
        None => Ok(None),
    }
}

fn stored_enum_str<T: Serialize>(value: &T) -> Result<String, HistoryError> {
    match serde_json::to_value(value)
        .map_err(|error| HistoryError::storage(format!("failed to encode enum: {error}")))?
    {
        Value::String(text) => Ok(text),
        _ => Err(HistoryError::storage("enum did not encode to a string")),
    }
}

fn history_limit(limit: Option<u32>) -> usize {
    limit.unwrap_or(DEFAULT_HISTORY_LIMIT).clamp(1, MAX_HISTORY_LIMIT) as usize
}

fn log_limit(limit: Option<u32>) -> usize {
    limit.unwrap_or(DEFAULT_LOG_LIMIT).clamp(1, MAX_LOG_LIMIT) as usize
}

fn duration_ms(started_at: Option<&str>, finished_at: Option<&str>) -> Option<i64> {
    let start = DateTime::parse_from_rfc3339(started_at?).ok()?;
    let end = DateTime::parse_from_rfc3339(finished_at?).ok()?;
    let diff = end.signed_duration_since(start).num_milliseconds();
    (diff >= 0).then_some(diff)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, specta::Type)]
#[serde(rename_all = "camelCase", default)]
struct ReadyDetailsRaw {
    url: String,
    message: Option<String>,
    links: Vec<ReadyLinkDto>,
}

fn parse_ready(raw: Option<&str>) -> Option<(Option<String>, Option<String>, Vec<ReadyLinkDto>)> {
    let raw = raw?;
    let details: ReadyDetailsRaw = serde_json::from_str(raw).ok()?;
    let url = Some(details.url).filter(|url| !url.is_empty());
    if url.is_none() && details.links.is_empty() {
        return None;
    }
    Some((url, details.message, details.links))
}

// ---------------------------------------------------------------------------
// Managed log path helpers
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn is_reparse_point(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_meta: &fs::Metadata) -> bool {
    false
}

#[cfg(windows)]
fn paths_match(left: &Path, right: &Path) -> bool {
    fn normalize(path: &Path) -> String {
        let mut text = path.to_string_lossy().replace('/', "\\");
        if let Some(stripped) = text.strip_prefix("\\\\?\\") {
            text = stripped.to_string();
        }
        while text.len() > 3 && text.ends_with('\\') {
            text.pop();
        }
        text
    }
    normalize(left).eq_ignore_ascii_case(&normalize(right))
}

#[cfg(not(windows))]
fn paths_match(left: &Path, right: &Path) -> bool {
    left == right
}

// ---------------------------------------------------------------------------
// Managed log reading
// ---------------------------------------------------------------------------

struct LogSnapshot {
    file: File,
    total_bytes: u64,
    content_end: u64,
    truncated: bool,
    truncated_at: Option<String>,
}

enum OpenLogError {
    Missing,
    Other(HistoryError),
}

fn open_log_snapshot(path: &Path) -> Result<LogSnapshot, OpenLogError> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Err(OpenLogError::Missing),
        Err(error) => return Err(OpenLogError::Other(io_storage(error))),
    };
    let meta = file
        .metadata()
        .map_err(|error| OpenLogError::Other(io_storage(error)))?;
    if !meta.is_file() {
        return Err(OpenLogError::Other(HistoryError::forbidden(
            "managed log path is not a regular file",
            "log_path_not_file",
        )));
    }
    let total_bytes = meta.len();
    let marker = LOG_TRUNCATION_MARKER.as_bytes();
    let mut truncated = false;
    if total_bytes >= marker.len() as u64 {
        let mut tail = vec![0u8; marker.len()];
        read_exact_at(&file, total_bytes - marker.len() as u64, &mut tail)
            .map_err(|error| OpenLogError::Other(io_storage(error)))?;
        truncated = tail == marker;
    }
    let content_end = if truncated {
        total_bytes - marker.len() as u64
    } else {
        total_bytes
    };
    let truncated_at = if truncated {
        meta.modified().ok().map(|time| {
            let utc: DateTime<Utc> = time.into();
            utc.to_rfc3339_opts(SecondsFormat::Millis, true)
        })
    } else {
        None
    };
    Ok(LogSnapshot {
        file,
        total_bytes,
        content_end,
        truncated,
        truncated_at,
    })
}

fn read_exact_at(file: &File, offset: u64, buffer: &mut [u8]) -> std::io::Result<()> {
    let mut handle = file;
    handle.seek(SeekFrom::Start(offset))?;
    handle.read_exact(buffer)
}

fn read_range(file: &File, start: u64, end: u64) -> Result<Vec<u8>, HistoryError> {
    let length = end.saturating_sub(start);
    let length = usize::try_from(length)
        .map_err(|_| HistoryError::storage("log read window exceeds addressable memory"))?;
    let mut buffer = vec![0u8; length];
    let mut filled = 0usize;
    while filled < length {
        let take = (length - filled).min(LOG_READ_CHUNK as usize);
        read_exact_at(file, start + filled as u64, &mut buffer[filled..filled + take])
            .map_err(io_storage)?;
        filled += take;
    }
    Ok(buffer)
}

fn read_byte(file: &File, offset: u64) -> Result<u8, HistoryError> {
    let mut byte = [0u8; 1];
    read_exact_at(file, offset, &mut byte).map_err(io_storage)?;
    Ok(byte[0])
}

fn find_first_newline(file: &File, from: u64, end: u64) -> Result<Option<u64>, HistoryError> {
    if from >= end {
        return Ok(None);
    }
    let mut buffer = vec![0u8; LOG_READ_CHUNK as usize];
    let mut position = from;
    while position < end {
        let take = (end - position).min(LOG_READ_CHUNK) as usize;
        read_exact_at(file, position, &mut buffer[..take]).map_err(io_storage)?;
        if let Some(index) = buffer[..take].iter().position(|byte| *byte == b'\n') {
            return Ok(Some(position + index as u64));
        }
        position += take as u64;
    }
    Ok(None)
}

fn find_last_newline(file: &File, limit: u64) -> Result<Option<u64>, HistoryError> {
    if limit == 0 {
        return Ok(None);
    }
    let mut buffer = vec![0u8; LOG_READ_CHUNK as usize];
    let mut end = limit;
    while end > 0 {
        let start = end.saturating_sub(LOG_READ_CHUNK);
        let take = (end - start) as usize;
        read_exact_at(file, start, &mut buffer[..take]).map_err(io_storage)?;
        if let Some(index) = buffer[..take].iter().rposition(|byte| *byte == b'\n') {
            return Ok(Some(start + index as u64));
        }
        end = start;
    }
    Ok(None)
}

fn stream_selected(filter: Option<LogStream>, stream: LogStream) -> bool {
    match filter {
        None => true,
        Some(want) => want == stream,
    }
}

fn decode_line(offset: u64, raw: &[u8], raw_len: u64) -> LogEntryDto {
    let (stream, prefix) = if raw.starts_with(b"[stderr] ") {
        (LogStream::Stderr, b"[stderr] ".len())
    } else if raw.starts_with(b"[stdout] ") {
        (LogStream::Stdout, b"[stdout] ".len())
    } else {
        (LogStream::Stdout, 0)
    };
    let text_len = raw_len.saturating_sub(prefix as u64);
    let truncated = text_len > MAX_LOG_LINE_BYTES as u64;
    let available = raw.len().saturating_sub(prefix);
    let take = available.min(MAX_LOG_LINE_BYTES);
    let mut slice = &raw[prefix..prefix + take];
    if truncated {
        if let Err(error) = std::str::from_utf8(slice) {
            if error.error_len().is_none() {
                slice = &slice[..error.valid_up_to()];
            }
        }
    }
    LogEntryDto {
        seq: offset,
        offset,
        stream,
        text: String::from_utf8_lossy(slice).into_owned(),
        timestamp: None,
        line_truncated: truncated,
    }
}

fn read_line_entry(file: &File, start: u64, content_end: u64) -> Result<LogEntryDto, HistoryError> {
    let raw_len = content_end.saturating_sub(start);
    let window_len = raw_len.min((9 + MAX_LOG_LINE_BYTES) as u64);
    let raw = read_range(file, start, start + window_len)?;
    Ok(decode_line(start, &raw, raw_len))
}

fn has_more_complete_line(snapshot: &LogSnapshot, from: u64) -> Result<bool, HistoryError> {
    if from >= snapshot.content_end {
        return Ok(false);
    }
    if snapshot.truncated {
        return Ok(true);
    }
    Ok(find_first_newline(&snapshot.file, from, snapshot.content_end)?.is_some())
}

fn scan_forward(
    snapshot: &LogSnapshot,
    after: u64,
    filter: Option<LogStream>,
    limit: usize,
) -> Result<ScanOutcome, HistoryError> {
    let start = after.min(snapshot.content_end);
    if start >= snapshot.content_end {
        return Ok(ScanOutcome {
            entries: Vec::new(),
            byte_cursor: start,
            eof: true,
        });
    }
    let window_len = (snapshot.content_end - start).min(LOG_SCAN_BUDGET);
    let window = read_range(&snapshot.file, start, start + window_len)?;
    let mut entries: Vec<LogEntryDto> = Vec::new();
    let mut pos = 0usize;
    loop {
        if pos >= window.len() {
            let cursor = start + pos as u64;
            return Ok(ScanOutcome {
                entries,
                byte_cursor: cursor,
                eof: cursor >= snapshot.content_end,
            });
        }
        let abs_pos = start + pos as u64;
        if let Some(rel) = window[pos..].iter().position(|byte| *byte == b'\n') {
            let newline_index = pos + rel;
            let content = &window[pos..newline_index];
            let entry = decode_line(abs_pos, content, content.len() as u64);
            pos = newline_index + 1;
            if stream_selected(filter, entry.stream) {
                entries.push(entry);
                if entries.len() >= limit {
                    let cursor = start + pos as u64;
                    let eof = !has_more_complete_line(snapshot, cursor)?;
                    return Ok(ScanOutcome {
                        entries,
                        byte_cursor: cursor,
                        eof,
                    });
                }
            }
            continue;
        }
        let window_end = start + window.len() as u64;
        if window_end >= snapshot.content_end {
            if snapshot.truncated && abs_pos < snapshot.content_end {
                let content = &window[pos..];
                let entry = decode_line(abs_pos, content, content.len() as u64);
                if stream_selected(filter, entry.stream) {
                    entries.push(entry);
                }
                return Ok(ScanOutcome {
                    entries,
                    byte_cursor: snapshot.content_end,
                    eof: true,
                });
            }
            return Ok(ScanOutcome {
                entries,
                byte_cursor: abs_pos,
                eof: true,
            });
        }
        match find_first_newline(&snapshot.file, window_end, snapshot.content_end)? {
            Some(newline) => {
                let entry = read_line_entry(&snapshot.file, abs_pos, newline)?;
                let cursor = newline + 1;
                if stream_selected(filter, entry.stream) {
                    entries.push(entry);
                }
                let eof = !has_more_complete_line(snapshot, cursor)?;
                return Ok(ScanOutcome {
                    entries,
                    byte_cursor: cursor,
                    eof,
                });
            }
            None => {
                if snapshot.truncated {
                    let entry = read_line_entry(&snapshot.file, abs_pos, snapshot.content_end)?;
                    if stream_selected(filter, entry.stream) {
                        entries.push(entry);
                    }
                    return Ok(ScanOutcome {
                        entries,
                        byte_cursor: snapshot.content_end,
                        eof: true,
                    });
                }
                return Ok(ScanOutcome {
                    entries,
                    byte_cursor: abs_pos,
                    eof: true,
                });
            }
        }
    }
}

fn scan_backward(
    snapshot: &LogSnapshot,
    before: u64,
    filter: Option<LogStream>,
    limit: usize,
) -> Result<ScanOutcome, HistoryError> {
    let mut end = before.min(snapshot.content_end);
    if end == 0 {
        return Ok(ScanOutcome {
            entries: Vec::new(),
            byte_cursor: 0,
            eof: true,
        });
    }
    let last = read_byte(&snapshot.file, end - 1)?;
    let implicit_final = snapshot.truncated && end == snapshot.content_end && last != b'\n';
    if !implicit_final && last != b'\n' {
        match find_last_newline(&snapshot.file, end - 1)? {
            Some(position) => end = position + 1,
            None => {
                return Ok(ScanOutcome {
                    entries: Vec::new(),
                    byte_cursor: 0,
                    eof: true,
                })
            }
        }
    }
    let raw_lower = end.saturating_sub(LOG_SCAN_BUDGET);
    let window = read_range(&snapshot.file, raw_lower, end)?;
    let (begin_offset, parse_window) = if raw_lower == 0 {
        (0u64, &window[..])
    } else {
        match window.iter().position(|byte| *byte == b'\n') {
            Some(index) => (raw_lower + index as u64 + 1, &window[index + 1..]),
            None => {
                let line_start = match find_last_newline(&snapshot.file, raw_lower)? {
                    Some(position) => position + 1,
                    None => 0,
                };
                let content_end = if implicit_final { end } else { end - 1 };
                let entry = read_line_entry(&snapshot.file, line_start, content_end)?;
                let mut entries = Vec::new();
                if stream_selected(filter, entry.stream) {
                    entries.push(entry);
                }
                return Ok(ScanOutcome {
                    entries,
                    byte_cursor: line_start,
                    eof: line_start == 0,
                });
            }
        }
    };
    let mut entries_rev: Vec<LogEntryDto> = Vec::new();
    let mut boundary: Option<u64> = None;
    let mut cursor_end = end;
    let mut line_is_implicit = implicit_final;
    loop {
        if cursor_end <= begin_offset {
            break;
        }
        let content_end = if line_is_implicit {
            cursor_end
        } else {
            cursor_end - 1
        };
        let rel_end = (content_end - begin_offset) as usize;
        let rel_start = match parse_window[..rel_end]
            .iter()
            .rposition(|byte| *byte == b'\n')
        {
            Some(index) => index + 1,
            None => 0,
        };
        let line_start = begin_offset + rel_start as u64;
        let raw = &parse_window[rel_start..rel_end];
        let entry = decode_line(line_start, raw, raw.len() as u64);
        if stream_selected(filter, entry.stream) {
            entries_rev.push(entry);
            if entries_rev.len() >= limit {
                boundary = Some(line_start);
                break;
            }
        }
        line_is_implicit = false;
        cursor_end = line_start;
    }
    entries_rev.reverse();
    let byte_cursor = boundary.unwrap_or(begin_offset);
    Ok(ScanOutcome {
        entries: entries_rev,
        byte_cursor,
        eof: byte_cursor == 0,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;
    use serde_json::json;

    const TS_START: &str = "2026-01-01T00:00:00.000Z";
    const TS_END: &str = "2026-01-01T00:01:05.000Z";

    struct Fixture {
        dir: PathBuf,
        db: Arc<Database>,
        service: HistoryService,
    }

    impl Fixture {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "pm-history-{label}-{}",
                Uuid::new_v4()
            ));
            fs::create_dir_all(&dir).unwrap();
            let db = Arc::new(Database::open_in_memory().unwrap());
            let service = HistoryService::new(db.clone(), dir.clone());
            Self { dir, db, service }
        }

        fn task_log_path(&self, execution_id: &str, run_id: &str) -> PathBuf {
            self.dir
                .join("logs")
                .join("tasks")
                .join(execution_id)
                .join(run_id)
                .join("run.log")
        }

        fn service_log_path(&self, session_id: &str) -> PathBuf {
            self.dir
                .join("logs")
                .join("services")
                .join(session_id)
                .join("run.log")
        }

        fn seed_task_run(&self, tag: &str, state: &str, summary: Option<&str>) -> SeededRun {
            let reg = format!("reg-{tag}");
            let task = format!("task-{tag}");
            let req = format!("req-{tag}");
            let execution_id = Uuid::new_v4().to_string();
            let run_id = Uuid::new_v4().to_string();
            let log_path = self.task_log_path(&execution_id, &run_id);
            insert_registration(&self.db, &reg, "task");
            insert_task_definition(&self.db, &task, &reg);
            insert_request(
                &self.db,
                &req,
                &reg,
                "manual",
                "user",
                "local-user",
                "started",
                "started",
                None,
                None,
                TS_START,
            );
            insert_execution(
                &self.db,
                &execution_id,
                &task,
                &req,
                state,
                1,
                Some(TS_START),
                Some(TS_END),
                Some(0),
                None,
                Some("done"),
                TS_START,
            );
            link_request_execution(&self.db, &req, &execution_id);
            let log_path_string = log_path.to_string_lossy().into_owned();
            insert_attempt(
                &self.db,
                &run_id,
                &execution_id,
                1,
                state,
                Some(0),
                None,
                Some(TS_START),
                Some(TS_END),
                Some(&log_path_string),
                summary,
                0,
            );
            SeededRun { run_id, log_path }
        }

        fn seed_service_session(
            &self,
            tag: &str,
            state: &str,
            summary: Option<&str>,
        ) -> SeededSession {
            let reg = format!("svc-reg-{tag}");
            let svc = format!("svc-def-{tag}");
            let session_id = Uuid::new_v4().to_string();
            let log_path = self.service_log_path(&session_id);
            insert_registration(&self.db, &reg, "service");
            insert_service_definition(&self.db, &svc, &reg);
            let log_path_string = log_path.to_string_lossy().into_owned();
            insert_service_session(
                &self.db,
                &session_id,
                &svc,
                None,
                "manual",
                None,
                state,
                Some(7000),
                Some(TS_START),
                None,
                None,
                None,
                Some(&log_path_string),
                summary,
            );
            SeededSession {
                registration_id: reg,
                session_id,
                log_path,
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    struct SeededRun {
        run_id: String,
        log_path: PathBuf,
    }

    struct SeededSession {
        registration_id: String,
        session_id: String,
        log_path: PathBuf,
    }

    fn write_file(path: &Path, content: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    fn insert_registration(db: &Database, id: &str, kind: &str) {
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO registered_scripts
                     (id, path, manifest_id, name, kind, trusted, available, created_at, updated_at)
                 VALUES (?1, ?2, ?3, 'Fixture Script', ?4, 1, 1, ?5, ?5)",
                params![
                    id,
                    format!("C:\\fixtures\\{id}"),
                    format!("pm.fixture.{id}"),
                    kind,
                    TS_START
                ],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn insert_task_definition(db: &Database, id: &str, registration_id: &str) {
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO task_definitions
                     (id, registration_id, display_name, created_at, updated_at)
                 VALUES (?1, ?2, 'Fixture Task', ?3, ?3)",
                params![id, registration_id, TS_START],
            )?;
            Ok(())
        })
        .unwrap();
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_request(
        db: &Database,
        id: &str,
        registration_id: &str,
        trigger_type: &str,
        principal_type: &str,
        principal_id: &str,
        outcome: &str,
        status: &str,
        reason: Option<&str>,
        inputs_digest: Option<&str>,
        created_at: &str,
    ) {
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO task_requests
                     (id, registration_id, trigger_type, principal_type, principal_id,
                      inputs_digest, outcome, status, reason, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
                params![
                    id,
                    registration_id,
                    trigger_type,
                    principal_type,
                    principal_id,
                    inputs_digest,
                    outcome,
                    status,
                    reason,
                    created_at
                ],
            )?;
            Ok(())
        })
        .unwrap();
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_execution(
        db: &Database,
        id: &str,
        task_id: &str,
        request_id: &str,
        state: &str,
        attempt_count: i64,
        started_at: Option<&str>,
        finished_at: Option<&str>,
        exit_code: Option<i64>,
        failure_reason: Option<&str>,
        summary: Option<&str>,
        created_at: &str,
    ) {
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO executions
                     (id, task_id, request_id, state, attempt_count, started_at, finished_at,
                      exit_code, failure_reason, summary, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)",
                params![
                    id,
                    task_id,
                    request_id,
                    state,
                    attempt_count,
                    started_at,
                    finished_at,
                    exit_code,
                    failure_reason,
                    summary,
                    created_at
                ],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn link_request_execution(db: &Database, request_id: &str, execution_id: &str) {
        db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE task_requests SET execution_id = ?2 WHERE id = ?1",
                params![request_id, execution_id],
            )?;
            Ok(())
        })
        .unwrap();
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_attempt(
        db: &Database,
        id: &str,
        execution_id: &str,
        attempt_no: i64,
        state: &str,
        exit_code: Option<i64>,
        failure_reason: Option<&str>,
        started_at: Option<&str>,
        finished_at: Option<&str>,
        log_path: Option<&str>,
        summary: Option<&str>,
        results_truncated: i64,
    ) {
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO attempts
                     (id, execution_id, attempt_no, state, exit_code, failure_reason,
                      started_at, finished_at, log_path, summary, results_truncated,
                      created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)",
                params![
                    id,
                    execution_id,
                    attempt_no,
                    state,
                    exit_code,
                    failure_reason,
                    started_at,
                    finished_at,
                    log_path,
                    summary,
                    results_truncated,
                    TS_START
                ],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn insert_service_definition(db: &Database, id: &str, registration_id: &str) {
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO service_definitions
                     (id, registration_id, display_name, created_at, updated_at)
                 VALUES (?1, ?2, 'Fixture Service', ?3, ?3)",
                params![id, registration_id, TS_START],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn insert_recovery_chain(db: &Database, id: &str, service_id: &str, restart_attempt: i64) {
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO recovery_chains
                     (id, service_id, restart_attempt, restart_budget_used, state,
                      created_at, updated_at)
                 VALUES (?1, ?2, ?3, 0, 'active', ?4, ?4)",
                params![id, service_id, restart_attempt, TS_START],
            )?;
            Ok(())
        })
        .unwrap();
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_service_session(
        db: &Database,
        id: &str,
        service_id: &str,
        recovery_chain_id: Option<&str>,
        trigger_type: &str,
        caller_id: Option<&str>,
        state: &str,
        pid: Option<i64>,
        started_at: Option<&str>,
        ready_at: Option<&str>,
        finished_at: Option<&str>,
        ready_addresses_json: Option<&str>,
        log_path: Option<&str>,
        summary: Option<&str>,
    ) {
        let exit_code = 0i64;
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO service_sessions
                     (id, service_id, recovery_chain_id, trigger_type, caller_id, state, pid,
                      started_at, ready_at, finished_at, exit_code, ready_addresses_json,
                      log_path, summary, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?15)",
                params![
                    id,
                    service_id,
                    recovery_chain_id,
                    trigger_type,
                    caller_id,
                    state,
                    pid,
                    started_at,
                    ready_at,
                    finished_at,
                    exit_code,
                    ready_addresses_json,
                    log_path,
                    summary,
                    TS_START
                ],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn insert_structured_event(
        db: &Database,
        session_id: &str,
        seq: i64,
        event_type: &str,
        payload: Value,
        created_at: &str,
    ) {
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO structured_events
                     (session_id, event_type, payload_json, seq, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![session_id, event_type, payload.to_string(), seq, created_at],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn update_attempt_log_path(db: &Database, run_id: &str, log_path: Option<&str>) {
        db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE attempts SET log_path = ?2 WHERE id = ?1",
                params![run_id, log_path],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn create_junction(link: &Path, target: &Path) {
        if let Some(parent) = link.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &link.to_string_lossy(),
                &target.to_string_lossy(),
            ])
            .status()
            .expect("run mklink");
        assert!(status.success(), "mklink /J failed; junction fixture unavailable");
    }

    // -- History ------------------------------------------------------------

    #[test]
    fn request_history_paginates_and_includes_execution_attempts() {
        let fx = Fixture::new("req-history");
        insert_registration(&fx.db, "reg-task", "task");
        insert_registration(&fx.db, "reg-svc", "service");
        insert_task_definition(&fx.db, "task-def", "reg-task");

        insert_request(
            &fx.db,
            "req-skip",
            "reg-task",
            "manual",
            "user",
            "local-user",
            "skipped",
            "skipped",
            Some("overlap"),
            None,
            "2026-01-01T00:00:00.000Z",
        );
        insert_request(
            &fx.db,
            "req-run",
            "reg-task",
            "manual",
            "user",
            "local-user",
            "started",
            "started",
            None,
            Some("{\"target\":\"redacted\"}"),
            "2026-01-01T00:01:00.000Z",
        );
        let exec_1 = Uuid::new_v4().to_string();
        let run_1 = Uuid::new_v4().to_string();
        let run_2 = Uuid::new_v4().to_string();
        insert_execution(
            &fx.db,
            &exec_1,
            "task-def",
            "req-run",
            "succeeded",
            2,
            Some("2026-01-01T00:01:00.000Z"),
            Some("2026-01-01T00:02:05.000Z"),
            Some(0),
            None,
            Some("done"),
            "2026-01-01T00:01:00.000Z",
        );
        link_request_execution(&fx.db, "req-run", &exec_1);
        let log_1 = fx.task_log_path(&exec_1, &run_1);
        write_file(&log_1, b"[stdout] first\n");
        let log_2 = fx.task_log_path(&exec_1, &run_2);
        insert_attempt(
            &fx.db,
            &run_1,
            &exec_1,
            1,
            "failed",
            Some(1),
            Some("non_zero_exit"),
            Some("2026-01-01T00:01:00.000Z"),
            Some("2026-01-01T00:01:30.000Z"),
            Some(&log_1.to_string_lossy()),
            Some("attempt one"),
            0,
        );
        insert_attempt(
            &fx.db,
            &run_2,
            &exec_1,
            2,
            "succeeded",
            Some(0),
            None,
            Some("2026-01-01T00:01:40.000Z"),
            Some("2026-01-01T00:02:05.000Z"),
            Some(&log_2.to_string_lossy()),
            Some("attempt two"),
            0,
        );

        insert_request(
            &fx.db,
            "req-run2",
            "reg-task",
            "schedule",
            "system",
            "scheduler",
            "started",
            "started",
            None,
            None,
            "2026-01-01T00:02:00.000Z",
        );
        let exec_2 = Uuid::new_v4().to_string();
        insert_execution(
            &fx.db,
            &exec_2,
            "task-def",
            "req-run2",
            "succeeded",
            0,
            Some("2026-01-01T00:02:00.000Z"),
            Some("2026-01-01T00:02:05.000Z"),
            Some(0),
            None,
            Some("second"),
            "2026-01-01T00:02:00.000Z",
        );
        link_request_execution(&fx.db, "req-run2", &exec_2);

        let page = fx
            .service
            .request_history("reg-task", &RequestHistoryQuery::default())
            .unwrap();
        assert!(page.revision >= 0);
        assert_eq!(page.items.len(), 3);
        assert_eq!(page.items[0].request_id, "req-run2");
        assert_eq!(page.items[1].request_id, "req-run");
        assert_eq!(page.items[2].request_id, "req-skip");
        assert!(page.next_cursor.is_none());

        let skipped = &page.items[2];
        assert_eq!(skipped.outcome, RequestOutcome::Skipped);
        assert_eq!(skipped.status, RequestStatus::Skipped);
        assert_eq!(skipped.reason, Some(RequestReason::Overlap));
        assert!(skipped.execution.is_none());

        let run_item = &page.items[1];
        assert_eq!(run_item.trigger_type, "manual");
        assert_eq!(run_item.principal_type, "user");
        assert_eq!(run_item.principal_id, "local-user");
        assert_eq!(
            run_item.inputs_summary.as_deref(),
            Some("{\"target\":\"redacted\"}")
        );
        let execution = run_item.execution.as_ref().expect("execution summary");
        assert_eq!(execution.execution_id, exec_1);
        assert_eq!(execution.state, ExecutionState::Succeeded);
        assert_eq!(execution.attempt_count, 2);
        assert_eq!(execution.duration_ms, Some(65_000));
        assert_eq!(execution.summary.as_deref(), Some("done"));
        assert_eq!(execution.attempts.len(), 2);
        assert_eq!(execution.attempts[0].run_id, run_1);
        assert_eq!(execution.attempts[0].state, AttemptState::Failed);
        assert_eq!(
            execution.attempts[0].failure_reason,
            Some(FailureReason::NonZeroExit)
        );
        assert_eq!(execution.attempts[0].duration_ms, Some(30_000));
        assert!(execution.attempts[0].log_available);
        assert_eq!(execution.attempts[0].summary.as_deref(), Some("attempt one"));
        assert_eq!(execution.attempts[1].run_id, run_2);
        assert_eq!(execution.attempts[1].state, AttemptState::Succeeded);
        assert_eq!(execution.attempts[1].duration_ms, Some(25_000));
        assert!(!execution.attempts[1].log_available);
        assert_eq!(execution.attempts[1].summary.as_deref(), Some("attempt two"));

        let first = fx
            .service
            .request_history(
                "reg-task",
                &RequestHistoryQuery {
                    limit: Some(2),
                    ..RequestHistoryQuery::default()
                },
            )
            .unwrap();
        assert_eq!(first.items.len(), 2);
        assert_eq!(first.items[0].request_id, "req-run2");
        assert_eq!(first.items[1].request_id, "req-run");
        let cursor = first.next_cursor.expect("next cursor");
        let second = fx
            .service
            .request_history(
                "reg-task",
                &RequestHistoryQuery {
                    before_id: Some(cursor),
                    limit: Some(2),
                    ..RequestHistoryQuery::default()
                },
            )
            .unwrap();
        assert_eq!(second.items.len(), 1);
        assert_eq!(second.items[0].request_id, "req-skip");
        assert!(second.next_cursor.is_none());

        let skipped_only = fx
            .service
            .request_history(
                "reg-task",
                &RequestHistoryQuery {
                    status: Some(RequestStatus::Skipped),
                    ..RequestHistoryQuery::default()
                },
            )
            .unwrap();
        assert_eq!(skipped_only.items.len(), 1);
        assert_eq!(skipped_only.items[0].request_id, "req-skip");

        let detail = fx.service.request_detail("req-run").unwrap();
        assert_eq!(detail, page.items[1]);
        let missing = fx.service.request_detail("missing-request").unwrap_err();
        assert_eq!(missing.code, HistoryErrorCode::NotFound);

        let wrong_kind = fx
            .service
            .request_history("reg-svc", &RequestHistoryQuery::default())
            .unwrap_err();
        assert_eq!(wrong_kind.code, HistoryErrorCode::NotFound);
        let unknown = fx
            .service
            .request_history("nope", &RequestHistoryQuery::default())
            .unwrap_err();
        assert_eq!(unknown.code, HistoryErrorCode::NotFound);

        let executions = fx
            .service
            .execution_history("reg-task", &ExecutionHistoryQuery::default())
            .unwrap();
        assert_eq!(executions.items.len(), 2);
        assert_eq!(executions.items[0].execution_id, exec_2);
        assert_eq!(executions.items[1].execution_id, exec_1);
        let item = &executions.items[1];
        assert_eq!(item.request_id, "req-run");
        assert_eq!(item.registration_id, "reg-task");
        assert_eq!(item.task_name, "Fixture Task");
        assert_eq!(item.state, ExecutionState::Succeeded);
        assert_eq!(item.attempt_count, 2);
        assert_eq!(item.run_id.as_deref(), Some(run_2.as_str()));
        assert_eq!(item.trigger_type, "manual");
        assert_eq!(item.principal_type, "user");
        assert_eq!(item.principal_id, "local-user");
        assert_eq!(item.inputs_summary.as_deref(), Some("{\"target\":\"redacted\"}"));
        assert_eq!(item.duration_ms, Some(65_000));
        assert_eq!(item.summary.as_deref(), Some("done"));

        let first_exec = fx
            .service
            .execution_history(
                "reg-task",
                &ExecutionHistoryQuery {
                    limit: Some(1),
                    ..ExecutionHistoryQuery::default()
                },
            )
            .unwrap();
        assert_eq!(first_exec.items.len(), 1);
        assert_eq!(first_exec.items[0].execution_id, exec_2);
        let exec_cursor = first_exec.next_cursor.expect("execution cursor");
        let second_exec = fx
            .service
            .execution_history(
                "reg-task",
                &ExecutionHistoryQuery {
                    before_id: Some(exec_cursor),
                    limit: Some(1),
                    ..ExecutionHistoryQuery::default()
                },
            )
            .unwrap();
        assert_eq!(second_exec.items.len(), 1);
        assert_eq!(second_exec.items[0].execution_id, exec_1);
        assert!(second_exec.next_cursor.is_none());

        let filtered = fx
            .service
            .execution_history(
                "reg-task",
                &ExecutionHistoryQuery {
                    state: Some(ExecutionState::Running),
                    ..ExecutionHistoryQuery::default()
                },
            )
            .unwrap();
        assert!(filtered.items.is_empty());
        let wrong_kind = fx
            .service
            .execution_history("reg-svc", &ExecutionHistoryQuery::default())
            .unwrap_err();
        assert_eq!(wrong_kind.code, HistoryErrorCode::NotFound);
    }

    #[test]
    fn service_session_history_and_detail_preserve_summary_and_events() {
        let fx = Fixture::new("svc-history");
        insert_registration(&fx.db, "svc-reg", "service");
        insert_registration(&fx.db, "task-reg", "task");
        insert_service_definition(&fx.db, "svc-def", "svc-reg");
        insert_recovery_chain(&fx.db, "chain-1", "svc-def", 2);

        insert_service_session(
            &fx.db,
            "sess-old",
            "svc-def",
            None,
            "manual",
            None,
            "stopped",
            Some(7000),
            Some("2026-01-01T00:00:00.000Z"),
            Some("2026-01-01T00:00:10.000Z"),
            Some("2026-01-01T00:01:10.000Z"),
            None,
            None,
            Some("old summary"),
        );
        let session_id = Uuid::new_v4().to_string();
        let log_path = fx.service_log_path(&session_id);
        write_file(&log_path, b"[stdout] ready\n");
        let ready_json = json!({
            "url": "http://127.0.0.1:9000/",
            "message": "up",
            "links": [{"label": "Open", "url": "http://127.0.0.1:9000/"}]
        })
        .to_string();
        insert_service_session(
            &fx.db,
            &session_id,
            "svc-def",
            Some("chain-1"),
            "restart",
            Some("plugin:acme"),
            "ready",
            Some(7001),
            Some("2026-01-01T00:02:00.000Z"),
            Some("2026-01-01T00:02:05.000Z"),
            None,
            Some(&ready_json),
            Some(&log_path.to_string_lossy()),
            None,
        );

        insert_structured_event(
            &fx.db,
            &session_id,
            2,
            "service.stopped",
            json!({"phase": "done"}),
            "2026-01-01T00:02:06.000Z",
        );
        insert_structured_event(
            &fx.db,
            &session_id,
            1,
            "service.ready",
            json!({"phase": "ready"}),
            "2026-01-01T00:02:05.000Z",
        );

        let page = fx
            .service
            .service_session_history("svc-reg", &ServiceSessionHistoryQuery::default())
            .unwrap();
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].session_id, session_id);
        assert_eq!(page.items[1].session_id, "sess-old");
        assert!(page.next_cursor.is_none());

        let new = &page.items[0];
        assert_eq!(new.service_definition_id, "svc-def");
        assert_eq!(new.registration_id, "svc-reg");
        assert_eq!(new.state, ServiceState::Ready);
        assert_eq!(new.trigger_type, "restart");
        assert_eq!(new.caller_id.as_deref(), Some("plugin:acme"));
        assert_eq!(new.pid, Some(7001));
        assert_eq!(new.started_at.as_deref(), Some("2026-01-01T00:02:00.000Z"));
        assert_eq!(new.ready_at.as_deref(), Some("2026-01-01T00:02:05.000Z"));
        assert!(new.finished_at.is_none());
        assert!(new.duration_ms.is_none());
        assert!(new.summary.is_none());
        assert_eq!(new.recovery_chain_id.as_deref(), Some("chain-1"));
        assert_eq!(new.restart_attempt, 2);
        assert_eq!(new.ready_url.as_deref(), Some("http://127.0.0.1:9000/"));
        assert_eq!(new.ready_message.as_deref(), Some("up"));
        assert_eq!(new.ready_links.len(), 1);
        assert_eq!(new.ready_links[0].label, "Open");
        assert!(new.log_available);

        let old = &page.items[1];
        assert_eq!(old.state, ServiceState::Stopped);
        assert_eq!(old.duration_ms, Some(70_000));
        assert_eq!(old.exit_code, Some(0));
        assert_eq!(old.summary.as_deref(), Some("old summary"));
        assert_eq!(old.restart_attempt, 0);
        assert!(old.ready_links.is_empty());
        assert!(!old.log_available);

        let filtered = fx
            .service
            .service_session_history(
                "svc-reg",
                &ServiceSessionHistoryQuery {
                    state: Some(ServiceState::Stopped),
                    ..ServiceSessionHistoryQuery::default()
                },
            )
            .unwrap();
        assert_eq!(filtered.items.len(), 1);
        assert_eq!(filtered.items[0].session_id, "sess-old");

        let first = fx
            .service
            .service_session_history(
                "svc-reg",
                &ServiceSessionHistoryQuery {
                    limit: Some(1),
                    ..ServiceSessionHistoryQuery::default()
                },
            )
            .unwrap();
        assert_eq!(first.items.len(), 1);
        assert_eq!(first.items[0].session_id, session_id);
        let cursor = first.next_cursor.expect("session cursor");
        let second = fx
            .service
            .service_session_history(
                "svc-reg",
                &ServiceSessionHistoryQuery {
                    before_id: Some(cursor),
                    limit: Some(1),
                    ..ServiceSessionHistoryQuery::default()
                },
            )
            .unwrap();
        assert_eq!(second.items.len(), 1);
        assert_eq!(second.items[0].session_id, "sess-old");
        assert!(second.next_cursor.is_none());

        let detail = fx.service.service_session_detail(&session_id).unwrap();
        assert_eq!(detail.session, *new);
        assert_eq!(detail.structured_events.len(), 2);
        assert_eq!(detail.structured_events[0].seq, 1);
        assert_eq!(detail.structured_events[0].event_type, "service.ready");
        assert_eq!(detail.structured_events[0].payload, json!({"phase": "ready"}));
        assert_eq!(detail.structured_events[1].seq, 2);
        assert_eq!(detail.structured_events[1].event_type, "service.stopped");
        assert_eq!(detail.structured_events[1].payload, json!({"phase": "done"}));

        let missing = fx.service.service_session_detail("missing-session").unwrap_err();
        assert_eq!(missing.code, HistoryErrorCode::NotFound);
        let wrong_kind = fx
            .service
            .service_session_history("task-reg", &ServiceSessionHistoryQuery::default())
            .unwrap_err();
        assert_eq!(wrong_kind.code, HistoryErrorCode::NotFound);
        let unknown = fx
            .service
            .service_session_history("nope", &ServiceSessionHistoryQuery::default())
            .unwrap_err();
        assert_eq!(unknown.code, HistoryErrorCode::NotFound);
    }

    // -- Managed logs -------------------------------------------------------

    #[test]
    fn backward_log_page_reads_tail_with_cursors_stream_filter_and_bounds() {
        let fx = Fixture::new("log-backward");
        let run = fx.seed_task_run("run", "succeeded", Some("attempt summary"));
        let content = "[stdout] alpha\n[stderr] oops\n[stdout] beta\n[stderr] warn\n[stdout] gamma\n";
        write_file(&run.log_path, content.as_bytes());
        let file_len = content.len() as u64;
        let offset_alpha = 0u64;
        let offset_oops = "[stdout] alpha\n".len() as u64;
        let offset_beta = offset_oops + "[stderr] oops\n".len() as u64;
        let offset_warn = offset_beta + "[stdout] beta\n".len() as u64;
        let offset_gamma = offset_warn + "[stderr] warn\n".len() as u64;
        let offset_end = file_len;

        let page = fx
            .service
            .run_log_page(
                &run.run_id,
                &LogPageQuery {
                    limit: Some(2),
                    ..LogPageQuery::default()
                },
            )
            .unwrap();
        assert_eq!(page.direction, LogPageDirection::Backward);
        assert!(page.log_available);
        assert_eq!(page.logging_state, LoggingState::Ok);
        assert!(page.degraded_reason.is_none());
        assert!(!page.truncated);
        assert!(page.truncated_at.is_none());
        assert_eq!(page.total_bytes, file_len);
        assert_eq!(page.byte_limit, DEFAULT_RUN_LOG_MAX_BYTES);
        assert_eq!(page.summary.as_deref(), Some("attempt summary"));
        assert_eq!(page.entries.len(), 2);
        assert_eq!(page.entries[0].offset, offset_warn);
        assert_eq!(page.entries[0].seq, offset_warn);
        assert_eq!(page.entries[0].stream, LogStream::Stderr);
        assert_eq!(page.entries[0].text, "warn");
        assert!(page.entries[0].timestamp.is_none());
        assert!(!page.entries[0].line_truncated);
        assert_eq!(page.entries[1].offset, offset_gamma);
        assert_eq!(page.entries[1].stream, LogStream::Stdout);
        assert_eq!(page.entries[1].text, "gamma");
        assert_eq!(page.byte_cursor, offset_warn);
        assert_eq!(page.next_cursor, Some(offset_warn));
        assert!(!page.eof);

        let older = fx
            .service
            .run_log_page(
                &run.run_id,
                &LogPageQuery {
                    before_offset: page.next_cursor,
                    limit: Some(2),
                    ..LogPageQuery::default()
                },
            )
            .unwrap();
        assert_eq!(older.entries.len(), 2);
        assert_eq!(older.entries[0].offset, offset_oops);
        assert_eq!(older.entries[0].stream, LogStream::Stderr);
        assert_eq!(older.entries[0].text, "oops");
        assert_eq!(older.entries[1].offset, offset_beta);
        assert_eq!(older.entries[1].stream, LogStream::Stdout);
        assert_eq!(older.entries[1].text, "beta");
        assert_eq!(older.byte_cursor, offset_oops);
        assert_eq!(older.next_cursor, Some(offset_oops));
        assert!(!older.eof);

        let oldest = fx
            .service
            .run_log_page(
                &run.run_id,
                &LogPageQuery {
                    before_offset: older.next_cursor,
                    limit: Some(2),
                    ..LogPageQuery::default()
                },
            )
            .unwrap();
        assert_eq!(oldest.entries.len(), 1);
        assert_eq!(oldest.entries[0].offset, offset_alpha);
        assert_eq!(oldest.entries[0].text, "alpha");
        assert_eq!(oldest.byte_cursor, 0);
        assert!(oldest.next_cursor.is_none());
        assert!(oldest.eof);

        let stderr_only = fx
            .service
            .run_log_page(
                &run.run_id,
                &LogPageQuery {
                    stream: Some(LogStream::Stderr),
                    ..LogPageQuery::default()
                },
            )
            .unwrap();
        assert_eq!(stderr_only.entries.len(), 2);
        assert_eq!(stderr_only.entries[0].text, "oops");
        assert_eq!(stderr_only.entries[1].text, "warn");
        assert!(stderr_only.eof);
        assert_eq!(stderr_only.byte_cursor, 0);

        let clamped_low = fx
            .service
            .run_log_page(
                &run.run_id,
                &LogPageQuery {
                    limit: Some(0),
                    ..LogPageQuery::default()
                },
            )
            .unwrap();
        assert_eq!(clamped_low.entries.len(), 1);
        assert_eq!(clamped_low.entries[0].text, "gamma");

        let out_of_range = fx
            .service
            .run_log_page(
                &run.run_id,
                &LogPageQuery {
                    before_offset: Some(offset_end + 1),
                    ..LogPageQuery::default()
                },
            )
            .unwrap_err();
        assert_eq!(out_of_range.code, HistoryErrorCode::Validation);

        let unknown_run = fx
            .service
            .run_log_page("missing-run", &LogPageQuery::default())
            .unwrap_err();
        assert_eq!(unknown_run.code, HistoryErrorCode::NotFound);

        // Missing log file keeps the persisted summary.
        fs::remove_file(&run.log_path).unwrap();
        let missing = fx
            .service
            .run_log_page(&run.run_id, &LogPageQuery::default())
            .unwrap();
        assert!(missing.entries.is_empty());
        assert!(!missing.log_available);
        assert_eq!(missing.total_bytes, 0);
        assert!(missing.eof);
        assert!(missing.next_cursor.is_none());
        assert!(!missing.truncated);
        assert_eq!(missing.summary.as_deref(), Some("attempt summary"));

        // A tampered stored path is forbidden before any filesystem access.
        update_attempt_log_path(&fx.db, &run.run_id, Some("C:\\outside\\run.log"));
        let tampered = fx
            .service
            .run_log_page(&run.run_id, &LogPageQuery::default())
            .unwrap_err();
        assert_eq!(tampered.code, HistoryErrorCode::Forbidden);
        assert_eq!(tampered.detail.as_deref(), Some("log_path_mismatch"));
    }

    #[test]
    fn tail_log_tracks_incremental_offsets_utf8_and_line_truncation() {
        let fx = Fixture::new("log-tail");
        let run = fx.seed_task_run("tail", "succeeded", None);
        let line_one = format!("[stdout] {}\n", "a".repeat(65_530) + "中文");
        let long_text = format!("{}中tail", "b".repeat(65_535));
        let line_two = format!("[stdout] {long_text}\n");
        let content = format!("{line_one}{line_two}");
        write_file(&run.log_path, content.as_bytes());

        let first = fx
            .service
            .tail_run_log(&run.run_id, &LogTailQuery::default())
            .unwrap();
        assert_eq!(first.direction, LogPageDirection::Forward);
        assert_eq!(first.entries.len(), 2);
        assert_eq!(first.entries[0].offset, 0);
        assert_eq!(first.entries[0].stream, LogStream::Stdout);
        assert_eq!(first.entries[0].text.len(), 65_536);
        assert!(first.entries[0].text.ends_with("中文"));
        assert!(!first.entries[0].line_truncated);
        assert!(first.entries[1].line_truncated);
        assert_eq!(first.entries[1].text.len(), 65_535);
        assert!(first.entries[1].text.chars().all(|c| c == 'b'));
        assert!(first.eof);
        let end_cursor = first.byte_cursor;
        assert_eq!(end_cursor, content.len() as u64);
        assert_eq!(first.next_cursor, Some(end_cursor));

        // Append a new line and tail from the saved cursor.
        let extra = "[stderr] appended\n";
        {
            use std::io::Write;
            let mut file = OpenOptions::new().append(true).open(&run.log_path).unwrap();
            file.write_all(extra.as_bytes()).unwrap();
        }
        let second = fx
            .service
            .tail_run_log(
                &run.run_id,
                &LogTailQuery {
                    after_offset: Some(end_cursor),
                    ..LogTailQuery::default()
                },
            )
            .unwrap();
        assert_eq!(second.entries.len(), 1);
        assert_eq!(second.entries[0].offset, end_cursor);
        assert_eq!(second.entries[0].stream, LogStream::Stderr);
        assert_eq!(second.entries[0].text, "appended");
        assert!(second.eof);
        assert_eq!(second.byte_cursor, end_cursor + extra.len() as u64);
        assert_eq!(second.next_cursor, Some(end_cursor + extra.len() as u64));

        // Limit walks line by line and keeps the cursor after each complete line.
        let limited = fx
            .service
            .tail_run_log(
                &run.run_id,
                &LogTailQuery {
                    limit: Some(1),
                    ..LogTailQuery::default()
                },
            )
            .unwrap();
        assert_eq!(limited.entries.len(), 1);
        assert_eq!(limited.entries[0].text.len(), 65_536);
        assert!(!limited.eof);
        assert_eq!(limited.byte_cursor, line_one.len() as u64);
        assert_eq!(limited.next_cursor, Some(line_one.len() as u64));

        // Stream filter advances through skipped lines and reports the frontier.
        let stderr_only = fx
            .service
            .tail_run_log(
                &run.run_id,
                &LogTailQuery {
                    stream: Some(LogStream::Stderr),
                    ..LogTailQuery::default()
                },
            )
            .unwrap();
        assert_eq!(stderr_only.entries.len(), 1);
        assert_eq!(stderr_only.entries[0].text, "appended");
        assert!(stderr_only.eof);
        assert_eq!(
            stderr_only.byte_cursor,
            (content.len() + extra.len()) as u64
        );

        let out_of_range = fx
            .service
            .tail_run_log(
                &run.run_id,
                &LogTailQuery {
                    after_offset: Some((content.len() + extra.len() + 1) as u64),
                    ..LogTailQuery::default()
                },
            )
            .unwrap_err();
        assert_eq!(out_of_range.code, HistoryErrorCode::Validation);

        // Missing log file yields an empty forward page.
        fs::remove_file(&run.log_path).unwrap();
        let missing = fx
            .service
            .tail_run_log(&run.run_id, &LogTailQuery::default())
            .unwrap();
        assert!(missing.entries.is_empty());
        assert!(!missing.log_available);
        assert!(missing.eof);
        assert_eq!(missing.byte_cursor, 0);
        assert_eq!(missing.next_cursor, Some(0));
    }

    #[test]
    fn truncated_log_strips_marker_and_handles_implicit_final_line() {
        let fx = Fixture::new("log-truncated");
        let run = fx.seed_task_run("trunc", "succeeded", None);
        let content = "[stdout] one\n[stdout] two-partial";
        let bytes = format!("{content}{LOG_TRUNCATION_MARKER}");
        write_file(&run.log_path, bytes.as_bytes());

        let page = fx
            .service
            .run_log_page(&run.run_id, &LogPageQuery::default())
            .unwrap();
        assert!(page.truncated);
        assert!(page.truncated_at.is_some());
        assert_eq!(page.total_bytes, bytes.len() as u64);
        assert_eq!(page.entries.len(), 2);
        assert_eq!(page.entries[0].text, "one");
        assert_eq!(page.entries[1].text, "two-partial");
        assert!(page.entries.iter().all(|entry| !entry.text.contains("truncated")));
        assert!(page.eof);
        assert_eq!(page.byte_cursor, 0);

        let forward = fx
            .service
            .tail_run_log(&run.run_id, &LogTailQuery::default())
            .unwrap();
        assert!(forward.truncated);
        assert_eq!(forward.entries.len(), 2);
        assert_eq!(forward.entries[0].text, "one");
        assert_eq!(forward.entries[1].text, "two-partial");
        assert_eq!(forward.byte_cursor, content.len() as u64);
        assert!(forward.eof);

        // Marker after a complete line does not create an extra empty line.
        let complete = "[stderr] solo\n";
        write_file(
            &run.log_path,
            format!("{complete}{LOG_TRUNCATION_MARKER}").as_bytes(),
        );
        let page = fx
            .service
            .run_log_page(&run.run_id, &LogPageQuery::default())
            .unwrap();
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].stream, LogStream::Stderr);
        assert_eq!(page.entries[0].text, "solo");
        assert!(page.truncated);
    }

    #[test]
    fn log_scan_is_bounded_and_ignores_trailing_incomplete_lines() {
        let fx = Fixture::new("log-bounds");
        let run = fx.seed_task_run("bounds", "succeeded", None);

        let line = format!("[stdout] {}\n", "x".repeat(980));
        let mut content = String::with_capacity(line.len() * 5_000);
        for _ in 0..5_000 {
            content.push_str(&line);
        }
        write_file(&run.log_path, content.as_bytes());
        let content_len = content.len() as u64;

        let page = fx
            .service
            .run_log_page(
                &run.run_id,
                &LogPageQuery {
                    stream: Some(LogStream::Stderr),
                    limit: Some(10),
                    ..LogPageQuery::default()
                },
            )
            .unwrap();
        assert!(page.entries.is_empty());
        assert!(!page.eof);
        assert_eq!(page.byte_cursor, page.next_cursor.unwrap());
        assert!(page.byte_cursor > 0);
        assert!(page.byte_cursor < content_len);
        assert!(content_len - page.byte_cursor <= LOG_SCAN_BUDGET);

        // A trailing line without a newline is not surfaced or consumed.
        let partial = "[stdout] partial";
        let complete = "[stdout] complete\n";
        let content = format!("{complete}{partial}");
        write_file(&run.log_path, content.as_bytes());
        let backward = fx
            .service
            .run_log_page(&run.run_id, &LogPageQuery::default())
            .unwrap();
        assert_eq!(backward.entries.len(), 1);
        assert_eq!(backward.entries[0].text, "complete");
        assert!(backward.eof);
        let forward = fx
            .service
            .tail_run_log(&run.run_id, &LogTailQuery::default())
            .unwrap();
        assert_eq!(forward.entries.len(), 1);
        assert_eq!(forward.entries[0].text, "complete");
        assert!(forward.eof);
        assert_eq!(forward.byte_cursor, complete.len() as u64);
        assert_eq!(forward.next_cursor, Some(complete.len() as u64));

        // Empty file yields empty pages without errors.
        write_file(&run.log_path, b"");
        let empty = fx
            .service
            .run_log_page(&run.run_id, &LogPageQuery::default())
            .unwrap();
        assert!(empty.entries.is_empty());
        assert!(empty.eof);
        assert!(empty.log_available);
        assert_eq!(empty.total_bytes, 0);
        assert!(empty.next_cursor.is_none());
    }

    #[test]
    fn reparse_points_inside_logs_are_forbidden() {
        let fx = Fixture::new("log-reparse");
        let run = fx.seed_task_run("reparse", "succeeded", None);
        let outside = fx.dir.join("outside-real");
        write_file(&outside.join("run.log"), b"[stdout] escaped\n");
        let link = run.log_path.parent().unwrap().to_path_buf();
        create_junction(&link, &outside);

        let result = fx.service.run_log_page(&run.run_id, &LogPageQuery::default());
        let _ = fs::remove_dir(&link);
        let error = result.unwrap_err();
        assert_eq!(error.code, HistoryErrorCode::Forbidden);
        assert_eq!(error.detail.as_deref(), Some("log_path_reparse"));
    }

    #[test]
    fn service_log_pages_use_session_scoped_paths() {
        let fx = Fixture::new("svc-log");
        let session = fx.seed_service_session("log", "ready", None);
        let content = "[stdout] started\n[stderr] boom\n";
        write_file(&session.log_path, content.as_bytes());

        let page = fx
            .service
            .service_log_page(&session.session_id, &LogPageQuery::default())
            .unwrap();
        assert!(page.log_available);
        assert_eq!(page.entries.len(), 2);
        assert_eq!(page.entries[1].text, "boom");
        assert_eq!(page.entries[1].stream, LogStream::Stderr);

        let tail = fx
            .service
            .tail_service_log(&session.session_id, &LogTailQuery::default())
            .unwrap();
        assert_eq!(tail.direction, LogPageDirection::Forward);
        assert_eq!(tail.byte_cursor, content.len() as u64);
        assert!(tail.eof);

        // Session history reports managed log availability.
        let history = fx
            .service
            .service_session_history(
                &session.registration_id,
                &ServiceSessionHistoryQuery::default(),
            )
            .unwrap();
        assert_eq!(history.items.len(), 1);
        assert!(history.items[0].log_available);

        let missing = fx
            .service
            .service_log_page("missing-session", &LogPageQuery::default())
            .unwrap_err();
        assert_eq!(missing.code, HistoryErrorCode::NotFound);
    }
}
