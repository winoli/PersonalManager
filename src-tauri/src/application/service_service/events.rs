//! Service supervisor host wiring: session start persistence, manifest/context
//! launch preparation and supervisor event projection.

use std::fs;
use std::path::PathBuf;

use rusqlite::params;
use serde_json::json;
use uuid::Uuid;

use crate::application::request_repository::insert_activity_tx;
use crate::application::task_service::scrub_and_remove_run_directory;
use crate::infrastructure::db::DbError;
use crate::protocol::context_builder::{
    build_environment, build_service_context, ContextBase, ContextPaths, ServiceInput,
};
use crate::protocol::event_parser::{EventContext, ProtocolVersion, ScriptKind};
use crate::protocol::manifest_loader::prepare_manifest;
use crate::protocol::path_resolver::{
    resolve_executable, resolve_working_directory, WindowsPathEnv,
};
use crate::runtime::service_supervisor::{
    ServiceLaunchSpec, ServiceRunRequest, ServiceSupervisorEvent, ServiceSupervisorHost,
};

use super::session::{FailedPersist, ServiceHost};
use super::types::{
    format_ts, load_service_target, service_trigger_input, stop_mode_str,
};
impl ServiceSupervisorHost for ServiceHost {
    fn persist_session_start(&self, request: &ServiceRunRequest) -> Result<(), String> {
        #[cfg(test)]
        {
            let hook = self
                .ctx
                .persist_hook
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            if let Some(hook) = hook {
                hook(request);
            }
        }
        let target = load_service_target(&self.ctx.db, &self.registration_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "service target is missing".to_string())?;
        if !target.is_runnable() {
            return Err("service target is no longer runnable".to_string());
        }
        let ts = format_ts(request.started_at);
        let log_path = self
            .ctx
            .data_dir
            .join("logs")
            .join("services")
            .join(&request.session_id)
            .join("run.log")
            .to_string_lossy()
            .into_owned();
        let session_id = request.session_id.clone();
        let chain_id = request.recovery_chain_id.clone();
        let trigger_raw = request.trigger.as_str();
        let caller_id = request.trigger.caller_id().map(str::to_owned);
        let create_chain = request.create_chain;
        let attempt = request.restart_attempt as i64;
        let budget = request.restart_budget_used as i64;
        self.ctx
            .db
            .with_write_txn(|tx| {
                if create_chain {
                    tx.execute(
                        "INSERT INTO recovery_chains
                             (id, service_id, restart_attempt, restart_budget_used,
                              next_restart_at, state, created_at, updated_at)
                         VALUES (?1, ?2, ?3, ?4, NULL, 'active', ?5, ?5)",
                        params![&chain_id, &target.service_id, attempt, budget, &ts],
                    )?;
                } else {
                    let changed = tx.execute(
                        "UPDATE recovery_chains
                         SET restart_attempt = ?2, restart_budget_used = ?3,
                             next_restart_at = NULL, state = 'active', updated_at = ?4
                         WHERE id = ?1 AND service_id = ?5",
                        params![&chain_id, attempt, budget, &ts, &target.service_id],
                    )?;
                    if changed != 1 {
                        return Err(DbError::Msg(
                            "recovery chain missing while starting service session".into(),
                        ));
                    }
                }
                tx.execute(
                    "INSERT INTO service_sessions
                         (id, service_id, recovery_chain_id, trigger_type, caller_id,
                          state, pid, started_at, ready_at, finished_at, exit_code,
                          ready_addresses_json, log_path, summary, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, 'starting', NULL, ?6, NULL, NULL,
                             NULL, NULL, ?7, NULL, ?6, ?6)",
                    params![
                        &session_id,
                        &target.service_id,
                        &chain_id,
                        trigger_raw,
                        caller_id.as_deref(),
                        &ts,
                        &log_path
                    ],
                )?;
                let (kind, message) = if request.restart_attempt == 0 {
                    ("service_starting", "Service starting")
                } else {
                    ("service_restarting", "Service restarting")
                };
                insert_activity_tx(
                    tx,
                    "service",
                    &target.service_id,
                    kind,
                    message,
                    Some(&json!({
                        "sessionId": session_id,
                        "recoveryChainId": chain_id,
                        "restartAttempt": request.restart_attempt,
                        "trigger": trigger_raw
                    })),
                    &ts,
                )?;
                Ok(())
            })
            .map_err(|error| error.to_string())
    }

