//! Interrupted-run recovery, revalidation and auto-start helpers.

use crate::application::registration_service::RegistrationService;
use crate::application::request_repository::insert_activity_tx;
use crate::application::service_service::ServiceService;
use crate::infrastructure::db::{Database, DbError};
use crate::runtime::service_supervisor::ServiceTrigger;
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::params;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

use super::types::{LifecycleError, RevalidationFailure, RevalidationReport};
// ---------------------------------------------------------------------------
// Recovery / revalidation helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone, Copy)]
pub(super) struct RecoveryCounts {
    pub(super) repaired_executions: usize,
    pub(super) repaired_attempts: usize,
    pub(super) cancelled_queued_requests: usize,
    pub(super) repaired_service_sessions: usize,
    pub(super) cancelled_recovery_chains: usize,
}

fn format_ts(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub(super) fn scalar_i64(db: &Database, sql: &str) -> Result<i64, DbError> {
    let rows = db.read_json(sql, &[])?;
    Ok(rows
        .first()
        .and_then(|row| row.values().next())
        .and_then(Value::as_i64)
        .unwrap_or(0))
}

pub(super) fn recover_database(
    db: &Database,
    now: DateTime<Utc>,
) -> Result<RecoveryCounts, DbError> {
    let ts = format_ts(now);
    let pending_attempts = scalar_i64(
        db,
        "SELECT COUNT(*) AS n FROM attempts
         WHERE state IN ('created', 'starting', 'running', 'stopping')",
    )?;
    let pending_executions = scalar_i64(
        db,
        "SELECT COUNT(*) AS n FROM executions
         WHERE state IN ('starting', 'running', 'waiting_retry', 'stopping')",
    )?;
    let queued_requests = scalar_i64(
        db,
        "SELECT COUNT(*) AS n FROM task_requests WHERE status = 'queued'",
    )?;
    let live_sessions = scalar_i64(
        db,
        "SELECT COUNT(*) AS n FROM service_sessions
         WHERE state IN ('starting', 'ready', 'running_not_ready', 'waiting_restart', 'stopping')",
    )?;
    let waiting_chains = scalar_i64(
        db,
        "SELECT COUNT(*) AS n FROM recovery_chains WHERE state = 'waiting_restart'",
    )?;
    if pending_attempts == 0
        && pending_executions == 0
        && queued_requests == 0
        && live_sessions == 0
        && waiting_chains == 0
    {
        return Ok(RecoveryCounts::default());
    }
    db.with_write_txn(|tx| {
        let repaired_attempts = tx.execute(
            "UPDATE attempts
             SET state = 'interrupted', failure_reason = 'client_interrupted',
                 finished_at = ?1, updated_at = ?1
             WHERE state IN ('created', 'starting', 'running', 'stopping')",
            params![&ts],
        )?;
        let mut counts = RecoveryCounts {
            repaired_attempts,
            ..Default::default()
        };
        let executions: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, request_id FROM executions
                 WHERE state IN ('starting', 'running', 'waiting_retry', 'stopping')",
            )?;
            let mapped = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            mapped.collect::<Result<Vec<_>, _>>()?
        };
        for (execution_id, request_id) in executions {
            tx.execute(
                "UPDATE executions
                 SET state = 'interrupted', failure_reason = 'client_interrupted',
                     finished_at = ?2, next_retry_at = NULL, updated_at = ?2
                 WHERE id = ?1",
                params![&execution_id, &ts],
            )?;
            insert_activity_tx(
                tx,
                "execution",
                &execution_id,
                "execution_interrupted",
                "Execution interrupted by client restart",
                Some(&json!({
                    "requestId": request_id,
                    "reason": "client_interrupted"
                })),
                &ts,
            )?;
            counts.repaired_executions += 1;
        }
        let queued: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, registration_id FROM task_requests WHERE status = 'queued'",
            )?;
            let mapped = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            mapped.collect::<Result<Vec<_>, _>>()?
        };
        for (request_id, registration_id) in queued {
            tx.execute(
                "UPDATE task_requests
                 SET status = 'cancelled', reason = 'recovery', updated_at = ?2
                 WHERE id = ?1 AND status = 'queued'",
                params![&request_id, &ts],
            )?;
            insert_activity_tx(
                tx,
                "request",
                &request_id,
                "request_cancelled",
                "Queued request cancelled during recovery",
                Some(&json!({
                    "registrationId": registration_id,
                    "reason": "recovery"
                })),
                &ts,
            )?;
            counts.cancelled_queued_requests += 1;
        }
        let sessions: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, service_id FROM service_sessions
                 WHERE state IN ('starting', 'ready', 'running_not_ready', 'waiting_restart', 'stopping')",
            )?;
            let mapped = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            mapped.collect::<Result<Vec<_>, _>>()?
        };
        for (session_id, service_id) in sessions {
            tx.execute(
                "UPDATE service_sessions
                 SET state = 'stopped', finished_at = ?2, summary = 'client_interrupted',
                     pid = NULL, updated_at = ?2
                 WHERE id = ?1",
                params![&session_id, &ts],
            )?;
            insert_activity_tx(
                tx,
                "service",
                &service_id,
                "service_interrupted",
                "Service session interrupted by client restart",
                Some(&json!({
                    "sessionId": session_id,
                    "reason": "client_interrupted"
                })),
                &ts,
            )?;
            counts.repaired_service_sessions += 1;
        }
        let chains: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, service_id FROM recovery_chains WHERE state = 'waiting_restart'",
            )?;
            let mapped = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            mapped.collect::<Result<Vec<_>, _>>()?
        };
        for (chain_id, service_id) in chains {
            tx.execute(
                "UPDATE recovery_chains
                 SET state = 'cancelled', next_restart_at = NULL, updated_at = ?2
                 WHERE id = ?1",
                params![&chain_id, &ts],
            )?;
            insert_activity_tx(
                tx,
                "service",
                &service_id,
                "recovery_chain_cancelled",
                "Waiting recovery chain cancelled during recovery",
                Some(&json!({
                    "recoveryChainId": chain_id,
                    "reason": "recovery"
                })),
                &ts,
            )?;
            counts.cancelled_recovery_chains += 1;
        }
        Ok(counts)
    })
}

