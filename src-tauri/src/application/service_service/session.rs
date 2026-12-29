//! Service session persistence projections (ready/failure/stop) and recovery
//! notification requests.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use rusqlite::params;
use serde_json::json;

use crate::application::request_repository::insert_activity_tx;
use crate::application::task_service::scrub_and_remove_run_directory;
use crate::domain::service_state::ServiceState;
use crate::runtime::service_supervisor::{
    FailureDisposition, RecoveryNotification, RecoveryNotificationKind,
};

use super::types::{
    format_ts, load_service_target, service_state_str, ServiceHostContext,
    ServiceNotificationRequest,
};

pub(super) struct FailedPersist<'a> {
    pub(super) session_id: &'a str,
    pub(super) recovery_chain_id: &'a str,
    pub(super) restart_attempt: u32,
    pub(super) failure_state: ServiceState,
    pub(super) final_state: ServiceState,
    pub(super) disposition: &'a FailureDisposition,
    pub(super) exit_code: Option<i64>,
    pub(super) detail: Option<&'a str>,
    pub(super) at: DateTime<Utc>,
}

pub(super) struct ServiceHost {
    pub(super) ctx: Arc<ServiceHostContext>,
    pub(super) registration_id: String,
    pub(super) service_id: String,
}

impl ServiceHost {
    pub(super) fn cleanup_run(&self, session_id: &str) {
        let run_dir = self.ctx.data_dir.join("runs").join(session_id);
        if let Err(error) = scrub_and_remove_run_directory(&run_dir) {
            tracing::warn!(%error, session_id, "failed to scrub service run context");
        }
    }