    fn build_launch(&self, request: &ServiceRunRequest) -> Result<ServiceLaunchSpec, String> {
        let target = load_service_target(&self.ctx.db, &self.registration_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "service target is missing".to_string())?;
        if !target.is_runnable() {
            return Err("service target is no longer runnable".to_string());
        }
        let package_dir = PathBuf::from(&target.package_path);
        // Every launch re-reads and fully validates the current manifest
        // (doc/02 §9.2 step 1).
        let prepared = prepare_manifest(&package_dir, &self.ctx.host)
            .map_err(|error| format!("manifest validation failed: {}", error.message))?;
        if prepared.manifest.kind != ScriptKind::Service {
            return Err("manifest kind is no longer service".to_string());
        }
        let entry = prepared
            .manifest
            .entry
            .as_ref()
            .ok_or_else(|| "manifest has no service entry".to_string())?;
        let resolved_executable = resolve_executable(
            &package_dir,
            &entry.executable,
            &WindowsPathEnv::from_current_process(),
        )
        .map_err(|error| error.message)?;
        let working_dir = resolve_working_directory(&package_dir, &entry.working_directory)
            .map_err(|error| error.message)?;
        let registration_uuid = Uuid::parse_str(&self.registration_id)
            .map_err(|error| format!("invalid registration id: {error}"))?;
        let session_uuid = Uuid::parse_str(&request.session_id)
            .map_err(|error| format!("invalid session id: {error}"))?;
        let chain_uuid = Uuid::parse_str(&request.recovery_chain_id)
            .map_err(|error| format!("invalid recovery chain id: {error}"))?;
        let run_dir = self.ctx.data_dir.join("runs").join(&request.session_id);
        let log_dir = self
            .ctx
            .data_dir
            .join("logs")
            .join("services")
            .join(&request.session_id);
        fs::create_dir_all(&run_dir)
            .map_err(|error| format!("cannot create service run directory: {error}"))?;
        fs::create_dir_all(&log_dir)
            .map_err(|error| format!("cannot create service log directory: {error}"))?;
        let log_file = log_dir.join("run.log");
        let context_file = run_dir.join("context.json");
        let cancel_file = run_dir.join("cancel.requested");
        let grace = u32::try_from(target.policy.stop_grace_seconds).unwrap_or(10);
        let mut base = ContextBase::new(
            env!("CARGO_PKG_VERSION"),
            registration_uuid,
            session_uuid,
            request.started_at,
            "zh-CN",
            "UTC",
            ContextPaths::new(
                package_dir.to_string_lossy().into_owned(),
                run_dir.to_string_lossy().into_owned(),
                log_dir.to_string_lossy().into_owned(),
                cancel_file.to_string_lossy().into_owned(),
            ),
            grace,
        );
        if let Some(gateway) = &self.ctx.ai_gateway {
            let manifest_allows = prepared.manifest.kind != ScriptKind::Plugin
                || (prepared.manifest.has_permission("ai.gateway")
                    && prepared.negotiated.core.at_least(ProtocolVersion::new(1, 2)));
            if let Some(prepared_gateway) = gateway.prepare_run_gateway(
                &self.registration_id,
                &request.session_id,
                manifest_allows,
            ) {
                base = base.with_ai_gateway(prepared_gateway.context);
            }
        }
        let trigger = service_trigger_input(&request.trigger);
        let context = match build_service_context(
            &prepared.manifest,
            &prepared.negotiated,
            &base,
            &ServiceInput::new(chain_uuid, request.restart_attempt),
            &trigger,
        ) {
            Ok(context) => context,
            Err(error) => {
                if let Some(gateway) = &self.ctx.ai_gateway {
                    gateway.revoke_run(&request.session_id);
                }
                return Err(error.message);
            }
        };
        let context_json = match serde_json::to_string_pretty(&context) {
            Ok(json) => json,
            Err(error) => {
                if let Some(gateway) = &self.ctx.ai_gateway {
                    gateway.revoke_run(&request.session_id);
                }
                return Err(error.to_string());
            }
        };
        if let Err(error) = fs::write(&context_file, context_json.as_bytes()) {
            let _ = scrub_and_remove_run_directory(&run_dir);
            if let Some(gateway) = &self.ctx.ai_gateway {
                gateway.revoke_run(&request.session_id);
            }
            return Err(format!("cannot write service context: {error}"));
        }
        let environment = build_environment(
            &prepared.manifest,
            &prepared.negotiated,
            &base,
            &context_file.to_string_lossy(),
        );
        Ok(ServiceLaunchSpec {
            session_id: request.session_id.clone(),
            executable: resolved_executable,
            args: entry.args.clone(),
            working_dir,
            environment,
            stop_grace_seconds: target.policy.stop_grace_seconds,
            log_file,
            parser_context: EventContext::new(prepared.negotiated.core, ScriptKind::Service),
        })
    }