pub(super) fn scrub_all_run_directories(data_dir: &Path) -> usize {
    let runs = data_dir.join("runs");
    let Ok(entries) = fs::read_dir(&runs) else {
        return 0;
    };
    let mut scrubbed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let _ = crate::application::task_service::scrub_and_remove_run_directory(&path);
            if path.exists() {
                let _ = fs::remove_dir_all(&path);
            }
            scrubbed += 1;
        }
    }
    scrubbed
}

pub(super) fn revalidate_registrations(
    db: &Database,
) -> Result<RevalidationReport, LifecycleError> {
    let records = db.read_json(
        "SELECT id, manifest_id FROM registered_scripts
         WHERE removed_at IS NULL ORDER BY id",
        &[],
    )?;
    let service = RegistrationService::new(db);
    let mut report = RevalidationReport::default();
    for row in records {
        let id = row
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let manifest_id = row
            .get("manifest_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        report.checked += 1;
        match service.reload(&id, false) {
            Ok(_) => report.ok += 1,
            Err(error) => report.failed.push(RevalidationFailure {
                registration_id: id,
                manifest_id,
                message: error.message,
            }),
        }
    }
    Ok(report)
}

pub(super) type AutoStartResult = (Vec<String>, Vec<(String, String)>);

pub(super) fn auto_start_services(
    db: &Database,
    services: &ServiceService,
) -> Result<AutoStartResult, LifecycleError> {
    let rows = db.read_json(
        "SELECT r.id AS registration_id
         FROM registered_scripts r
         JOIN service_definitions d ON d.registration_id = r.id
         WHERE r.removed_at IS NULL AND r.kind = 'service'
           AND r.auto_start = 1 AND r.available = 1 AND r.trusted = 1
         ORDER BY r.id",
        &[],
    )?;
    let mut started = Vec::new();
    let mut failures = Vec::new();
    for row in rows {
        let registration_id = row
            .get("registration_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        match services.start(&registration_id, ServiceTrigger::AutoStart) {
            Ok(_) => started.push(registration_id),
            Err(error) => failures.push((registration_id, error.message)),
        }
    }
    Ok((started, failures))
}