    pub(super) fn handle_ready(
        &self,
        session_id: &str,
        recovery_chain_id: &str,
        restart_attempt: u32,
        ready: &crate::runtime::service_supervisor::ServiceReadyDetails,
        first_time: bool,
        at: DateTime<Utc>,
    ) {
        let ts = format_ts(at);
        let ready_json = serde_json::to_string(ready).unwrap_or_else(|_| "{}".to_string());
        let result = self.ctx.db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE service_sessions
                 SET state = 'ready', ready_at = COALESCE(ready_at, ?2),
                     ready_addresses_json = ?3, updated_at = ?4
                 WHERE id = ?1",
                params![session_id, &ts, &ready_json, &ts],
            )?;
            let (kind, message) = if first_time {
                ("service_ready", "Service ready")
            } else {
                ("service_ready_updated", "Service ready address updated")
            };
            insert_activity_tx(
                tx,
                "service",
                &self.service_id,
                kind,
                message,
                Some(&json!({
                    "sessionId": session_id,
                    "recoveryChainId": recovery_chain_id,
                    "restartAttempt": restart_attempt,
                    "url": ready.url,
                    "linkCount": ready.links.len()
                })),
                &ts,
            )?;
            Ok(())
        });
        if let Err(error) = result {
            tracing::error!(%error, session_id, "failed to persist service ready");
        }
    }

    pub(super) fn handle_failed(&self, info: FailedPersist<'_>) {
        let FailedPersist {
            session_id,
            recovery_chain_id,
            restart_attempt,
            failure_state,
            final_state,
            disposition,
            exit_code,
            detail,
            at,
        } = info;
        let ts = format_ts(at);
        let final_state_raw = service_state_str(final_state);
        let result = self.ctx.db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE service_sessions
                 SET state = ?2, finished_at = ?3, exit_code = ?4,
                     summary = ?5, updated_at = ?3
                 WHERE id = ?1",
                params![session_id, final_state_raw, &ts, exit_code, detail],
            )?;
            match disposition {
                FailureDisposition::Retained => {
                    tx.execute(
                        "UPDATE recovery_chains
                         SET next_restart_at = NULL, updated_at = ?2
                         WHERE id = ?1",
                        params![recovery_chain_id, &ts],
                    )?;
                }
                FailureDisposition::RestartScheduled {
                    restart_budget_used,
                    next_restart_attempt,
                    next_restart_at,
                    ..
                } => {
                    tx.execute(
                        "UPDATE recovery_chains
                         SET state = 'waiting_restart', restart_attempt = ?2,
                             restart_budget_used = ?3, next_restart_at = ?4,
                             updated_at = ?5
                         WHERE id = ?1",
                        params![
                            recovery_chain_id,
                            *next_restart_attempt as i64,
                            *restart_budget_used as i64,
                            format_ts(*next_restart_at),
                            &ts
                        ],
                    )?;
                }
                FailureDisposition::Exhausted {
                    restart_budget_used,
                } => {
                    tx.execute(
                        "UPDATE recovery_chains
                         SET state = 'restart_failed', restart_budget_used = ?2,
                             next_restart_at = NULL, updated_at = ?3
                         WHERE id = ?1",
                        params![recovery_chain_id, *restart_budget_used as i64, &ts],
                    )?;
                }
            }
            let (kind, message) = if failure_state == ServiceState::StartFailed {
                ("service_start_failed", "Service failed to start")
            } else {
                ("service_crashed", "Service crashed")
            };
            let outcome = match disposition {
                FailureDisposition::Retained => "retained",
                FailureDisposition::RestartScheduled { .. } => "restart_scheduled",
                FailureDisposition::Exhausted { .. } => "exhausted",
            };
            insert_activity_tx(
                tx,
                "service",
                &self.service_id,
                kind,
                message,
                Some(&json!({
                    "sessionId": session_id,
                    "recoveryChainId": recovery_chain_id,
                    "restartAttempt": restart_attempt,
                    "failureState": service_state_str(failure_state),
                    "finalState": final_state_raw,
                    "exitCode": exit_code,
                    "outcome": outcome,
                    "detail": detail
                })),
                &ts,
            )?;
            match disposition {
                FailureDisposition::RestartScheduled {
                    backoff_seconds,
                    next_restart_attempt,
                    restart_budget_used,
                    next_restart_at,
                } => {
                    insert_activity_tx(
                        tx,
                        "service",
                        &self.service_id,
                        "service_restart_scheduled",
                        "Service restart scheduled",
                        Some(&json!({
                            "sessionId": session_id,
                            "recoveryChainId": recovery_chain_id,
                            "backoffSeconds": backoff_seconds,
                            "nextRestartAttempt": next_restart_attempt,
                            "restartBudgetUsed": restart_budget_used,
                            "nextRestartAt": format_ts(*next_restart_at)
                        })),
                        &ts,
                    )?;
                }
                FailureDisposition::Exhausted {
                    restart_budget_used,
                } => {
                    insert_activity_tx(
                        tx,
                        "service",
                        &self.service_id,
                        "service_restart_failed",
                        "Service restart budget exhausted",
                        Some(&json!({
                            "sessionId": session_id,
                            "recoveryChainId": recovery_chain_id,
                            "restartBudgetUsed": restart_budget_used
                        })),
                        &ts,
                    )?;
                }
                FailureDisposition::Retained => {}
            }
            Ok(())
        });
        if let Err(error) = result {
            tracing::error!(%error, session_id, "failed to persist service failure");
        }
        self.cleanup_run(session_id);
    }

    pub(super) fn handle_notification(&self, notice: RecoveryNotification) {
        let target = load_service_target(&self.ctx.db, &self.registration_id)
            .ok()
            .flatten();
        let display_name = target
            .as_ref()
            .map(|target| target.display_name.clone())
            .unwrap_or_else(|| self.registration_id.clone());
        let (title, message) = match notice.kind {
            RecoveryNotificationKind::FailureRetained => (
                "Service failed".to_string(),
                format!(
                    "{display_name} stopped unexpectedly ({})",
                    service_state_str(notice.failure_state)
                ),
            ),
            RecoveryNotificationKind::RecoveryCycleStarted => (
                "Service recovery started".to_string(),
                format!("{display_name} failed and will restart"),
            ),
            RecoveryNotificationKind::RecoveryExhausted => (
                "Service restart failed".to_string(),
                format!("{display_name} exhausted its restart budget"),
            ),
            RecoveryNotificationKind::MergedFirstAndFinal => (
                "Service restart failed".to_string(),
                format!("{display_name} failed and no automatic restarts are allowed"),
            ),
        };
        let request = ServiceNotificationRequest {
            service_id: self.service_id.clone(),
            registration_id: self.registration_id.clone(),
            display_name,
            kind: notice.kind,
            session_id: notice.session_id,
            recovery_chain_id: notice.recovery_chain_id,
            restart_attempt: notice.restart_attempt,
            restart_budget_used: notice.restart_budget_used,
            max_restarts: notice.max_restarts,
            failure_state: notice.failure_state,
            exit_code: notice.exit_code,
            backoff_seconds: notice.backoff_seconds,
            title,
            message,
            created_at: notice.at,
        };
        self.ctx.emit_notification(request);
    }
}
