//! Direct SQL read/write helpers and row mapping used by the task service.

use rusqlite::Transaction;
use serde_json::Value;

use crate::application::request_repository as request_repo;
use crate::infrastructure::db::{Database, DbError};

use super::types::{ExecutionSnapshot, TaskError, TaskErrorCode, TaskServiceInner};

/// Persist the redacted manual inputs snapshot for one-click refill.
pub(super) fn update_last_manual_inputs_tx(
    tx: &Transaction<'_>,
    task_id: &str,
    manual_json: &str,
    updated_at: &str,
) -> Result<(), DbError> {
    tx.execute(
        "UPDATE task_definitions
         SET last_manual_inputs_json = ?2, updated_at = ?3
         WHERE id = ?1",
        rusqlite::params![task_id, manual_json, updated_at],
    )?;
    Ok(())
}

/// Resolve the registration id that owns an execution row.
pub(super) fn registration_id_for_execution_tx(
    tx: &Transaction<'_>,
    execution_id: &str,
) -> Result<String, DbError> {
    Ok(tx.query_row(
        "SELECT t.registration_id FROM executions e
         JOIN task_definitions t ON t.id = e.task_id
         WHERE e.id = ?1",
        rusqlite::params![execution_id],
        |row| row.get(0),
    )?)
}

/// List registrations with queued requests or non-terminal active executions.
pub(super) fn stop_target_registrations(db: &Database) -> Result<Vec<String>, TaskError> {
    let rows = db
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
    Ok(registrations)
}

impl TaskServiceInner {
    pub(super) fn get_execution(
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
        let state = request_repo::parse_execution_state(&text("state")?)
            .map_err(|error| TaskError::new(TaskErrorCode::Storage, error.to_string()))?;
        let failure_reason = match opt_text("failure_reason") {
            Some(raw) => Some(
                request_repo::parse_failure_reason(&raw)
                    .map_err(|error| TaskError::new(TaskErrorCode::Storage, error.to_string()))?,
            ),
            None => None,
        };
        let attempt = row
            .get("attempt_count")
            .and_then(Value::as_i64)
            .and_then(|value| u32::try_from(value).ok())
            .unwrap_or(0);
        let (stage, progress) = self.attempt_stage_progress(execution_id, attempt);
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
            stage,
            progress,
            failure_reason,
        }))
    }
}