    fn on_event(&self, event: ServiceSupervisorEvent) {
        #[cfg(test)]
        {
            let hook = self
                .ctx
                .event_hook
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            if let Some(hook) = hook {
                hook(&event);
            }
        }
        match event {
            ServiceSupervisorEvent::ProcessStarted { session_id, pid } => {
                let ts = format_ts(self.ctx.clock.now());
                let result = self.ctx.db.with_write_txn(|tx| {
                    tx.execute(
                        "UPDATE service_sessions SET pid = ?2, updated_at = ?3 WHERE id = ?1",
                        params![&session_id, pid as i64, &ts],
                    )?;
                    Ok(())
                });
                if let Err(error) = result {
                    tracing::error!(%error, session_id, "failed to persist service pid");
                }
            }
            ServiceSupervisorEvent::Ready {
                session_id,
                recovery_chain_id,
                restart_attempt,
                ready,
                first_time,
                at,
            } => self.handle_ready(
                &session_id,
                &recovery_chain_id,
                restart_attempt,
                &ready,
                first_time,
                at,
            ),
            ServiceSupervisorEvent::ReadyTimeout {
                session_id,
                recovery_chain_id,
                at,
            } => {
                let ts = format_ts(at);
                let result = self.ctx.db.with_write_txn(|tx| {
                    tx.execute(
                        "UPDATE service_sessions
                         SET state = 'running_not_ready', updated_at = ?2
                         WHERE id = ?1",
                        params![&session_id, &ts],
                    )?;
                    insert_activity_tx(
                        tx,
                        "service",
                        &self.service_id,
                        "service_ready_timeout",
                        "Service ready timeout",
                        Some(&json!({
                            "sessionId": session_id,
                            "recoveryChainId": recovery_chain_id
                        })),
                        &ts,
                    )?;
                    Ok(())
                });
                if let Err(error) = result {
                    tracing::error!(%error, session_id, "failed to persist service ready timeout");
                }
            }
            ServiceSupervisorEvent::Stopping {
                session_id,
                recovery_chain_id,
                reason,
                at,
            } => {
                let ts = format_ts(at);
                let result = self.ctx.db.with_write_txn(|tx| {
                    tx.execute(
                        "UPDATE service_sessions
                         SET state = 'stopping', updated_at = ?2
                         WHERE id = ?1",
                        params![&session_id, &ts],
                    )?;
                    insert_activity_tx(
                        tx,
                        "service",
                        &self.service_id,
                        "service_stopping",
                        "Service stopping",
                        Some(&json!({
                            "sessionId": session_id,
                            "recoveryChainId": recovery_chain_id,
                            "reason": reason.as_str()
                        })),
                        &ts,
                    )?;
                    Ok(())
                });
                if let Err(error) = result {
                    tracing::error!(%error, session_id, "failed to persist service stopping");
                }
            }
            ServiceSupervisorEvent::Stopped {
                session_id,
                recovery_chain_id,
                exit_code,
                stop_mode,
                detail,
                at,
                recovery_cancelled,
            } => {
                if let Some(gateway) = &self.ctx.ai_gateway {
                    gateway.revoke_run(&session_id);
                }
                let ts = format_ts(at);
                let stop_mode_raw = stop_mode.map(stop_mode_str);
                let result = self.ctx.db.with_write_txn(|tx| {
                    if recovery_cancelled {
                        tx.execute(
                            "UPDATE service_sessions
                             SET state = 'stopped',
                                 finished_at = COALESCE(finished_at, ?2),
                                 exit_code = COALESCE(?3, exit_code),
                                 summary = COALESCE(?4, summary),
                                 updated_at = ?2
                             WHERE id = ?1",
                            params![&session_id, &ts, exit_code, detail.as_deref()],
                        )?;
                        tx.execute(
                            "UPDATE recovery_chains
                             SET state = 'cancelled', next_restart_at = NULL,
                                 updated_at = ?2
                             WHERE id = ?1",
                            params![&recovery_chain_id, &ts],
                        )?;
                        insert_activity_tx(
                            tx,
                            "service",
                            &self.service_id,
                            "service_recovery_cancelled",
                            "Service recovery cancelled",
                            Some(&json!({
                                "sessionId": session_id,
                                "recoveryChainId": recovery_chain_id
                            })),
                            &ts,
                        )?;
                    } else {
                        tx.execute(
                            "UPDATE service_sessions
                             SET state = 'stopped', finished_at = ?2, exit_code = ?3,
                                 summary = COALESCE(?4, summary), updated_at = ?2
                             WHERE id = ?1",
                            params![&session_id, &ts, exit_code, detail.as_deref()],
                        )?;
                        insert_activity_tx(
                            tx,
                            "service",
                            &self.service_id,
                            "service_stopped",
                            "Service stopped",
                            Some(&json!({
                                "sessionId": session_id,
                                "recoveryChainId": recovery_chain_id,
                                "exitCode": exit_code,
                                "stopMode": stop_mode_raw
                            })),
                            &ts,
                        )?;
                    }
                    Ok(())
                });
                if let Err(error) = result {
                    tracing::error!(%error, session_id, "failed to persist service stopped");
                }
                self.cleanup_run(&session_id);
            }
            ServiceSupervisorEvent::ProcessFailed {
                session_id,
                recovery_chain_id,
                restart_attempt,
                failure_state,
                final_state,
                disposition,
                exit_code,
                detail,
                at,
            } => {
                if let Some(gateway) = &self.ctx.ai_gateway {
                    gateway.revoke_run(&session_id);
                }
                self.handle_failed(FailedPersist {
                    session_id: &session_id,
                    recovery_chain_id: &recovery_chain_id,
                    restart_attempt,
                    failure_state,
                    final_state,
                    disposition: &disposition,
                    exit_code,
                    detail: detail.as_deref(),
                    at,
                })
            }
            ServiceSupervisorEvent::StableReset {
                session_id,
                recovery_chain_id,
                previous_budget_used,
                restart_budget_used,
                at,
            } => {
                let ts = format_ts(at);
                let result = self.ctx.db.with_write_txn(|tx| {
                    tx.execute(
                        "UPDATE recovery_chains
                         SET restart_budget_used = 0, updated_at = ?2
                         WHERE id = ?1",
                        params![&recovery_chain_id, &ts],
                    )?;
                    insert_activity_tx(
                        tx,
                        "service",
                        &self.service_id,
                        "service_stable_reset",
                        "Service stable window elapsed",
                        Some(&json!({
                            "sessionId": session_id,
                            "recoveryChainId": recovery_chain_id,
                            "previousBudgetUsed": previous_budget_used,
                            "restartBudgetUsed": restart_budget_used
                        })),
                        &ts,
                    )?;
                    Ok(())
                });
                if let Err(error) = result {
                    tracing::error!(%error, "failed to persist service stable reset");
                }
            }
            ServiceSupervisorEvent::Notification(notice) => self.handle_notification(notice),
        }
    }
}
