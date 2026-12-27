//! Service lifecycle use cases: manual start/stop/restart, session and
//! recovery-chain persistence, Activity/revision projection and recovery
//! notification requests (doc/01 §6.3/§8.4, doc/02 §11/§15, doc/03 §17/§19).
#![allow(dead_code)]

use crate::application::ai_gateway::AiGateway;
use crate::application::registration_service::ServicePolicy;
use crate::application::request_repository::insert_activity_tx;
use crate::application::task_service::scrub_and_remove_run_directory;
use crate::domain::service_state::ServiceState;
use crate::infrastructure::db::{Database, DbError};
use crate::protocol::context_builder::{
    build_environment, build_service_context, ContextBase, ContextPaths, ExternalCaller,
    ServiceInput, TriggerInput,
};
use crate::protocol::event_parser::{EventContext, ProtocolVersion, ScriptKind};
use crate::protocol::manifest_loader::{prepare_manifest, HostSupport};
use crate::protocol::path_resolver::{
    resolve_executable, resolve_working_directory, WindowsPathEnv,
};
use crate::runtime::service_supervisor::{
    FailureDisposition, ProcessServiceFactory, RecoveryNotification, RecoveryNotificationKind,
    ServiceClock, ServiceLaunchSpec, ServiceProcessFactory, ServiceRunRequest, ServiceSnapshot,
    ServiceSupervisor, ServiceSupervisorEvent, ServiceSupervisorHost, ServiceTrigger,
    SupervisorPolicy, SystemServiceClock, RESTART_ACCEPTED_PENDING_CODE,
};
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceErrorCode {
    InvalidArgument,
    TargetNotFound,
    TargetUnavailable,
    Conflict,
    RestartAcceptedPendingConfirmation,
    Storage,
    Internal,
}

impl ServiceErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidArgument => "invalid_argument",
            Self::TargetNotFound => "target_not_found",
            Self::TargetUnavailable => "target_unavailable",
            Self::Conflict => "conflict",
            Self::RestartAcceptedPendingConfirmation => RESTART_ACCEPTED_PENDING_CODE,
            Self::Storage => "storage",
            Self::Internal => "internal",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceError {
    pub code: ServiceErrorCode,
    pub message: String,
}

impl ServiceError {
    pub fn new(code: ServiceErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(ServiceErrorCode::InvalidArgument, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ServiceErrorCode::TargetNotFound, message)
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(ServiceErrorCode::TargetUnavailable, message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(ServiceErrorCode::Conflict, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ServiceErrorCode::Internal, message)
    }
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for ServiceError {}

impl From<DbError> for ServiceError {
    fn from(error: DbError) -> Self {
        Self::new(ServiceErrorCode::Storage, error.to_string())
    }
}

fn map_supervisor_error(message: String) -> ServiceError {
    if message.starts_with(RESTART_ACCEPTED_PENDING_CODE) {
        return ServiceError::new(
            ServiceErrorCode::RestartAcceptedPendingConfirmation,
            message,
        );
    }
    if message.contains("already running")
        || message.contains("waiting to restart")
        || message.contains("restart already pending")
        || message.contains("cannot enter stopping")
    {
        ServiceError::conflict(message)
    } else {
        ServiceError::internal(message)
    }
}

// ---------------------------------------------------------------------------
// Service definition target
// ---------------------------------------------------------------------------

struct ServiceTarget {
    service_id: String,
    registration_id: String,
    display_name: String,
    package_path: String,
    auto_start: bool,
    available: bool,
    trusted: bool,
    removed_at: Option<String>,
    policy: ServicePolicy,
}

impl ServiceTarget {
    fn is_runnable(&self) -> bool {
        self.available && self.trusted && self.removed_at.is_none()
    }
}

fn load_service_target(
    db: &Database,
    registration_id: &str,
) -> Result<Option<ServiceTarget>, DbError> {
    let rows = db.read_json(
        "SELECT d.id AS service_id, d.registration_id AS registration_id,
                d.display_name AS display_name, r.path AS package_path,
                r.auto_start AS auto_start, r.available AS available,
                r.trusted AS trusted, r.removed_at AS removed_at,
                d.ready_timeout_seconds AS ready_timeout_seconds,
                d.max_restarts AS max_restarts,
                d.auto_restart_enabled AS auto_restart_enabled,
                d.restart_backoff_seconds_json AS restart_backoff_seconds_json,
                d.stable_reset_seconds AS stable_reset_seconds,
                d.stop_grace_seconds AS stop_grace_seconds
         FROM service_definitions d
         JOIN registered_scripts r ON r.id = d.registration_id
         WHERE d.registration_id = ?1 AND r.kind = 'service'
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
            .ok_or_else(|| DbError::Msg(format!("service target.{key} missing")))
    };
    let int = |key: &str| -> Result<i64, DbError> {
        row.get(key)
            .and_then(Value::as_i64)
            .ok_or_else(|| DbError::Msg(format!("service target.{key} missing")))
    };
    let flag = |key: &str| -> Result<bool, DbError> { Ok(int(key)? != 0) };
    let backoff_raw = text("restart_backoff_seconds_json")?;
    let restart_backoff_seconds: Vec<u64> = serde_json::from_str(&backoff_raw)
        .map_err(|error| DbError::Msg(format!("bad restartBackoffSeconds JSON: {error}")))?;
    let policy = ServicePolicy {
        auto_start: flag("auto_start")?,
        ready_timeout_seconds: u64::try_from(int("ready_timeout_seconds")?)
            .map_err(|_| DbError::Msg("bad ready_timeout_seconds".into()))?,
        max_restarts: u32::try_from(int("max_restarts")?)
            .map_err(|_| DbError::Msg("bad max_restarts".into()))?,
        restart_backoff_seconds,
        auto_restart_enabled: flag("auto_restart_enabled")?,
        stable_reset_seconds: u64::try_from(int("stable_reset_seconds")?)
            .map_err(|_| DbError::Msg("bad stable_reset_seconds".into()))?,
        stop_grace_seconds: u64::try_from(int("stop_grace_seconds")?)
            .map_err(|_| DbError::Msg("bad stop_grace_seconds".into()))?,
    };
    Ok(Some(ServiceTarget {
        service_id: text("service_id")?,
        registration_id: text("registration_id")?,
        display_name: text("display_name")?,
        package_path: text("package_path")?,
        auto_start: flag("auto_start")?,
        available: flag("available")?,
        trusted: flag("trusted")?,
        removed_at: row
            .get("removed_at")
            .and_then(Value::as_str)
            .map(str::to_owned),
        policy,
    }))
}

fn supervisor_policy(policy: &ServicePolicy) -> SupervisorPolicy {
    SupervisorPolicy {
        ready_timeout_seconds: policy.ready_timeout_seconds,
        max_restarts: policy.max_restarts,
        backoff_seconds: policy.restart_backoff_seconds.clone(),
        auto_restart_enabled: policy.auto_restart_enabled,
        stable_reset_seconds: policy.stable_reset_seconds,
        stop_grace_seconds: policy.stop_grace_seconds,
    }
}

fn format_ts(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn service_state_str(state: ServiceState) -> &'static str {
    match state {
        ServiceState::Stopped => "stopped",
        ServiceState::Starting => "starting",
        ServiceState::Ready => "ready",
        ServiceState::RunningNotReady => "running_not_ready",
        ServiceState::StartFailed => "start_failed",
        ServiceState::Crashed => "crashed",
        ServiceState::WaitingRestart => "waiting_restart",
        ServiceState::Stopping => "stopping",
        ServiceState::RestartFailed => "restart_failed",
    }
}

fn stop_mode_str(mode: process_supervisor::StopMode) -> &'static str {
    match mode {
        process_supervisor::StopMode::Natural => "natural",
        process_supervisor::StopMode::Graceful => "graceful",
        process_supervisor::StopMode::Terminated => "terminated",
    }
}

use crate::runtime::process_supervisor;

fn service_trigger_input(trigger: &ServiceTrigger) -> TriggerInput {
    match trigger {
        ServiceTrigger::Manual => TriggerInput::Manual,
        ServiceTrigger::AutoStart => TriggerInput::AutoStart,
        ServiceTrigger::Restart => TriggerInput::Restart,
        ServiceTrigger::Api {
            caller_id,
            caller_name,
        } => TriggerInput::Api {
            caller: ExternalCaller::new(caller_id.clone(), caller_name.clone()),
        },
        ServiceTrigger::Mcp {
            caller_id,
            caller_name,
        } => TriggerInput::Mcp {
            caller: ExternalCaller::new(caller_id.clone(), caller_name.clone()),
        },
        ServiceTrigger::Plugin {
            plugin_id,
            plugin_name,
        } => TriggerInput::Plugin {
            plugin_id: plugin_id.clone(),
            plugin_name: plugin_name.clone(),
        },
    }
}

// ---------------------------------------------------------------------------
// Notification request (dispatcher/windows adapter lands in Task 3.2)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceNotificationRequest {
    pub service_id: String,
    pub registration_id: String,
    pub display_name: String,
    pub kind: RecoveryNotificationKind,
    pub session_id: String,
    pub recovery_chain_id: String,
    pub restart_attempt: u32,
    pub restart_budget_used: u32,
    pub max_restarts: u32,
    pub failure_state: ServiceState,
    pub exit_code: Option<i64>,
    pub backoff_seconds: Option<u64>,
    pub title: String,
    pub message: String,
    pub created_at: DateTime<Utc>,
}

pub type ServiceNotificationListener = Arc<dyn Fn(&ServiceNotificationRequest) + Send + Sync>;
pub type ServiceEventHook = Arc<dyn Fn(&ServiceSupervisorEvent) + Send + Sync>;
pub type ServicePersistHook = Arc<dyn Fn(&ServiceRunRequest) + Send + Sync>;

// ---------------------------------------------------------------------------
// Components / host wiring
// ---------------------------------------------------------------------------

pub struct ServiceComponents {
    pub host: HostSupport,
    pub clock: Arc<dyn ServiceClock>,
    pub factory: Arc<dyn ServiceProcessFactory>,
    /// Optional local AI gateway used to inject run-scoped `PM_AI_TOKEN`
    /// environment variables and revoke them when the service process exits.
    pub ai_gateway: Option<AiGateway>,
    #[cfg(test)]
    pub wait_budget: Option<StdDuration>,
}

impl ServiceComponents {
    pub fn new() -> Self {
        Self {
            host: HostSupport::v1_3_default(),
            clock: Arc::new(SystemServiceClock),
            factory: Arc::new(ProcessServiceFactory),
            ai_gateway: None,
            #[cfg(test)]
            wait_budget: None,
        }
    }

    pub fn with_host(mut self, host: HostSupport) -> Self {
        self.host = host;
        self
    }

    pub fn with_clock(mut self, clock: Arc<dyn ServiceClock>) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_factory(mut self, factory: Arc<dyn ServiceProcessFactory>) -> Self {
        self.factory = factory;
        self
    }

    pub fn with_ai_gateway(mut self, gateway: AiGateway) -> Self {
        self.ai_gateway = Some(gateway);
        self
    }

    #[cfg(test)]
    pub fn with_wait_budget(mut self, wait_budget: StdDuration) -> Self {
        self.wait_budget = Some(wait_budget);
        self
    }
}

impl Default for ServiceComponents {
    fn default() -> Self {
        Self::new()
    }
}

struct ServiceHostContext {
    db: Arc<Database>,
    data_dir: PathBuf,
    host: HostSupport,
    clock: Arc<dyn ServiceClock>,
    factory: Arc<dyn ServiceProcessFactory>,
    ai_gateway: Option<AiGateway>,
    wait_budget: Option<StdDuration>,
    event_hook: Mutex<Option<ServiceEventHook>>,
    persist_hook: Mutex<Option<ServicePersistHook>>,
    listeners: Mutex<Vec<(u64, ServiceNotificationListener)>>,
    next_listener_id: AtomicU64,
}

impl ServiceHostContext {
    fn emit_notification(&self, request: ServiceNotificationRequest) {
        let listeners = self
            .listeners
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .map(|(_, listener)| listener.clone())
            .collect::<Vec<_>>();
        for listener in listeners {
            listener(&request);
        }
    }
}

struct FailedPersist<'a> {
    session_id: &'a str,
    recovery_chain_id: &'a str,
    restart_attempt: u32,
    failure_state: ServiceState,
    final_state: ServiceState,
    disposition: &'a FailureDisposition,
    exit_code: Option<i64>,
    detail: Option<&'a str>,
    at: DateTime<Utc>,
}

struct ServiceHost {
    ctx: Arc<ServiceHostContext>,
    registration_id: String,
    service_id: String,
}

impl ServiceHost {
    fn cleanup_run(&self, session_id: &str) {
        let run_dir = self.ctx.data_dir.join("runs").join(session_id);
        if let Err(error) = scrub_and_remove_run_directory(&run_dir) {
            tracing::warn!(%error, session_id, "failed to scrub service run context");
        }
    }

    fn handle_ready(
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

    fn handle_failed(&self, info: FailedPersist<'_>) {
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

    fn handle_notification(&self, notice: RecoveryNotification) {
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

struct ServiceServiceInner {
    ctx: Arc<ServiceHostContext>,
    supervisors: Mutex<HashMap<String, Arc<ServiceSupervisor>>>,
    shutting_down: AtomicBool,
}

#[derive(Clone)]
pub struct ServiceService {
    inner: Arc<ServiceServiceInner>,
}

impl ServiceService {
    pub fn new(
        db: Arc<Database>,
        data_dir: impl Into<PathBuf>,
        components: ServiceComponents,
    ) -> Self {
        #[cfg(test)]
        let wait_budget = components.wait_budget;
        #[cfg(not(test))]
        let wait_budget: Option<StdDuration> = None;
        let ctx = Arc::new(ServiceHostContext {
            db,
            data_dir: data_dir.into(),
            host: components.host,
            clock: components.clock,
            factory: components.factory,
            ai_gateway: components.ai_gateway,
            wait_budget,
            event_hook: Mutex::new(None),
            persist_hook: Mutex::new(None),
            listeners: Mutex::new(Vec::new()),
            next_listener_id: AtomicU64::new(1),
        });
        Self {
            inner: Arc::new(ServiceServiceInner {
                ctx,
                supervisors: Mutex::new(HashMap::new()),
                shutting_down: AtomicBool::new(false),
            }),
        }
    }

    fn supervisor_for(&self, registration_id: &str, service_id: &str) -> Arc<ServiceSupervisor> {
        let mut map = self
            .inner
            .supervisors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(supervisor) = map.get(registration_id) {
            return supervisor.clone();
        }
        let host: Arc<dyn ServiceSupervisorHost> = Arc::new(ServiceHost {
            ctx: self.inner.ctx.clone(),
            registration_id: registration_id.to_string(),
            service_id: service_id.to_string(),
        });
        let supervisor = Arc::new(match self.inner.ctx.wait_budget {
            Some(wait_budget) => ServiceSupervisor::spawn_with_wait_budget(
                host,
                self.inner.ctx.factory.clone(),
                self.inner.ctx.clock.clone(),
                wait_budget,
            ),
            None => ServiceSupervisor::spawn(
                host,
                self.inner.ctx.factory.clone(),
                self.inner.ctx.clock.clone(),
            ),
        });
        map.insert(registration_id.to_string(), supervisor.clone());
        supervisor
    }

    fn existing_supervisor(&self, registration_id: &str) -> Option<Arc<ServiceSupervisor>> {
        self.inner
            .supervisors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(registration_id)
            .cloned()
    }

    fn require_target(&self, registration_id: &str) -> Result<ServiceTarget, ServiceError> {
        let target = load_service_target(&self.inner.ctx.db, registration_id)?
            .ok_or_else(|| ServiceError::not_found("service target not found"))?;
        if !target.is_runnable() {
            return Err(ServiceError::unavailable(
                "service target is not available or not trusted",
            ));
        }
        target
            .policy
            .validate()
            .map_err(ServiceError::invalid_argument)?;
        Ok(target)
    }

    pub fn begin_shutdown(&self) {
        self.inner.shutting_down.store(true, Ordering::SeqCst);
    }

    pub fn is_shutting_down(&self) -> bool {
        self.inner.shutting_down.load(Ordering::SeqCst)
    }

    /// Non-blocking cooperative stop request for every live supervisor
    /// (shutdown reason); does not wait for actor responses.
    pub fn request_shutdown_stop(&self) {
        let supervisors = self
            .inner
            .supervisors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for supervisor in supervisors {
            supervisor.request_stop(crate::runtime::process_supervisor::CancelReason::Shutdown);
        }
    }

    /// Out-of-band forced shutdown after the global deadline: asks every
    /// supervisor to terminate its owned process tree and clean up.
    pub fn force_shutdown(&self) {
        let supervisors = self
            .inner
            .supervisors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for supervisor in supervisors {
            supervisor.request_shutdown();
        }
    }

    pub fn start(
        &self,
        registration_id: &str,
        trigger: ServiceTrigger,
    ) -> Result<ServiceSnapshot, ServiceError> {
        if self.is_shutting_down() {
            return Err(ServiceError::conflict("application is shutting down"));
        }
        let target = self.require_target(registration_id)?;
        let supervisor = self.supervisor_for(registration_id, &target.service_id);
        supervisor
            .start(&supervisor_policy(&target.policy), trigger)
            .map_err(map_supervisor_error)
    }

    pub fn start_manual(&self, registration_id: &str) -> Result<ServiceSnapshot, ServiceError> {
        self.start(registration_id, ServiceTrigger::Manual)
    }

    pub fn stop(&self, registration_id: &str) -> Result<ServiceSnapshot, ServiceError> {
        let supervisor = self
            .existing_supervisor(registration_id)
            .ok_or_else(|| ServiceError::conflict("service is not running"))?;
        supervisor.stop().map_err(map_supervisor_error)
    }

    pub fn stop_with_reason(
        &self,
        registration_id: &str,
        reason: crate::runtime::process_supervisor::CancelReason,
    ) -> Result<ServiceSnapshot, ServiceError> {
        let supervisor = self
            .existing_supervisor(registration_id)
            .ok_or_else(|| ServiceError::conflict("service is not running"))?;
        supervisor
            .stop_with_reason(reason)
            .map_err(map_supervisor_error)
    }

    pub fn restart(&self, registration_id: &str) -> Result<ServiceSnapshot, ServiceError> {
        if self.is_shutting_down() {
            return Err(ServiceError::conflict("application is shutting down"));
        }
        let target = self.require_target(registration_id)?;
        let supervisor = self.supervisor_for(registration_id, &target.service_id);
        supervisor
            .restart(&supervisor_policy(&target.policy))
            .map_err(map_supervisor_error)
    }

    pub fn snapshot(&self, registration_id: &str) -> Result<Option<ServiceSnapshot>, ServiceError> {
        match self.existing_supervisor(registration_id) {
            Some(supervisor) => supervisor
                .snapshot()
                .map(Some)
                .map_err(map_supervisor_error),
            None => Ok(None),
        }
    }

    pub fn shutdown(&self) -> Result<(), ServiceError> {
        let supervisors = self
            .inner
            .supervisors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut first_error = None;
        for supervisor in supervisors {
            if let Err(error) = supervisor
                .stop_with_reason(crate::runtime::process_supervisor::CancelReason::Shutdown)
            {
                if first_error.is_none() {
                    first_error = Some(map_supervisor_error(error));
                }
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    pub fn add_notification_listener(&self, listener: ServiceNotificationListener) -> u64 {
        let id = self
            .inner
            .ctx
            .next_listener_id
            .fetch_add(1, Ordering::SeqCst);
        self.inner
            .ctx
            .listeners
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((id, listener));
        id
    }

    pub fn remove_notification_listener(&self, id: u64) {
        self.inner
            .ctx
            .listeners
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|(listener_id, _)| *listener_id != id);
    }

    pub fn database(&self) -> Arc<Database> {
        self.inner.ctx.db.clone()
    }

    #[cfg(test)]
    pub(crate) fn set_test_event_hook(&self, hook: ServiceEventHook) {
        *self
            .inner
            .ctx
            .event_hook
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(hook);
    }

    #[cfg(test)]
    pub(crate) fn set_test_persist_hook(&self, hook: ServicePersistHook) {
        *self
            .inner
            .ctx
            .persist_hook
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(hook);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::registration_service::{
        RegisterRequest, RegistrationService, ServicePolicy,
    };
    use crate::domain::service_state::ServiceState;
    use crate::infrastructure::db::ReadRow;
    use crate::protocol::event_parser::{EventKind, ServiceLink, ServiceReadyEvent};
    use crate::runtime::process_supervisor::test_support::{lock_process_tests, process_alive};
    use crate::runtime::process_supervisor::{CancelReason, StopMode, JOB_TERMINATED_EXIT_CODE};
    use crate::runtime::service_supervisor::{
        RecoveryNotificationKind, ServiceClock, ServiceLaunchSpec, ServiceProcessFactory,
        ServiceProcessHandle, ServiceProcessObserver, ServiceProcessOutcome,
    };
    use chrono::{DateTime, Duration, Utc};
    use serde_json::{json, Value};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::{Command as ProcessCommand, Stdio};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration as StdDuration, Instant};
    use uuid::Uuid;

    fn t0() -> DateTime<Utc> {
        "2026-01-01T00:00:00Z".parse().unwrap()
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

        fn advance_secs(&self, seconds: i64) {
            let mut guard = self.now.lock().unwrap();
            *guard += Duration::seconds(seconds);
        }
    }

    impl ServiceClock for TestClock {
        fn now(&self) -> DateTime<Utc> {
            *self.now.lock().unwrap()
        }
    }

    struct FakeProcessState {
        exited: bool,
        exit_code: i64,
        forced: bool,
        cancel_reasons: Vec<CancelReason>,
    }

    struct FakeProcessShared {
        spec: ServiceLaunchSpec,
        observer: ServiceProcessObserver,
        pid: u32,
        state: Mutex<FakeProcessState>,
        terminate_barrier: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
    }

    fn block_process_termination(
        process: &Arc<FakeProcessShared>,
    ) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        *process.terminate_barrier.lock().unwrap() = Some((entered_tx, release_rx));
        (entered_rx, release_tx)
    }

    struct FakeProcess {
        shared: Arc<FakeProcessShared>,
    }

    impl ServiceProcessHandle for FakeProcess {
        fn pid(&self) -> u32 {
            self.shared.pid
        }

        fn wait_for_exit(&mut self, _timeout: StdDuration) -> Result<Option<i64>, String> {
            let state = self.shared.state.lock().unwrap();
            if state.exited {
                Ok(Some(state.exit_code))
            } else {
                Ok(None)
            }
        }

        fn request_cancel(&mut self, reason: CancelReason) -> Result<(), String> {
            self.shared
                .state
                .lock()
                .unwrap()
                .cancel_reasons
                .push(reason);
            Ok(())
        }

        fn finish(&mut self) -> Result<ServiceProcessOutcome, String> {
            let barrier = self.shared.terminate_barrier.lock().unwrap().take();
            if let Some((entered, release)) = barrier {
                let _ = entered.send(());
                let _ = release.recv();
            }
            let mut state = self.shared.state.lock().unwrap();
            if !state.exited {
                state.exited = true;
                state.exit_code = 0;
                state.forced = true;
            }
            let stop_mode = if state.forced {
                Some(StopMode::Terminated)
            } else if !state.cancel_reasons.is_empty() {
                Some(StopMode::Graceful)
            } else {
                Some(StopMode::Natural)
            };
            Ok(ServiceProcessOutcome {
                exit_code: state.exit_code,
                stop_mode,
                logging_degraded: false,
                log_truncated: false,
            })
        }

        fn force_terminate(&mut self) -> Result<ServiceProcessOutcome, String> {
            let barrier = self.shared.terminate_barrier.lock().unwrap().take();
            if let Some((entered, release)) = barrier {
                let _ = entered.send(());
                let _ = release.recv();
            }
            let mut state = self.shared.state.lock().unwrap();
            if !state.exited {
                state.exited = true;
                state.exit_code = JOB_TERMINATED_EXIT_CODE as i64;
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

    struct FakeFactory {
        inner: Mutex<FakeFactoryInner>,
        next_pid: AtomicU32,
        launch_barrier: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
    }

    struct FakeFactoryInner {
        processes: Vec<Arc<FakeProcessShared>>,
        fail_launches: bool,
    }

    impl FakeFactory {
        fn new() -> Self {
            Self {
                inner: Mutex::new(FakeFactoryInner {
                    processes: Vec::new(),
                    fail_launches: false,
                }),
                next_pid: AtomicU32::new(4000),
                launch_barrier: Mutex::new(None),
            }
        }

        fn block_next_launch(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
            let (entered_tx, entered_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            *self.launch_barrier.lock().unwrap() = Some((entered_tx, release_rx));
            (entered_rx, release_tx)
        }

        fn launch_count(&self) -> usize {
            self.inner.lock().unwrap().processes.len()
        }

        fn set_fail_launches(&self, fail: bool) {
            self.inner.lock().unwrap().fail_launches = fail;
        }

        fn ids(&self) -> Vec<String> {
            self.inner
                .lock()
                .unwrap()
                .processes
                .iter()
                .map(|process| process.spec.session_id.clone())
                .collect()
        }

        fn process(&self, session_id: &str) -> Arc<FakeProcessShared> {
            self.inner
                .lock()
                .unwrap()
                .processes
                .iter()
                .find(|process| process.spec.session_id == session_id)
                .cloned()
                .unwrap_or_else(|| panic!("no fake process for session {session_id}"))
        }

        fn latest(&self) -> Arc<FakeProcessShared> {
            self.inner
                .lock()
                .unwrap()
                .processes
                .last()
                .cloned()
                .expect("no fake process launched")
        }

        fn emit_ready(&self, session_id: &str, url: &str) {
            self.emit_ready_event(
                session_id,
                ServiceReadyEvent {
                    url: url.to_string(),
                    message: Some("ready".to_string()),
                    links: vec![ServiceLink {
                        label: "Admin".to_string(),
                        url: format!("{url}/admin"),
                    }],
                },
            );
        }

        fn emit_ready_event(&self, session_id: &str, event: ServiceReadyEvent) {
            let process = self.process(session_id);
            (process.observer)(EventKind::ServiceReady(event));
        }

        fn emit_ready_for_latest(&self, url: &str) {
            let process = self.latest();
            (process.observer)(EventKind::ServiceReady(ServiceReadyEvent {
                url: url.to_string(),
                message: Some("ready".to_string()),
                links: Vec::new(),
            }));
        }

        fn exit(&self, session_id: &str, code: i64) {
            let process = self.process(session_id);
            let mut state = process.state.lock().unwrap();
            state.exited = true;
            state.exit_code = code;
        }

        fn alive(&self, session_id: &str) -> bool {
            !self.process(session_id).state.lock().unwrap().exited
        }

        fn cancel_reasons(&self, session_id: &str) -> Vec<CancelReason> {
            self.process(session_id)
                .state
                .lock()
                .unwrap()
                .cancel_reasons
                .clone()
        }
    }

    impl ServiceProcessFactory for FakeFactory {
        fn launch(
            &self,
            spec: ServiceLaunchSpec,
            observer: ServiceProcessObserver,
        ) -> Result<Box<dyn ServiceProcessHandle>, String> {
            let barrier = self.launch_barrier.lock().unwrap().take();
            if let Some((entered, release)) = barrier {
                let _ = entered.send(());
                let _ = release.recv();
            }
            let mut inner = self.inner.lock().unwrap();
            if inner.fail_launches {
                return Err("fake spawn failure".to_string());
            }
            let pid = self.next_pid.fetch_add(1, Ordering::SeqCst);
            let shared = Arc::new(FakeProcessShared {
                spec,
                observer,
                pid,
                state: Mutex::new(FakeProcessState {
                    exited: false,
                    exit_code: 0,
                    forced: false,
                    cancel_reasons: Vec::new(),
                }),
                terminate_barrier: Mutex::new(None),
            });
            inner.processes.push(shared.clone());
            Ok(Box::new(FakeProcess { shared }))
        }
    }

    struct TempEnv {
        root: PathBuf,
        data_dir: PathBuf,
        db: Arc<Database>,
    }

    impl TempEnv {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!("pm-service-{label}-{}", Uuid::new_v4()));
            let data_dir = root.join("data");
            fs::create_dir_all(&data_dir).unwrap();
            let db = Arc::new(Database::open_file(&data_dir.join("app.db")).unwrap());
            Self { root, data_dir, db }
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
        fn service(label: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("pm-service-pkg-{label}-{}", Uuid::new_v4()));
            fs::create_dir_all(&root).unwrap();
            let manifest = json!({
                "manifestVersion": 1,
                "protocolVersion": "1.0",
                "id": format!("pm.test.service.{label}"),
                "name": "Test Service",
                "version": "1.0.0",
                "kind": "service",
                "description": "fixture service",
                "entry": {
                    "executable": "./run.exe",
                    "args": ["--fixture"],
                    "workingDirectory": "."
                }
            });
            fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
            fs::write(root.join("run.exe"), b"").unwrap();
            Self { root }
        }

        fn service_fixture(label: &str, mode: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("pm-service-pkg-{label}-{}", Uuid::new_v4()));
            fs::create_dir_all(&root).unwrap();
            let exe = canon_plain(&std::env::current_exe().unwrap());
            let manifest = json!({
                "manifestVersion": 1,
                "protocolVersion": "1.0",
                "id": format!("pm.test.service.{label}"),
                "name": "Test Service",
                "version": "1.0.0",
                "kind": "service",
                "description": "real fixture service",
                "entry": {
                    "executable": exe.to_string_lossy(),
                    "args": fixture_child_args(),
                    "workingDirectory": "."
                }
            });
            fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
            fs::write(root.join("fixture_mode.txt"), mode).unwrap();
            Self { root }
        }
    }

    fn canon_plain(path: &Path) -> PathBuf {
        let text = fs::canonicalize(path)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let stripped = text.strip_prefix(r"\\?\").unwrap_or(&text);
        PathBuf::from(stripped)
    }

    fn fixture_child_args() -> Vec<String> {
        vec![
            "--exact".into(),
            "runtime::service_supervisor::tests::fixture_entry".into(),
            "--ignored".into(),
            "--nocapture".into(),
            "--test-threads=1".into(),
        ]
    }

    fn spawn_inert_fixture() -> std::process::Child {
        let mut command = ProcessCommand::new(canon_plain(&std::env::current_exe().unwrap()));
        command
            .args(fixture_child_args())
            .env("PM_SERVICE_FIXTURE", "inert")
            .env("PM_SERVICE_FIXTURE_LINGER_MS", "5000")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command.spawn().expect("spawn unrelated inert fixture")
    }

    impl Drop for TempPackage {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn base_policy() -> ServicePolicy {
        ServicePolicy {
            auto_start: false,
            ready_timeout_seconds: 60,
            max_restarts: 3,
            restart_backoff_seconds: vec![1, 2],
            auto_restart_enabled: false,
            stable_reset_seconds: 60,
            stop_grace_seconds: 5,
        }
    }

    fn policy_with(auto: bool, max_restarts: u32, backoff: &[u64]) -> ServicePolicy {
        ServicePolicy {
            auto_restart_enabled: auto,
            max_restarts,
            restart_backoff_seconds: backoff.to_vec(),
            ..base_policy()
        }
    }

    struct Harness {
        env: TempEnv,
        _pkg: TempPackage,
        registration_id: String,
        clock: Arc<TestClock>,
        factory: Arc<FakeFactory>,
        notifications: Arc<Mutex<Vec<ServiceNotificationRequest>>>,
        service: ServiceService,
    }

    impl Harness {
        fn new(label: &str, policy: ServicePolicy) -> Self {
            Self::with_components(label, policy, |components| components)
        }

        fn new_with_wait_budget(
            label: &str,
            policy: ServicePolicy,
            wait_budget: StdDuration,
        ) -> Self {
            Self::with_components(label, policy, move |components| {
                components.with_wait_budget(wait_budget)
            })
        }

        fn with_components(
            label: &str,
            policy: ServicePolicy,
            customize: impl FnOnce(ServiceComponents) -> ServiceComponents,
        ) -> Self {
            let env = TempEnv::new(label);
            let pkg = TempPackage::service(label);
            let record = RegistrationService::new(&env.db)
                .register(
                    RegisterRequest::new(&pkg.root)
                        .with_trust_confirmed(true)
                        .with_service_policy(policy),
                )
                .unwrap_or_else(|error| panic!("register {label}: {error}"));
            let clock = Arc::new(TestClock::new(t0()));
            let factory = Arc::new(FakeFactory::new());
            let components = customize(
                ServiceComponents::new()
                    .with_clock(clock.clone() as Arc<dyn ServiceClock>)
                    .with_factory(factory.clone() as Arc<dyn ServiceProcessFactory>),
            );
            let service = ServiceService::new(env.db.clone(), &env.data_dir, components);
            let notifications = Arc::new(Mutex::new(Vec::new()));
            let sink = notifications.clone();
            service.add_notification_listener(Arc::new(move |request| {
                sink.lock().unwrap().push(request.clone());
            }));
            Self {
                env,
                _pkg: pkg,
                registration_id: record.id,
                clock,
                factory,
                notifications,
                service,
            }
        }

        fn snapshot(&self) -> ServiceSnapshot {
            self.service
                .snapshot(&self.registration_id)
                .unwrap()
                .expect("supervisor snapshot")
        }

        fn wait_state(&self, expected: ServiceState) -> ServiceSnapshot {
            wait_until(format!("state {expected:?}"), || {
                let snapshot = self.snapshot();
                if snapshot.state == expected {
                    Some(snapshot)
                } else {
                    None
                }
            })
        }

        fn wait_launch_count(&self, expected: usize) -> ServiceSnapshot {
            wait_until(format!("launch count {expected}"), || {
                let count = self.factory.launch_count();
                if count == expected {
                    Some(self.snapshot())
                } else {
                    None
                }
            })
        }

        fn notifications(&self) -> Vec<ServiceNotificationRequest> {
            self.notifications.lock().unwrap().clone()
        }
    }

    fn wait_until<T>(label: String, condition: impl FnMut() -> Option<T>) -> T {
        wait_until_within(label, StdDuration::from_secs(10), condition)
    }

    fn wait_until_within<T>(
        label: String,
        timeout: StdDuration,
        mut condition: impl FnMut() -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + timeout;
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

    fn spawn_restart(
        service: ServiceService,
        registration_id: String,
    ) -> (
        mpsc::Receiver<Result<ServiceSnapshot, ServiceError>>,
        std::thread::JoinHandle<()>,
    ) {
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let _ = tx.send(service.restart(&registration_id));
        });
        (rx, handle)
    }

    /// Spawns a restart that explicitly drops the last `ServiceService` before
    /// signalling completion, so tests can assert Drop itself is bounded. If
    /// Drop hangs, the receiver timeout lets the test release barriers and
    /// fail finitely instead of hanging the suite.
    fn spawn_restart_and_drop(
        service: ServiceService,
        registration_id: String,
    ) -> (
        mpsc::Receiver<Result<ServiceSnapshot, ServiceError>>,
        mpsc::Receiver<()>,
        std::thread::JoinHandle<()>,
    ) {
        let (result_tx, result_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let handle = std::thread::spawn(move || {
            let result = service.restart(&registration_id);
            let _ = result_tx.send(result);
            drop(service);
            let _ = done_tx.send(());
        });
        (result_rx, done_rx, handle)
    }

    struct RealFixtureHarness {
        env: TempEnv,
        _pkg: TempPackage,
        registration_id: String,
        service: ServiceService,
        notifications: Arc<Mutex<Vec<ServiceNotificationRequest>>>,
    }

    impl RealFixtureHarness {
        fn new(label: &str, mode: &str, policy: ServicePolicy) -> Self {
            let env = TempEnv::new(label);
            let pkg = TempPackage::service_fixture(label, mode);
            let record = RegistrationService::new(&env.db)
                .register(
                    RegisterRequest::new(&pkg.root)
                        .with_trust_confirmed(true)
                        .with_service_policy(policy),
                )
                .unwrap_or_else(|error| panic!("register real fixture {label}: {error}"));
            let service =
                ServiceService::new(env.db.clone(), &env.data_dir, ServiceComponents::new());
            let notifications = Arc::new(Mutex::new(Vec::new()));
            let sink = notifications.clone();
            service.add_notification_listener(Arc::new(move |request| {
                sink.lock().unwrap().push(request.clone());
            }));
            Self {
                env,
                _pkg: pkg,
                registration_id: record.id,
                service,
                notifications,
            }
        }

        fn snapshot(&self) -> ServiceSnapshot {
            self.service
                .snapshot(&self.registration_id)
                .unwrap()
                .expect("supervisor snapshot")
        }

        fn wait_state(&self, expected: ServiceState) -> ServiceSnapshot {
            wait_until(format!("real fixture state {expected:?}"), || {
                let snapshot = self.snapshot();
                if snapshot.state == expected {
                    Some(snapshot)
                } else {
                    None
                }
            })
        }
    }

    fn rows(db: &Database, sql: &str) -> Vec<ReadRow> {
        db.read_json(sql, &[]).unwrap()
    }

    fn count(db: &Database, table: &str) -> i64 {
        rows(db, &format!("SELECT COUNT(*) AS n FROM {table}"))[0]["n"]
            .as_i64()
            .unwrap()
    }

    fn sessions(db: &Database) -> Vec<ReadRow> {
        rows(db, "SELECT * FROM service_sessions ORDER BY rowid")
    }

    fn chains(db: &Database) -> Vec<ReadRow> {
        rows(db, "SELECT * FROM recovery_chains ORDER BY rowid")
    }

    fn activities(db: &Database) -> Vec<ReadRow> {
        rows(db, "SELECT * FROM activities ORDER BY id")
    }

    fn activity_kinds(db: &Database) -> Vec<String> {
        activities(db)
            .into_iter()
            .filter_map(|row| row.get("kind").and_then(Value::as_str).map(str::to_owned))
            .collect()
    }

    fn text(row: &ReadRow, key: &str) -> String {
        row.get(key)
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("missing text column {key} in {row:?}"))
            .to_string()
    }

    #[test]
    fn manual_start_persists_session_chain_activity_and_revision_atomically() {
        let harness = Harness::new("start-persist", base_policy());
        let before = harness.env.db.current_revision().unwrap();
        let snapshot = harness
            .service
            .start(&harness.registration_id, ServiceTrigger::Manual)
            .unwrap();
        assert_eq!(snapshot.state, ServiceState::Starting);
        let session_id = snapshot.session_id.clone().expect("session id");
        let chain_id = snapshot.recovery_chain_id.clone().expect("chain id");
        assert_eq!(snapshot.restart_attempt, 0);
        assert_eq!(snapshot.restart_budget_used, 0);
        assert_eq!(snapshot.remaining_restarts, 3);
        assert!(snapshot.pid.is_some());
        assert_eq!(harness.factory.launch_count(), 1);
        assert!(harness.env.db.current_revision().unwrap() > before);

        let session = &sessions(&harness.env.db)[0];
        assert_eq!(text(session, "state"), "starting");
        assert_eq!(text(session, "trigger_type"), "manual");
        assert_eq!(text(session, "recovery_chain_id"), chain_id);
        assert_eq!(text(session, "id"), session_id);
        assert_eq!(session["pid"].as_i64(), snapshot.pid.map(i64::from));
        assert!(session["started_at"].as_str().is_some());

        let chain = &chains(&harness.env.db)[0];
        assert_eq!(text(chain, "id"), chain_id);
        assert_eq!(text(chain, "state"), "active");
        assert_eq!(chain["restart_attempt"].as_i64(), Some(0));
        assert_eq!(chain["restart_budget_used"].as_i64(), Some(0));
        assert!(chain["next_restart_at"].is_null());

        let kinds = activity_kinds(&harness.env.db);
        assert_eq!(
            kinds.last().map(String::as_str),
            Some("service_starting"),
            "service start must project an Activity (registration_created comes from registration)"
        );
        let all_activities = activities(&harness.env.db);
        let activity = all_activities.last().unwrap();
        assert_eq!(text(activity, "entity_type"), "service");
        assert_eq!(text(activity, "entity_id"), text(chain, "service_id"));

        let context_path = harness
            .env
            .data_dir
            .join("runs")
            .join(&session_id)
            .join("context.json");
        assert!(
            context_path.is_file(),
            "context.json is written before spawn"
        );
        let context: Value =
            serde_json::from_str(&fs::read_to_string(&context_path).unwrap()).unwrap();
        assert_eq!(context["kind"], "service");
        assert_eq!(context["runId"], session_id);
        assert_eq!(context["trigger"]["type"], "manual");
        assert_eq!(context["service"]["sessionId"], session_id);
        assert_eq!(context["service"]["recoveryChainId"], chain_id);
        assert_eq!(context["service"]["restartAttempt"], 0);

        // clean stop
        harness.service.stop(&harness.registration_id).unwrap();
        harness.factory.exit(&session_id, 0);
        harness.wait_state(ServiceState::Stopped);
    }

    #[test]
    fn late_ready_after_timeout_enters_running_not_ready_then_ready_without_killing() {
        let mut policy = base_policy();
        policy.ready_timeout_seconds = 5;
        let harness = Harness::new("late-ready", policy);
        let start = harness
            .service
            .start(&harness.registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session_id = start.session_id.clone().unwrap();

        harness.clock.advance_secs(6);
        let timed_out = harness.wait_state(ServiceState::RunningNotReady);
        assert_eq!(timed_out.session_id.as_deref(), Some(session_id.as_str()));
        assert!(harness.factory.alive(&session_id));
        assert!(harness.factory.cancel_reasons(&session_id).is_empty());
        assert_eq!(
            text(&sessions(&harness.env.db)[0], "state"),
            "running_not_ready"
        );
        assert!(activity_kinds(&harness.env.db).contains(&"service_ready_timeout".to_string()));

        harness
            .factory
            .emit_ready(&session_id, "http://127.0.0.1:9001");
        let ready = harness.wait_state(ServiceState::Ready);
        assert_eq!(ready.session_id.as_deref(), Some(session_id.as_str()));
        assert!(harness.factory.alive(&session_id));
        assert!(harness.factory.cancel_reasons(&session_id).is_empty());
        let session = &sessions(&harness.env.db)[0];
        assert_eq!(text(session, "state"), "ready");
        assert!(session["ready_at"].as_str().is_some());
        let saved: Value =
            serde_json::from_str(session["ready_addresses_json"].as_str().unwrap()).unwrap();
        assert_eq!(saved["url"], "http://127.0.0.1:9001");
        assert_eq!(saved["links"][0]["label"], "Admin");
        assert!(activity_kinds(&harness.env.db).contains(&"service_ready".to_string()));

        // a later valid ready updates the address without creating a session
        harness
            .factory
            .emit_ready(&session_id, "http://127.0.0.1:9002");
        wait_until("ready address update".to_string(), || {
            let rows = sessions(&harness.env.db);
            let session = &rows[0];
            let saved: Value =
                serde_json::from_str(session["ready_addresses_json"].as_str().unwrap_or("{}"))
                    .ok()?;
            if saved["url"] == "http://127.0.0.1:9002" {
                Some(())
            } else {
                None
            }
        });
        assert_eq!(count(&harness.env.db, "service_sessions"), 1);
        let snapshot = harness.snapshot();
        assert_eq!(snapshot.state, ServiceState::Ready);
        assert_eq!(snapshot.session_id.as_deref(), Some(session_id.as_str()));
        assert_eq!(
            snapshot.ready.as_ref().unwrap().url,
            "http://127.0.0.1:9002"
        );
        assert!(activity_kinds(&harness.env.db).contains(&"service_ready_updated".to_string()));

        harness.service.stop(&harness.registration_id).unwrap();
        harness.factory.exit(&session_id, 0);
        harness.wait_state(ServiceState::Stopped);
    }

    #[test]
    fn old_session_events_are_ignored_after_new_session_starts() {
        let harness = Harness::new("old-session", policy_with(true, 2, &[1]));
        let first = harness
            .service
            .start(&harness.registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session_a = first.session_id.clone().unwrap();
        harness.factory.exit(&session_a, 1);
        harness.wait_state(ServiceState::WaitingRestart);

        harness.clock.advance_secs(1);
        let started_b = harness.wait_launch_count(2);
        assert_eq!(started_b.state, ServiceState::Starting);
        let session_b = started_b.session_id.clone().unwrap();
        assert_ne!(session_a, session_b);
        assert_eq!(
            started_b.recovery_chain_id, first.recovery_chain_id,
            "auto restart keeps the recovery chain"
        );
        assert_eq!(started_b.restart_attempt, 1);
        let db_sessions = sessions(&harness.env.db);
        assert_eq!(db_sessions.len(), 2);
        assert_eq!(text(&db_sessions[0], "state"), "waiting_restart");
        assert_eq!(text(&db_sessions[1], "state"), "starting");
        assert_eq!(text(&db_sessions[1], "trigger_type"), "restart");

        // Late ready for the old session must be ignored.
        harness
            .factory
            .emit_ready(&session_a, "http://127.0.0.1:1111");
        std::thread::sleep(StdDuration::from_millis(80));
        let snapshot = harness.snapshot();
        assert_eq!(snapshot.state, ServiceState::Starting);
        assert_eq!(snapshot.session_id.as_deref(), Some(session_b.as_str()));
        let rows = sessions(&harness.env.db);
        assert_eq!(text(&rows[1], "state"), "starting");
        assert!(rows[1]["ready_at"].is_null());

        // Same-session ready for the new session is accepted.
        harness
            .factory
            .emit_ready(&session_b, "http://127.0.0.1:2222");
        let ready = harness.wait_state(ServiceState::Ready);
        assert_eq!(ready.session_id.as_deref(), Some(session_b.as_str()));
        assert_eq!(ready.ready.as_ref().unwrap().url, "http://127.0.0.1:2222");

        harness.service.stop(&harness.registration_id).unwrap();
        harness.factory.exit(&session_b, 0);
        harness.wait_state(ServiceState::Stopped);
    }

    #[test]
    fn stop_ready_race_ignores_ready_accepted_after_stop() {
        let harness = Harness::new("stop-ready-race", base_policy());
        let start = harness
            .service
            .start(&harness.registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session_id = start.session_id.clone().unwrap();
        let stopping = harness.service.stop(&harness.registration_id).unwrap();
        assert_eq!(stopping.state, ServiceState::Stopping);
        assert_eq!(
            harness.factory.cancel_reasons(&session_id),
            vec![CancelReason::User]
        );

        harness
            .factory
            .emit_ready(&session_id, "http://127.0.0.1:3333");
        std::thread::sleep(StdDuration::from_millis(80));
        let snapshot = harness.snapshot();
        assert_eq!(
            snapshot.state,
            ServiceState::Stopping,
            "late ready must be ignored"
        );
        assert!(snapshot.ready.is_none());
        let session = &sessions(&harness.env.db)[0];
        assert_eq!(text(session, "state"), "stopping");
        assert!(session["ready_at"].is_null());
        assert!(!activity_kinds(&harness.env.db).contains(&"service_ready".to_string()));

        harness.factory.exit(&session_id, 0);
        let stopped = harness.wait_state(ServiceState::Stopped);
        assert_eq!(stopped.state, ServiceState::Stopped);
        let rows = sessions(&harness.env.db);
        assert_eq!(text(&rows[0], "state"), "stopped");
        assert_eq!(rows[0]["exit_code"].as_i64(), Some(0));
        assert!(rows[0]["finished_at"].as_str().is_some());
        assert!(!activity_kinds(&harness.env.db).contains(&"service_crashed".to_string()));
        assert!(
            harness.notifications().is_empty(),
            "manual stop never notifies"
        );
    }

    #[test]
    fn exit_before_ready_is_start_failed_and_exit_zero_after_ready_is_crashed() {
        let harness = Harness::new("failure-classification", base_policy());
        let first = harness
            .service
            .start(&harness.registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session_a = first.session_id.clone().unwrap();
        harness.factory.exit(&session_a, 0);
        harness.wait_state(ServiceState::StartFailed);
        let row = &sessions(&harness.env.db)[0];
        assert_eq!(text(row, "state"), "start_failed");
        assert_eq!(row["exit_code"].as_i64(), Some(0));
        assert!(row["finished_at"].as_str().is_some());
        assert!(activity_kinds(&harness.env.db).contains(&"service_start_failed".to_string()));
        assert!(!activity_kinds(&harness.env.db).contains(&"service_crashed".to_string()));
        let notifications = harness.notifications();
        assert_eq!(notifications.len(), 1);
        assert_eq!(
            notifications[0].kind,
            RecoveryNotificationKind::FailureRetained
        );

        let second = harness
            .service
            .start(&harness.registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session_b = second.session_id.clone().unwrap();
        assert_ne!(second.recovery_chain_id, first.recovery_chain_id);
        assert_eq!(second.restart_attempt, 0);
        harness
            .factory
            .emit_ready(&session_b, "http://127.0.0.1:4444");
        harness.wait_state(ServiceState::Ready);
        harness.factory.exit(&session_b, 0);
        harness.wait_state(ServiceState::Crashed);

        let rows = sessions(&harness.env.db);
        assert_eq!(text(&rows[1], "state"), "crashed");
        assert_eq!(rows[1]["exit_code"].as_i64(), Some(0));
        assert!(activity_kinds(&harness.env.db).contains(&"service_crashed".to_string()));
        let notifications = harness.notifications();
        assert_eq!(notifications.len(), 2);
        assert_eq!(
            notifications[1].kind,
            RecoveryNotificationKind::FailureRetained
        );
        assert_eq!(notifications[1].failure_state, ServiceState::Crashed);
    }

    #[test]
    fn auto_restart_disabled_retains_failure_and_never_spends_budget() {
        let harness = Harness::new("auto-off", policy_with(false, 3, &[1]));
        let start = harness
            .service
            .start(&harness.registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session_id = start.session_id.unwrap();
        harness
            .factory
            .emit_ready(&session_id, "http://127.0.0.1:5000");
        harness.wait_state(ServiceState::Ready);
        harness.factory.exit(&session_id, 7);
        harness.wait_state(ServiceState::Crashed);

        harness.clock.advance_secs(30);
        std::thread::sleep(StdDuration::from_millis(80));
        let snapshot = harness.snapshot();
        assert_eq!(snapshot.state, ServiceState::Crashed);
        assert_eq!(snapshot.restart_budget_used, 0);
        assert_eq!(snapshot.restart_attempt, 0);
        assert_eq!(snapshot.remaining_restarts, 3);
        assert_eq!(harness.factory.launch_count(), 1);
        let chain = &chains(&harness.env.db)[0];
        assert_eq!(chain["restart_budget_used"].as_i64(), Some(0));
        assert_eq!(chain["restart_attempt"].as_i64(), Some(0));
        assert!(chain["next_restart_at"].is_null());
        assert_eq!(harness.notifications().len(), 1);
        assert!(!activity_kinds(&harness.env.db).contains(&"service_restart_scheduled".to_string()));
    }

    #[test]
    fn auto_restart_backoff_budget_exhaustion_and_notification_rules() {
        let harness = Harness::new("budget-exhaustion", policy_with(true, 2, &[1, 2]));
        let trigger = ServiceTrigger::Manual;
        let first = harness
            .service
            .start(&harness.registration_id, trigger)
            .unwrap();
        let session0 = first.session_id.clone().unwrap();
        let chain_id = first.recovery_chain_id.clone().unwrap();
        harness.factory.exit(&session0, 1);
        let waiting = harness.wait_state(ServiceState::WaitingRestart);
        assert_eq!(waiting.restart_budget_used, 1);
        assert_eq!(waiting.restart_attempt, 1);
        assert_eq!(waiting.remaining_restarts, 1);
        assert!(waiting.next_restart_at.is_some());
        let chain = &chains(&harness.env.db)[0];
        assert_eq!(text(chain, "state"), "waiting_restart");
        assert_eq!(chain["restart_attempt"].as_i64(), Some(1));
        assert_eq!(chain["restart_budget_used"].as_i64(), Some(1));
        assert!(chain["next_restart_at"].as_str().is_some());
        assert!(activity_kinds(&harness.env.db).contains(&"service_restart_scheduled".to_string()));
        let notifications = harness.notifications();
        assert_eq!(notifications.len(), 1);
        assert_eq!(
            notifications[0].kind,
            RecoveryNotificationKind::RecoveryCycleStarted
        );
        assert_eq!(notifications[0].recovery_chain_id, chain_id);

        harness.clock.advance_secs(1);
        let second = harness.wait_launch_count(2);
        assert_eq!(second.state, ServiceState::Starting);
        assert_eq!(second.restart_attempt, 1);
        let session1 = second.session_id.clone().unwrap();
        let chain = &chains(&harness.env.db)[0];
        assert_eq!(text(chain, "state"), "active");
        assert!(chain["next_restart_at"].is_null());
        assert_eq!(
            text(&sessions(&harness.env.db)[1], "trigger_type"),
            "restart"
        );

        // middle failure: activity only, no notification
        harness.factory.exit(&session1, 2);
        let waiting2 = harness.wait_state(ServiceState::WaitingRestart);
        assert_eq!(waiting2.restart_budget_used, 2);
        assert_eq!(waiting2.restart_attempt, 2);
        assert_eq!(
            harness.notifications().len(),
            1,
            "middle failures must not notify"
        );
        let chain = &chains(&harness.env.db)[0];
        assert_eq!(chain["restart_budget_used"].as_i64(), Some(2));
        assert!(chain["next_restart_at"].as_str().is_some());

        let waiting_at = waiting2.next_restart_at.unwrap();
        assert_eq!(
            waiting_at,
            t0() + Duration::seconds(1 + 2),
            "second ladder value"
        );

        harness.clock.advance_secs(2);
        let third = harness.wait_launch_count(3);
        let session2 = third.session_id.clone().unwrap();
        assert_eq!(third.restart_attempt, 2);
        assert_eq!(third.restart_budget_used, 2);

        harness.factory.exit(&session2, 3);
        let failed = harness.wait_state(ServiceState::RestartFailed);
        assert_eq!(failed.restart_budget_used, 2);
        assert_eq!(failed.restart_attempt, 2);
        assert_eq!(failed.remaining_restarts, 0);
        let chain = &chains(&harness.env.db)[0];
        assert_eq!(text(chain, "state"), "restart_failed");
        assert_eq!(chain["restart_budget_used"].as_i64(), Some(2));
        assert_eq!(chain["restart_attempt"].as_i64(), Some(2));
        assert!(chain["next_restart_at"].is_null());
        let rows = sessions(&harness.env.db);
        assert_eq!(text(&rows[2], "state"), "restart_failed");
        assert!(activity_kinds(&harness.env.db).contains(&"service_restart_failed".to_string()));
        let notifications = harness.notifications();
        assert_eq!(notifications.len(), 2);
        assert_eq!(
            notifications[1].kind,
            RecoveryNotificationKind::RecoveryExhausted
        );
        assert_eq!(notifications[1].recovery_chain_id, chain_id);

        harness.clock.advance_secs(60);
        std::thread::sleep(StdDuration::from_millis(80));
        assert_eq!(
            harness.factory.launch_count(),
            3,
            "exhausted chain must not restart"
        );
        assert_eq!(harness.snapshot().state, ServiceState::RestartFailed);
    }

    #[test]
    fn max_restarts_zero_merges_first_and_final_notification() {
        let harness = Harness::new("merge-zero", policy_with(true, 0, &[1]));
        let start = harness
            .service
            .start(&harness.registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session_id = start.session_id.unwrap();
        harness.factory.exit(&session_id, 1);
        let failed = harness.wait_state(ServiceState::RestartFailed);
        assert_eq!(failed.restart_budget_used, 0);
        assert_eq!(failed.restart_attempt, 0);
        let chain = &chains(&harness.env.db)[0];
        assert_eq!(text(chain, "state"), "restart_failed");
        assert_eq!(chain["restart_budget_used"].as_i64(), Some(0));
        let notifications = harness.notifications();
        assert_eq!(
            notifications.len(),
            1,
            "first and final notification must merge"
        );
        assert_eq!(
            notifications[0].kind,
            RecoveryNotificationKind::MergedFirstAndFinal
        );

        harness.clock.advance_secs(30);
        std::thread::sleep(StdDuration::from_millis(80));
        assert_eq!(harness.factory.launch_count(), 1);
    }

    #[test]
    fn stable_reset_clears_budget_but_keeps_attempt_and_rearms_cycle_notification() {
        let mut policy = policy_with(true, 1, &[1]);
        policy.stable_reset_seconds = 60;
        let harness = Harness::new("stable-reset", policy);
        let first = harness
            .service
            .start(&harness.registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session0 = first.session_id.unwrap();
        harness.factory.exit(&session0, 1);
        harness.wait_state(ServiceState::WaitingRestart);
        assert_eq!(harness.notifications().len(), 1);

        harness.clock.advance_secs(1);
        let second = harness.wait_launch_count(2);
        let session1 = second.session_id.unwrap();
        assert_eq!(second.restart_attempt, 1);
        harness
            .factory
            .emit_ready(&session1, "http://127.0.0.1:6001");
        harness.wait_state(ServiceState::Ready);

        harness.clock.advance_secs(59);
        std::thread::sleep(StdDuration::from_millis(80));
        assert_eq!(harness.snapshot().restart_budget_used, 1);

        harness.clock.advance_secs(2);
        wait_until("stable reset".to_string(), || {
            let chain = &chains(&harness.env.db)[0];
            if chain["restart_budget_used"].as_i64() == Some(0) {
                Some(())
            } else {
                None
            }
        });
        let after_reset = harness.snapshot();
        assert_eq!(after_reset.state, ServiceState::Ready);
        assert_eq!(after_reset.restart_budget_used, 0);
        assert_eq!(after_reset.restart_attempt, 1, "attempt never rolls back");
        assert_eq!(after_reset.remaining_restarts, 1);
        let chain = &chains(&harness.env.db)[0];
        assert_eq!(chain["restart_attempt"].as_i64(), Some(1));
        assert!(activity_kinds(&harness.env.db).contains(&"service_stable_reset".to_string()));

        // Next failure starts a fresh notification cycle and uses the next attempt ordinal.
        harness.factory.exit(&session1, 5);
        let waiting = harness.wait_state(ServiceState::WaitingRestart);
        assert_eq!(waiting.restart_budget_used, 1);
        assert_eq!(waiting.restart_attempt, 2);
        let notifications = harness.notifications();
        assert_eq!(notifications.len(), 2);
        assert_eq!(
            notifications[1].kind,
            RecoveryNotificationKind::RecoveryCycleStarted
        );
        harness.clock.advance_secs(1);
        let third = harness.wait_launch_count(3);
        assert_eq!(third.restart_attempt, 2);
    }

    #[test]
    fn cancel_waiting_restart_transitions_to_stopped_and_cancels_chain() {
        let harness = Harness::new("cancel-wait", policy_with(true, 2, &[5]));
        let start = harness
            .service
            .start(&harness.registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session_id = start.session_id.unwrap();
        harness.factory.exit(&session_id, 1);
        harness.wait_state(ServiceState::WaitingRestart);

        harness.clock.advance_secs(2);
        let stopped = harness.service.stop(&harness.registration_id).unwrap();
        assert_eq!(stopped.state, ServiceState::Stopped);
        let rows = sessions(&harness.env.db);
        assert_eq!(text(&rows[0], "state"), "stopped");
        assert!(rows[0]["finished_at"].as_str().is_some());
        let chain = &chains(&harness.env.db)[0];
        assert_eq!(text(chain, "state"), "cancelled");
        assert!(chain["next_restart_at"].is_null());
        assert!(activity_kinds(&harness.env.db).contains(&"service_recovery_cancelled".to_string()));
        assert!(
            harness.notifications().len() == 1,
            "only the cycle-start notification"
        );

        harness.clock.advance_secs(30);
        std::thread::sleep(StdDuration::from_millis(80));
        assert_eq!(harness.factory.launch_count(), 1, "timer must be cancelled");
        assert_eq!(harness.snapshot().state, ServiceState::Stopped);
    }

    #[test]
    fn manual_restart_during_wait_creates_new_chain_and_resets_counters() {
        let harness = Harness::new("restart-new-chain", policy_with(true, 2, &[5]));
        let first = harness
            .service
            .start(&harness.registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session0 = first.session_id.unwrap();
        let chain0 = first.recovery_chain_id.clone().unwrap();
        harness.factory.exit(&session0, 1);
        harness.wait_state(ServiceState::WaitingRestart);

        let restarted = harness.service.restart(&harness.registration_id).unwrap();
        assert_eq!(restarted.state, ServiceState::Starting);
        let chain1 = restarted.recovery_chain_id.clone().unwrap();
        assert_ne!(chain0, chain1);
        assert_eq!(restarted.restart_attempt, 0);
        assert_eq!(restarted.restart_budget_used, 0);
        assert_eq!(restarted.remaining_restarts, 2);
        let session1 = restarted.session_id.clone().unwrap();
        assert_ne!(session0, session1);
        assert_eq!(harness.factory.launch_count(), 2);
        let rows = sessions(&harness.env.db);
        assert_eq!(rows.len(), 2);
        assert_eq!(text(&rows[0], "state"), "stopped");
        assert_eq!(text(&rows[1], "state"), "starting");
        assert_eq!(text(&rows[1], "trigger_type"), "restart");
        assert_eq!(text(&rows[1], "recovery_chain_id"), chain1);
        let chains_rows = chains(&harness.env.db);
        assert_eq!(chains_rows.len(), 2);
        assert_eq!(text(&chains_rows[0], "state"), "cancelled");
        assert_eq!(text(&chains_rows[1], "state"), "active");
        assert_eq!(chains_rows[1]["restart_attempt"].as_i64(), Some(0));
        assert_eq!(chains_rows[1]["restart_budget_used"].as_i64(), Some(0));

        let context_path = harness
            .env
            .data_dir
            .join("runs")
            .join(&session1)
            .join("context.json");
        let context: Value =
            serde_json::from_str(&fs::read_to_string(&context_path).unwrap()).unwrap();
        assert_eq!(context["trigger"]["type"], "restart");
        assert_eq!(context["service"]["recoveryChainId"], chain1);
        assert_eq!(context["service"]["restartAttempt"], 0);

        // Old timer must not resurrect the old chain.
        harness.clock.advance_secs(30);
        std::thread::sleep(StdDuration::from_millis(80));
        assert_eq!(harness.factory.launch_count(), 2);
        assert_eq!(
            harness.snapshot().recovery_chain_id.as_deref(),
            Some(chain1.as_str())
        );
    }

    #[test]
    fn manual_restart_while_ready_stops_old_session_and_starts_new_chain() {
        let harness = Harness::new("restart-active", policy_with(false, 2, &[5]));
        let service = harness.service.clone();
        let registration_id = harness.registration_id.clone();
        let first = service
            .start(&registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session_a = first.session_id.unwrap();
        let chain_a = first.recovery_chain_id.unwrap();
        harness
            .factory
            .emit_ready(&session_a, "http://127.0.0.1:7001");
        harness.wait_state(ServiceState::Ready);

        let restarter = service.clone();
        let reg_for_thread = registration_id.clone();
        let handle = std::thread::spawn(move || restarter.restart(&reg_for_thread));
        wait_until("restart stop request".to_string(), || {
            let snapshot = service.snapshot(&registration_id).unwrap().unwrap();
            let reasons = harness.factory.cancel_reasons(&session_a);
            if snapshot.state == ServiceState::Stopping && reasons.contains(&CancelReason::Restart)
            {
                Some(())
            } else {
                None
            }
        });
        harness.factory.exit(&session_a, 0);
        let restarted = handle.join().unwrap().unwrap();
        assert_eq!(restarted.state, ServiceState::Starting);
        let session_b = restarted.session_id.clone().unwrap();
        let chain_b = restarted.recovery_chain_id.clone().unwrap();
        assert_ne!(session_a, session_b);
        assert_ne!(chain_a, chain_b);
        assert_eq!(harness.factory.launch_count(), 2);

        let rows = sessions(&harness.env.db);
        assert_eq!(text(&rows[0], "state"), "stopped");
        assert!(rows[0]["finished_at"].as_str().is_some());
        assert_eq!(text(&rows[1], "state"), "starting");
        assert_eq!(text(&rows[1], "trigger_type"), "restart");
        assert_eq!(text(&rows[1], "recovery_chain_id"), chain_b);
        assert_eq!(chains(&harness.env.db).len(), 2);

        let old_run = harness.env.data_dir.join("runs").join(&session_a);
        assert!(!old_run.exists(), "old session context must be scrubbed");
        let new_context = harness
            .env
            .data_dir
            .join("runs")
            .join(&session_b)
            .join("context.json");
        assert!(new_context.is_file());

        service.stop(&registration_id).unwrap();
        harness.factory.exit(&session_b, 0);
        harness.wait_state(ServiceState::Stopped);
    }

    #[test]
    fn session_chain_and_activity_rollback_together_on_persist_failure() {
        let harness = Harness::new("rollback", base_policy());
        harness
            .env
            .db
            .with_write_txn(|tx| {
                tx.execute_batch(
                    "CREATE TRIGGER fail_service_activity
                     BEFORE INSERT ON activities
                     WHEN NEW.kind = 'service_starting'
                     BEGIN SELECT RAISE(ABORT, 'activity failure'); END;",
                )?;
                Ok(())
            })
            .unwrap();
        let before_revision = harness.env.db.current_revision().unwrap();
        let before_activities = count(&harness.env.db, "activities");
        let result = harness
            .service
            .start(&harness.registration_id, ServiceTrigger::Manual);
        assert!(
            result.is_err(),
            "start must fail when Activity cannot commit"
        );
        assert_eq!(count(&harness.env.db, "service_sessions"), 0);
        assert_eq!(count(&harness.env.db, "recovery_chains"), 0);
        assert_eq!(count(&harness.env.db, "activities"), before_activities);
        assert_eq!(harness.env.db.current_revision().unwrap(), before_revision);
        assert_eq!(harness.factory.launch_count(), 0);
        assert_eq!(harness.snapshot().state, ServiceState::Stopped);

        harness
            .env
            .db
            .with_write_txn(|tx| {
                tx.execute_batch("DROP TRIGGER fail_service_activity;")?;
                Ok(())
            })
            .unwrap();
        let started = harness
            .service
            .start(&harness.registration_id, ServiceTrigger::Manual)
            .unwrap();
        assert_eq!(started.state, ServiceState::Starting);
        assert_eq!(count(&harness.env.db, "service_sessions"), 1);
        assert_eq!(count(&harness.env.db, "recovery_chains"), 1);
        assert_eq!(
            count(&harness.env.db, "activities"),
            before_activities + 1,
            "only the service_starting Activity is added"
        );
    }

    #[test]
    fn running_service_never_holds_a_write_transaction_or_database_lock() {
        let harness = Harness::new("no-tx-wait", base_policy());
        let start = harness
            .service
            .start(&harness.registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session_id = start.session_id.unwrap();
        let db = harness.env.db.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result = db.with_write_txn(|tx| {
                tx.execute(
                    "INSERT INTO settings (key, value_json) VALUES ('probe', '\"ok\"')",
                    [],
                )?;
                Ok(())
            });
            let _ = tx.send(result.is_ok());
        });
        assert!(
            rx.recv_timeout(StdDuration::from_secs(2)).unwrap(),
            "database writes must proceed while the process is alive"
        );
        assert!(harness.factory.alive(&session_id));
        harness.service.stop(&harness.registration_id).unwrap();
        harness.factory.exit(&session_id, 0);
        harness.wait_state(ServiceState::Stopped);
    }

    #[test]
    fn real_process_marker_failure_is_force_terminated_within_budget_and_cleans_context() {
        let _lock = lock_process_tests();
        let mut policy = base_policy();
        policy.stop_grace_seconds = 1;
        policy.ready_timeout_seconds = 5;
        let harness = RealFixtureHarness::new("real-marker-fail", "ignore_cancel", policy);
        let started = harness
            .service
            .start_manual(&harness.registration_id)
            .unwrap();
        let session_id = started.session_id.clone().unwrap();
        let ready = harness.wait_state(ServiceState::Ready);
        let pid = ready.pid.expect("fixture pid");
        assert!(process_alive(pid), "real fixture should be running");
        let run_dir = harness.env.data_dir.join("runs").join(&session_id);
        let context_path = run_dir.join("context.json");
        assert!(context_path.is_file(), "context.json exists while running");
        let cancel_file = run_dir.join("cancel.requested");
        let mut unrelated = spawn_inert_fixture();
        std::thread::sleep(StdDuration::from_millis(80));
        assert!(
            unrelated.try_wait().unwrap().is_none(),
            "unrelated fixture should start outside the service job"
        );

        // Simulate a cancel-marker creation failure: the marker path already
        // exists after spawn, so writing the cooperative marker must fail.
        fs::write(&cancel_file, b"external-marker-blocker").unwrap();

        let started_at = Instant::now();
        let stopping = harness.service.stop(&harness.registration_id).unwrap();
        assert_eq!(stopping.state, ServiceState::Stopping);
        let stopped = harness.wait_state(ServiceState::Stopped);
        let elapsed = started_at.elapsed();
        assert!(
            elapsed < StdDuration::from_secs(5),
            "forced stop must be bounded even when the fixture ignores cancel and would self-exit at 7 s; took {elapsed:?}"
        );
        assert_eq!(stopped.state, ServiceState::Stopped);
        let rows = sessions(&harness.env.db);
        let session = rows.last().unwrap();
        assert_eq!(text(session, "state"), "stopped");
        assert_eq!(
            session["exit_code"].as_i64(),
            Some(JOB_TERMINATED_EXIT_CODE as i64),
            "owned Job termination code must be recorded"
        );
        assert!(
            !run_dir.exists(),
            "context and run directory must be scrubbed"
        );
        assert!(
            !process_alive(pid),
            "service fixture process must be terminated"
        );
        assert!(
            unrelated.try_wait().unwrap().is_none(),
            "terminating the owned job must not kill unrelated processes"
        );
        let _ = unrelated.kill();
        let _ = unrelated.wait();

        let log_file = harness
            .env
            .data_dir
            .join("logs")
            .join("services")
            .join(&session_id)
            .join("run.log");
        let log_text = fs::read_to_string(&log_file).unwrap_or_default();
        assert!(
            log_text.contains("service.ready"),
            "pipes must be drained and log flushed after forced termination: {log_text:?}"
        );
        assert!(
            harness.notifications.lock().unwrap().is_empty(),
            "manual stop never notifies"
        );
    }

    #[test]
    fn real_process_ignoring_cancel_is_force_terminated_within_budget_and_cleans_context() {
        let _lock = lock_process_tests();
        let mut policy = base_policy();
        policy.stop_grace_seconds = 1;
        policy.ready_timeout_seconds = 5;
        let harness = RealFixtureHarness::new("real-ignore-cancel", "ignore_cancel", policy);
        let started = harness
            .service
            .start_manual(&harness.registration_id)
            .unwrap();
        let session_id = started.session_id.clone().unwrap();
        let ready = harness.wait_state(ServiceState::Ready);
        let pid = ready.pid.expect("fixture pid");
        assert!(process_alive(pid));
        let run_dir = harness.env.data_dir.join("runs").join(&session_id);
        let cancel_file = run_dir.join("cancel.requested");

        let started_at = Instant::now();
        let stopping = harness.service.stop(&harness.registration_id).unwrap();
        assert_eq!(stopping.state, ServiceState::Stopping);
        let marker = fs::read_to_string(&cancel_file).expect("cancel marker written");
        assert!(
            marker.contains("\"reason\":\"user\""),
            "cooperative marker should be created when possible: {marker}"
        );
        let stopped = harness.wait_state(ServiceState::Stopped);
        let elapsed = started_at.elapsed();
        assert!(
            elapsed < StdDuration::from_secs(5),
            "forced stop must be bounded despite the 7 s fixture self-exit cap; took {elapsed:?}"
        );
        assert_eq!(stopped.state, ServiceState::Stopped);
        let rows = sessions(&harness.env.db);
        let session = rows.last().unwrap();
        assert_eq!(text(session, "state"), "stopped");
        assert_eq!(
            session["exit_code"].as_i64(),
            Some(JOB_TERMINATED_EXIT_CODE as i64)
        );
        assert!(
            !run_dir.exists(),
            "context and run directory must be scrubbed"
        );
        assert!(!process_alive(pid), "uncooperative fixture must be dead");
        let log_file = harness
            .env
            .data_dir
            .join("logs")
            .join("services")
            .join(&session_id)
            .join("run.log");
        let log_text = fs::read_to_string(&log_file).unwrap_or_default();
        assert!(log_text.contains("service.ready"));
    }

    #[test]
    fn dropping_running_service_terminates_process_and_cleans_context_without_hanging() {
        let _lock = lock_process_tests();
        let mut policy = base_policy();
        policy.stop_grace_seconds = 300;
        policy.ready_timeout_seconds = 5;
        let harness = RealFixtureHarness::new("real-drop", "ignore_cancel", policy);
        let started = harness
            .service
            .start_manual(&harness.registration_id)
            .unwrap();
        let session_id = started.session_id.clone().unwrap();
        let ready = harness.wait_state(ServiceState::Ready);
        let pid = ready.pid.expect("fixture pid");
        assert!(process_alive(pid));
        let run_dir = harness.env.data_dir.join("runs").join(&session_id);
        assert!(run_dir.join("context.json").is_file());

        let RealFixtureHarness {
            env: _env,
            _pkg,
            registration_id: _registration_id,
            service,
            notifications: _notifications,
        } = harness;
        let started_at = Instant::now();
        drop(service);
        let elapsed = started_at.elapsed();
        assert!(
            elapsed < StdDuration::from_secs(3),
            "dropping a running service actor must not hang; took {elapsed:?}"
        );
        let deadline = Instant::now() + StdDuration::from_secs(2);
        while process_alive(pid) {
            assert!(
                Instant::now() < deadline,
                "dropping the service must terminate its process"
            );
            std::thread::sleep(StdDuration::from_millis(10));
        }
        assert!(
            !run_dir.exists(),
            "shutdown must scrub the service context and run directory"
        );
    }

    #[test]
    fn long_grace_restart_uses_old_policy_deadline_and_creates_new_chain_after_clock_advance() {
        let mut policy = base_policy();
        policy.stop_grace_seconds = 300;
        policy.ready_timeout_seconds = 60;
        let harness = Harness::new("long-grace-restart", policy);
        let service = harness.service.clone();
        let registration_id = harness.registration_id.clone();
        let first = service
            .start(&registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session_a = first.session_id.unwrap();
        let chain_a = first.recovery_chain_id.unwrap();
        // New policy is shorter, but the live session keeps the old 300 s grace.
        harness
            .env
            .db
            .with_write_txn(|tx| {
                tx.execute(
                    "UPDATE service_definitions SET stop_grace_seconds = 1
                     WHERE registration_id = ?1",
                    rusqlite::params![&registration_id],
                )?;
                Ok(())
            })
            .unwrap();

        let restarter = service.clone();
        let reg_for_thread = registration_id.clone();
        let handle = std::thread::spawn(move || restarter.restart(&reg_for_thread));
        wait_until("long grace restart stop request".into(), || {
            let snapshot = service.snapshot(&registration_id).unwrap().unwrap();
            let reasons = harness.factory.cancel_reasons(&session_a);
            if snapshot.state == ServiceState::Stopping && reasons.contains(&CancelReason::Restart)
            {
                Some(())
            } else {
                None
            }
        });
        harness.clock.advance_secs(299);
        std::thread::sleep(StdDuration::from_millis(80));
        assert_eq!(
            harness.snapshot().state,
            ServiceState::Stopping,
            "the old policy's 300 s grace must not be shortened by the new policy"
        );
        assert_eq!(harness.factory.launch_count(), 1);
        assert!(!handle.is_finished());

        harness.clock.advance_secs(1);
        let restarted = handle.join().unwrap().unwrap();
        assert_eq!(restarted.state, ServiceState::Starting);
        let session_b = restarted.session_id.unwrap();
        let chain_b = restarted.recovery_chain_id.unwrap();
        assert_ne!(session_a, session_b);
        assert_ne!(chain_a, chain_b);
        assert_eq!(restarted.restart_attempt, 0);
        assert_eq!(harness.factory.launch_count(), 2);
        let rows = sessions(&harness.env.db);
        assert_eq!(text(&rows[0], "state"), "stopped");
        assert_eq!(text(&rows[1], "state"), "starting");
        let context_path = harness
            .env
            .data_dir
            .join("runs")
            .join(&session_b)
            .join("context.json");
        let context: Value =
            serde_json::from_str(&fs::read_to_string(&context_path).unwrap()).unwrap();
        assert_eq!(
            context["cancellation"]["gracePeriodSeconds"], 1,
            "new session uses the new policy"
        );
        assert!(
            harness.notifications().is_empty(),
            "manual restart never notifies"
        );

        service.stop(&registration_id).unwrap();
        harness.factory.exit(&session_b, 0);
        harness.wait_state(ServiceState::Stopped);
    }

    #[test]
    fn abandoned_restart_timeout_does_not_start_new_chain_later() {
        let mut policy = base_policy();
        policy.stop_grace_seconds = 300;
        let harness = Harness::new_with_wait_budget(
            "abandoned-restart",
            policy,
            StdDuration::from_millis(80),
        );
        let service = harness.service.clone();
        let registration_id = harness.registration_id.clone();
        let first = service
            .start(&registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session_a = first.session_id.unwrap();
        let (result_rx, handle) = spawn_restart(service.clone(), registration_id.clone());
        // Barrier: actor has accepted the stop and is waiting for the old
        // session to exit; it cannot claim the restart before that.
        wait_until("old stop accepted".into(), || {
            let snapshot = service.snapshot(&registration_id).unwrap().unwrap();
            let reasons = harness.factory.cancel_reasons(&session_a);
            if snapshot.state == ServiceState::Stopping && reasons.contains(&CancelReason::Restart)
            {
                Some(())
            } else {
                None
            }
        });
        let error = result_rx
            .recv_timeout(StdDuration::from_secs(2))
            .expect("restart timeout result")
            .unwrap_err();
        assert!(
            error.message.contains("timed out"),
            "expected response timeout, got {error:?}"
        );
        handle.join().unwrap();
        assert_eq!(harness.snapshot().state, ServiceState::Stopping);
        assert_eq!(harness.factory.launch_count(), 1);

        // The actor eventually force-terminates the old session; because the
        // caller already received a timeout, the pending restart must not
        // start a new chain afterwards.
        harness.clock.advance_secs(300);
        let stopped = harness.wait_state(ServiceState::Stopped);
        assert_eq!(stopped.state, ServiceState::Stopped);
        let snapshot = wait_until("actor settled after abandoned restart".into(), || {
            service.snapshot(&registration_id).ok().flatten()
        });
        assert_eq!(snapshot.state, ServiceState::Stopped);
        assert_eq!(
            harness.factory.launch_count(),
            1,
            "abandoned restart must not start after the caller saw a failure"
        );
        assert_eq!(sessions(&harness.env.db).len(), 1);
        assert_eq!(chains(&harness.env.db).len(), 1);
        assert!(
            harness.notifications().is_empty(),
            "abandoned manual restart must not notify as failure"
        );
        let rows = sessions(&harness.env.db);
        assert_eq!(text(&rows[0], "state"), "stopped");
        assert_eq!(
            harness.factory.cancel_reasons(&session_a),
            vec![CancelReason::Restart]
        );
    }

    #[test]
    fn restart_timeout_wins_direct_path_before_actor_claims() {
        let harness = Harness::new_with_wait_budget(
            "timeout-direct",
            policy_with(true, 1, &[60]),
            StdDuration::from_millis(80),
        );
        let service = harness.service.clone();
        let registration_id = harness.registration_id.clone();
        let first = service
            .start(&registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session0 = first.session_id.unwrap();
        harness.factory.exit(&session0, 1);
        harness.wait_state(ServiceState::WaitingRestart);

        // Deterministic barrier: the direct WaitingRestart branch emits its
        // stopping projection before claiming the restart. Block there until
        // the short caller budget has elapsed.
        let (hook_entered_tx, hook_entered_rx) = mpsc::channel();
        let (hook_release_tx, hook_release_rx) = mpsc::channel();
        let hook_release_rx = Mutex::new(hook_release_rx);
        service.set_test_event_hook(Arc::new(move |event| {
            if matches!(event, ServiceSupervisorEvent::Stopped { .. }) {
                let _ = hook_entered_tx.send(());
                let _ = hook_release_rx.lock().unwrap().recv();
            }
        }));
        let (result_rx, handle) = spawn_restart(service.clone(), registration_id.clone());
        hook_entered_rx
            .recv_timeout(StdDuration::from_secs(2))
            .expect("actor reached stopping projection before claim");
        let error = result_rx
            .recv_timeout(StdDuration::from_secs(2))
            .expect("restart timeout result")
            .unwrap_err();
        assert!(
            error.message.contains("timed out"),
            "expected timeout to win, got {error:?}"
        );
        handle.join().unwrap();
        hook_release_tx.send(()).unwrap();
        let snapshot = wait_until("actor settled after direct timeout".into(), || {
            service.snapshot(&registration_id).ok().flatten()
        });
        assert_eq!(snapshot.state, ServiceState::Stopped);
        assert_eq!(
            harness.factory.launch_count(),
            1,
            "timeout must win before any new chain can start"
        );
        assert_eq!(sessions(&harness.env.db).len(), 1);
        assert_eq!(chains(&harness.env.db).len(), 1);
        assert_eq!(text(&chains(&harness.env.db)[0], "state"), "cancelled");
        assert_eq!(text(&sessions(&harness.env.db)[0], "state"), "stopped");
    }

    #[test]
    fn restart_claimed_before_timeout_direct_returns_actual_start() {
        let harness = Harness::new_with_wait_budget(
            "claimed-direct",
            base_policy(),
            StdDuration::from_millis(500),
        );
        let service = harness.service.clone();
        let registration_id = harness.registration_id.clone();
        let first = service
            .start(&registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session0 = first.session_id.unwrap();
        let chain0 = first.recovery_chain_id.unwrap();
        service.stop(&registration_id).unwrap();
        harness.factory.exit(&session0, 0);
        harness.wait_state(ServiceState::Stopped);

        let (entered_rx, release_tx) = harness.factory.block_next_launch();
        let (result_rx, handle) = spawn_restart(service.clone(), registration_id.clone());
        entered_rx
            .recv_timeout(StdDuration::from_secs(5))
            .expect("actor claimed the restart and reached launch");
        assert!(
            result_rx
                .recv_timeout(StdDuration::from_millis(700))
                .is_err(),
            "after claiming, the caller must wait for the actual result instead of returning a false timeout"
        );
        release_tx.send(()).unwrap();
        let restarted = result_rx
            .recv_timeout(StdDuration::from_secs(2))
            .expect("actual restart result")
            .expect("restart succeeds");
        handle.join().unwrap();
        assert_eq!(restarted.state, ServiceState::Starting);
        let session1 = restarted.session_id.clone().unwrap();
        let chain1 = restarted.recovery_chain_id.clone().unwrap();
        assert_ne!(session0, session1);
        assert_ne!(chain0, chain1);
        assert_eq!(harness.factory.launch_count(), 2);
        assert_eq!(sessions(&harness.env.db).len(), 2);
        assert_eq!(chains(&harness.env.db).len(), 2);
        let snapshot = wait_until("claimed direct restart settled".into(), || {
            service.snapshot(&registration_id).ok().flatten()
        });
        assert_eq!(snapshot.state, ServiceState::Starting);
        assert_eq!(snapshot.session_id.as_deref(), Some(session1.as_str()));
        assert_eq!(harness.factory.launch_count(), 2, "no duplicate launch");

        service.stop(&registration_id).unwrap();
        harness.factory.exit(&session1, 0);
        harness.wait_state(ServiceState::Stopped);
    }

    #[test]
    fn restart_claimed_before_timeout_delayed_returns_actual_start() {
        let mut policy = base_policy();
        policy.stop_grace_seconds = 300;
        let harness =
            Harness::new_with_wait_budget("claimed-delayed", policy, StdDuration::from_millis(500));
        let service = harness.service.clone();
        let registration_id = harness.registration_id.clone();
        let first = service
            .start(&registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session0 = first.session_id.unwrap();
        let chain0 = first.recovery_chain_id.unwrap();
        harness
            .factory
            .emit_ready(&session0, "http://127.0.0.1:7100");
        harness.wait_state(ServiceState::Ready);

        let (entered_rx, release_tx) = harness.factory.block_next_launch();
        let (result_rx, handle) = spawn_restart(service.clone(), registration_id.clone());
        wait_until("delayed restart stopping".into(), || {
            let snapshot = service.snapshot(&registration_id).unwrap().unwrap();
            let reasons = harness.factory.cancel_reasons(&session0);
            if snapshot.state == ServiceState::Stopping && reasons.contains(&CancelReason::Restart)
            {
                Some(())
            } else {
                None
            }
        });
        harness.clock.advance_secs(300);
        entered_rx
            .recv_timeout(StdDuration::from_secs(5))
            .expect("actor claimed the delayed restart and reached launch");
        assert!(
            result_rx
                .recv_timeout(StdDuration::from_millis(700))
                .is_err(),
            "after claiming the delayed restart, the caller must wait for the actual result"
        );
        release_tx.send(()).unwrap();
        let restarted = result_rx
            .recv_timeout(StdDuration::from_secs(2))
            .expect("actual delayed restart result")
            .expect("delayed restart succeeds");
        handle.join().unwrap();
        assert_eq!(restarted.state, ServiceState::Starting);
        let session1 = restarted.session_id.clone().unwrap();
        let chain1 = restarted.recovery_chain_id.clone().unwrap();
        assert_ne!(session0, session1);
        assert_ne!(chain0, chain1);
        assert_eq!(harness.factory.launch_count(), 2);
        let rows = sessions(&harness.env.db);
        assert_eq!(rows.len(), 2);
        assert_eq!(text(&rows[0], "state"), "stopped");
        assert_eq!(text(&rows[1], "state"), "starting");
        assert_eq!(chains(&harness.env.db).len(), 2);
        let snapshot = wait_until("claimed delayed restart settled".into(), || {
            service.snapshot(&registration_id).ok().flatten()
        });
        assert_eq!(snapshot.state, ServiceState::Starting);
        assert_eq!(snapshot.session_id.as_deref(), Some(session1.as_str()));
        assert_eq!(harness.factory.launch_count(), 2, "no duplicate launch");

        service.stop(&registration_id).unwrap();
        harness.factory.exit(&session1, 0);
        harness.wait_state(ServiceState::Stopped);
    }

    #[test]
    fn restart_persist_failure_propagates_actual_error_direct() {
        let harness = Harness::new("persist-fail-direct", base_policy());
        let service = harness.service.clone();
        let registration_id = harness.registration_id.clone();
        let first = service
            .start(&registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session0 = first.session_id.unwrap();
        service.stop(&registration_id).unwrap();
        harness.factory.exit(&session0, 0);
        harness.wait_state(ServiceState::Stopped);
        harness
            .env
            .db
            .with_write_txn(|tx| {
                tx.execute_batch(
                    "CREATE TRIGGER fail_service_restart_activity
                     BEFORE INSERT ON activities
                     WHEN NEW.kind = 'service_starting'
                     BEGIN SELECT RAISE(ABORT, 'restart activity failure'); END;",
                )?;
                Ok(())
            })
            .unwrap();
        let before_sessions = sessions(&harness.env.db).len();
        let before_chains = chains(&harness.env.db).len();
        let error = service.restart(&registration_id).unwrap_err();
        assert!(
            !error.message.contains("timed out"),
            "persist failure must surface the actual error, got {error:?}"
        );
        assert!(
            error.message.contains("restart activity failure")
                || error.message.contains("failed to persist"),
            "unexpected error {error:?}"
        );
        assert_eq!(harness.factory.launch_count(), 1);
        assert_eq!(sessions(&harness.env.db).len(), before_sessions);
        assert_eq!(chains(&harness.env.db).len(), before_chains);
        let snapshot = harness.snapshot();
        assert_eq!(snapshot.state, ServiceState::Stopped);
        assert!(snapshot.recovery_chain_id.is_none());
    }

    #[test]
    fn delayed_restart_persist_failure_propagates_without_duplicate_start() {
        let harness = Harness::new("persist-fail-delayed", base_policy());
        let service = harness.service.clone();
        let registration_id = harness.registration_id.clone();
        let first = service
            .start(&registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session0 = first.session_id.unwrap();
        harness
            .factory
            .emit_ready(&session0, "http://127.0.0.1:7200");
        harness.wait_state(ServiceState::Ready);
        harness
            .env
            .db
            .with_write_txn(|tx| {
                tx.execute_batch(
                    "CREATE TRIGGER fail_service_restart_activity
                     BEFORE INSERT ON activities
                     WHEN NEW.kind = 'service_starting'
                     BEGIN SELECT RAISE(ABORT, 'restart activity failure'); END;",
                )?;
                Ok(())
            })
            .unwrap();
        let (result_rx, handle) = spawn_restart(service.clone(), registration_id.clone());
        wait_until("delayed persist failure stop".into(), || {
            let snapshot = service.snapshot(&registration_id).unwrap().unwrap();
            let reasons = harness.factory.cancel_reasons(&session0);
            if snapshot.state == ServiceState::Stopping && reasons.contains(&CancelReason::Restart)
            {
                Some(())
            } else {
                None
            }
        });
        harness.factory.exit(&session0, 0);
        let error = result_rx
            .recv_timeout(StdDuration::from_secs(2))
            .expect("delayed persist failure result")
            .unwrap_err();
        handle.join().unwrap();
        assert!(
            !error.message.contains("timed out"),
            "delayed persist failure must surface the actual error, got {error:?}"
        );
        assert!(
            error.message.contains("restart activity failure")
                || error.message.contains("failed to persist"),
            "unexpected error {error:?}"
        );
        assert_eq!(harness.factory.launch_count(), 1);
        assert_eq!(sessions(&harness.env.db).len(), 1);
        assert_eq!(chains(&harness.env.db).len(), 1);
        let snapshot = wait_until("delayed persist failure settled".into(), || {
            service.snapshot(&registration_id).ok().flatten()
        });
        assert_eq!(snapshot.state, ServiceState::Stopped);
        assert!(
            harness.notifications().is_empty(),
            "manual restart persistence failure must not notify as a crash"
        );
        assert_eq!(text(&sessions(&harness.env.db)[0], "state"), "stopped");
    }

    #[test]
    fn direct_restart_claimed_long_launch_block_returns_pending_confirmation() {
        let harness = Harness::new_with_wait_budget(
            "pending-direct",
            base_policy(),
            StdDuration::from_millis(250),
        );
        let service = harness.service.clone();
        let registration_id = harness.registration_id.clone();
        let first = service
            .start(&registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session0 = first.session_id.unwrap();
        service.stop(&registration_id).unwrap();
        harness.factory.exit(&session0, 0);
        harness.wait_state(ServiceState::Stopped);

        let (entered_rx, release_tx) = harness.factory.block_next_launch();
        let (result_rx, handle) = spawn_restart(service.clone(), registration_id.clone());
        entered_rx
            .recv_timeout(StdDuration::from_secs(5))
            .expect("actor claimed and reached launch barrier");
        let started = Instant::now();
        let error = result_rx
            .recv_timeout(StdDuration::from_secs(2))
            .expect("bounded pending result")
            .unwrap_err();
        assert_eq!(
            error.code,
            ServiceErrorCode::RestartAcceptedPendingConfirmation,
            "unexpected error: {error:?}"
        );
        assert!(error.message.contains("accepted"), "{error:?}");
        assert!(error.message.contains("pending"), "{error:?}");
        assert!(
            !error.message.contains("timed out"),
            "pending confirmation must not masquerade as a timeout: {error:?}"
        );
        assert!(
            started.elapsed() < StdDuration::from_secs(2),
            "claimed follow-up wait must be bounded; took {:?}",
            started.elapsed()
        );
        handle.join().unwrap();
        assert_eq!(harness.factory.launch_count(), 1);
        let rows_while_blocked = sessions(&harness.env.db);
        assert_eq!(rows_while_blocked.len(), 2);
        let session1 = text(&rows_while_blocked[1], "id");
        assert_eq!(text(&rows_while_blocked[1], "state"), "starting");
        assert!(rows_while_blocked[1]["pid"].is_null());

        release_tx.send(()).unwrap();
        wait_until("late direct start completes".into(), || {
            let rows = sessions(&harness.env.db);
            if harness.factory.launch_count() == 2
                && rows.len() == 2
                && rows[1]["pid"].as_i64().is_some()
            {
                Some(())
            } else {
                None
            }
        });
        let snapshot = wait_until("late direct snapshot".into(), || {
            service
                .snapshot(&registration_id)
                .ok()
                .flatten()
                .filter(|snapshot| snapshot.state == ServiceState::Starting)
        });
        assert_eq!(snapshot.session_id.as_deref(), Some(session1.as_str()));
        assert_eq!(chains(&harness.env.db).len(), 2);
        assert_eq!(harness.factory.launch_count(), 2, "no duplicate launch");
        service.stop(&registration_id).unwrap();
        harness.factory.exit(&session1, 0);
        harness.wait_state(ServiceState::Stopped);
    }

    #[test]
    fn delayed_restart_claimed_long_persist_block_returns_pending_confirmation() {
        let mut policy = base_policy();
        policy.stop_grace_seconds = 300;
        let harness =
            Harness::new_with_wait_budget("pending-delayed", policy, StdDuration::from_millis(500));
        let service = harness.service.clone();
        let registration_id = harness.registration_id.clone();
        let first = service
            .start(&registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session0 = first.session_id.unwrap();
        harness
            .factory
            .emit_ready(&session0, "http://127.0.0.1:7300");
        harness.wait_state(ServiceState::Ready);

        let (persist_entered_tx, persist_entered_rx) = mpsc::channel();
        let (persist_release_tx, persist_release_rx) = mpsc::channel();
        let persist_release_rx = Mutex::new(persist_release_rx);
        service.set_test_persist_hook(Arc::new(move |_request| {
            let _ = persist_entered_tx.send(());
            let _ = persist_release_rx.lock().unwrap().recv();
        }));
        let (result_rx, handle) = spawn_restart(service.clone(), registration_id.clone());
        wait_until("delayed pending restart stopping".into(), || {
            let snapshot = service.snapshot(&registration_id).unwrap().unwrap();
            let reasons = harness.factory.cancel_reasons(&session0);
            if snapshot.state == ServiceState::Stopping && reasons.contains(&CancelReason::Restart)
            {
                Some(())
            } else {
                None
            }
        });
        harness.clock.advance_secs(300);
        persist_entered_rx
            .recv_timeout(StdDuration::from_secs(5))
            .expect("actor claimed delayed restart and blocked in persistence");
        let started = Instant::now();
        let error = result_rx
            .recv_timeout(StdDuration::from_secs(3))
            .expect("bounded pending result")
            .unwrap_err();
        assert_eq!(
            error.code,
            ServiceErrorCode::RestartAcceptedPendingConfirmation,
            "unexpected delayed pending error: {error:?}"
        );
        assert!(!error.message.contains("timed out"), "{error:?}");
        assert!(
            started.elapsed() < StdDuration::from_secs(2),
            "claimed delayed follow-up wait must be bounded; took {:?}",
            started.elapsed()
        );
        handle.join().unwrap();
        assert_eq!(harness.factory.launch_count(), 1);
        assert_eq!(sessions(&harness.env.db).len(), 1);
        assert_eq!(chains(&harness.env.db).len(), 1);

        persist_release_tx.send(()).unwrap();
        wait_until("late delayed start completes".into(), || {
            let rows = sessions(&harness.env.db);
            if harness.factory.launch_count() == 2 && rows.len() == 2 {
                Some(())
            } else {
                None
            }
        });
        let rows = sessions(&harness.env.db);
        assert_eq!(text(&rows[0], "state"), "stopped");
        assert_eq!(text(&rows[1], "state"), "starting");
        assert_eq!(text(&rows[1], "trigger_type"), "restart");
        let session1 = text(&rows[1], "id");
        let snapshot = wait_until("late delayed snapshot".into(), || {
            service
                .snapshot(&registration_id)
                .ok()
                .flatten()
                .filter(|snapshot| snapshot.state == ServiceState::Starting)
        });
        assert_eq!(snapshot.session_id.as_deref(), Some(session1.as_str()));
        assert_eq!(chains(&harness.env.db).len(), 2);
        assert_eq!(harness.factory.launch_count(), 2, "no duplicate launch");
        service.stop(&registration_id).unwrap();
        harness.factory.exit(&session1, 0);
        harness.wait_state(ServiceState::Stopped);
    }

    #[test]
    fn shutdown_while_launch_blocked_returns_bounded_and_reclaims_late_process_and_context() {
        let harness = Harness::new_with_wait_budget(
            "shutdown-launch",
            base_policy(),
            StdDuration::from_millis(250),
        );
        let Harness {
            env,
            _pkg,
            registration_id,
            clock: _clock,
            factory,
            notifications,
            service,
        } = harness;
        let first = service
            .start(&registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session0 = first.session_id.unwrap();
        service.stop(&registration_id).unwrap();
        factory.exit(&session0, 0);
        wait_until("pre-shutdown stopped".into(), || {
            let snapshot = service.snapshot(&registration_id).ok().flatten();
            if snapshot.map(|snapshot| snapshot.state) == Some(ServiceState::Stopped) {
                Some(())
            } else {
                None
            }
        });

        let (entered_rx, release_tx) = factory.block_next_launch();
        let (result_rx, done_rx, handle) = spawn_restart_and_drop(service, registration_id.clone());
        entered_rx
            .recv_timeout(StdDuration::from_secs(5))
            .expect("actor blocked in factory launch");
        let error = result_rx
            .recv_timeout(StdDuration::from_secs(2))
            .expect("bounded pending result")
            .unwrap_err();
        assert_eq!(
            error.code,
            ServiceErrorCode::RestartAcceptedPendingConfirmation,
            "unexpected error: {error:?}"
        );
        // The restart thread now drops the last ServiceService; Drop must not
        // wait indefinitely for the actor still blocked in factory.launch.
        let drop_started = Instant::now();
        if done_rx.recv_timeout(StdDuration::from_secs(2)).is_err() {
            let _ = release_tx.send(());
            let _ = handle.join();
            panic!("Drop must be bounded while launch is blocked");
        }
        handle.join().unwrap();
        assert!(
            drop_started.elapsed() < StdDuration::from_secs(2),
            "Drop must be bounded while launch is blocked; took {:?}",
            drop_started.elapsed()
        );
        assert_eq!(factory.launch_count(), 1);
        let rows = sessions(&env.db);
        assert_eq!(rows.len(), 2);
        let session1 = text(&rows[1], "id");
        assert_eq!(text(&rows[1], "state"), "starting");
        let run_dir = env.data_dir.join("runs").join(&session1);
        assert!(
            run_dir.join("context.json").is_file(),
            "context exists while launch barrier is held"
        );

        // Releasing the barrier returns a late process handle; the actor must
        // terminate it, scrub its context and never publish a running session.
        release_tx.send(()).unwrap();
        wait_until("late process reclaimed and context scrubbed".into(), || {
            let rows = sessions(&env.db);
            let last_state = rows.last().map(|row| text(row, "state"));
            let process_reclaimed = factory.launch_count() == 2 && {
                let process = factory.latest();
                let state = process.state.lock().unwrap();
                state.exited && state.forced
            };
            if last_state.as_deref() == Some("stopped") && process_reclaimed && !run_dir.exists() {
                Some(())
            } else {
                None
            }
        });
        assert_eq!(factory.launch_count(), 2);
        assert_eq!(text(&sessions(&env.db)[1], "state"), "stopped");
        assert!(!run_dir.exists(), "late context must be scrubbed");
        assert!(notifications.lock().unwrap().is_empty());
    }

    #[test]
    fn shutdown_while_persist_blocked_returns_bounded_and_cleans_late_session() {
        let harness = Harness::new_with_wait_budget(
            "shutdown-persist",
            base_policy(),
            StdDuration::from_millis(300),
        );
        let Harness {
            env,
            _pkg,
            registration_id,
            clock: _clock,
            factory,
            notifications,
            service,
        } = harness;
        let first = service
            .start(&registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session0 = first.session_id.unwrap();
        service.stop(&registration_id).unwrap();
        factory.exit(&session0, 0);
        wait_until("pre-shutdown persist stopped".into(), || {
            let snapshot = service.snapshot(&registration_id).ok().flatten();
            if snapshot.map(|snapshot| snapshot.state) == Some(ServiceState::Stopped) {
                Some(())
            } else {
                None
            }
        });

        let (persist_entered_tx, persist_entered_rx) = mpsc::channel();
        let (persist_release_tx, persist_release_rx) = mpsc::channel();
        let persist_release_rx = Mutex::new(persist_release_rx);
        service.set_test_persist_hook(Arc::new(move |_request| {
            let _ = persist_entered_tx.send(());
            let _ = persist_release_rx.lock().unwrap().recv();
        }));
        let (result_rx, done_rx, handle) = spawn_restart_and_drop(service, registration_id.clone());
        persist_entered_rx
            .recv_timeout(StdDuration::from_secs(5))
            .expect("actor blocked in persistence");
        let error = result_rx
            .recv_timeout(StdDuration::from_secs(2))
            .expect("bounded pending result")
            .unwrap_err();
        assert_eq!(
            error.code,
            ServiceErrorCode::RestartAcceptedPendingConfirmation,
            "unexpected error: {error:?}"
        );
        let drop_started = Instant::now();
        if done_rx.recv_timeout(StdDuration::from_secs(2)).is_err() {
            let _ = persist_release_tx.send(());
            let _ = handle.join();
            panic!("Drop must be bounded while persistence is blocked");
        }
        handle.join().unwrap();
        assert!(
            drop_started.elapsed() < StdDuration::from_secs(2),
            "Drop must be bounded while persistence is blocked; took {:?}",
            drop_started.elapsed()
        );
        assert_eq!(sessions(&env.db).len(), 1);
        assert_eq!(chains(&env.db).len(), 1);
        assert_eq!(factory.launch_count(), 1);

        persist_release_tx.send(()).unwrap();
        wait_until("late persisted session cleaned".into(), || {
            let rows = sessions(&env.db);
            if rows.len() == 2
                && text(&rows[1], "state") == "stopped"
                && factory.launch_count() == 1
                && chains(&env.db).len() == 2
            {
                Some(())
            } else {
                None
            }
        });
        let rows = sessions(&env.db);
        let session1 = text(&rows[1], "id");
        let run_dir = env.data_dir.join("runs").join(&session1);
        assert_eq!(text(&rows[1], "state"), "stopped");
        assert!(!run_dir.exists(), "no late context may remain");
        assert_eq!(
            factory.launch_count(),
            1,
            "no process may launch after shutdown"
        );
        assert!(notifications.lock().unwrap().is_empty());
    }

    #[test]
    fn shutdown_during_finish_consumes_pending_exit_once_and_cleans_context() {
        let harness = Harness::new_with_wait_budget(
            "shutdown-finish-race",
            base_policy(),
            StdDuration::from_millis(150),
        );
        let Harness {
            env,
            _pkg,
            registration_id,
            clock: _clock,
            factory,
            notifications,
            service,
        } = harness;
        let first = service
            .start(&registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session0 = first.session_id.unwrap();
        factory.emit_ready(&session0, "http://127.0.0.1:7601");
        wait_until_within(
            "ready before finish race".into(),
            StdDuration::from_secs(3),
            || {
                let snapshot = service.snapshot(&registration_id).ok().flatten();
                if snapshot.map(|snapshot| snapshot.state) == Some(ServiceState::Ready) {
                    Some(())
                } else {
                    None
                }
            },
        );
        let run_dir = env.data_dir.join("runs").join(&session0);
        assert!(run_dir.join("context.json").is_file());
        // Leave a pending restart behind: the short caller budget abandons it
        // while the old session is stopping.
        let restart_error = service.restart(&registration_id).unwrap_err();
        assert!(
            restart_error.message.contains("timed out"),
            "unexpected restart error: {restart_error:?}"
        );
        wait_until_within(
            "old session stopping".into(),
            StdDuration::from_secs(3),
            || {
                let snapshot = service.snapshot(&registration_id).ok().flatten();
                if snapshot.map(|snapshot| snapshot.state) == Some(ServiceState::Stopping) {
                    Some(())
                } else {
                    None
                }
            },
        );

        let process = factory.process(&session0);
        let (finish_entered_rx, finish_release_tx) = block_process_termination(&process);
        factory.exit(&session0, 0);
        finish_entered_rx
            .recv_timeout(StdDuration::from_secs(5))
            .expect("actor blocked in finish");
        let drop_started = Instant::now();
        drop(service);
        assert!(
            drop_started.elapsed() < StdDuration::from_secs(1),
            "Drop must stay bounded while finish is blocked; took {:?}",
            drop_started.elapsed()
        );
        finish_release_tx.send(()).unwrap();

        wait_until_within(
            "shutdown finish cleanup".into(),
            StdDuration::from_secs(3),
            || {
                let rows = sessions(&env.db);
                let last = rows.last()?;
                let kinds = activity_kinds(&env.db);
                let stopped_count = kinds
                    .iter()
                    .filter(|kind| *kind == "service_stopped")
                    .count();
                if text(last, "state") == "stopped"
                    && last["exit_code"].as_i64() == Some(0)
                    && stopped_count == 1
                    && !run_dir.exists()
                {
                    Some(())
                } else {
                    None
                }
            },
        );
        let rows = sessions(&env.db);
        assert_eq!(rows.len(), 1);
        assert_eq!(text(&rows[0], "state"), "stopped");
        assert_eq!(rows[0]["exit_code"].as_i64(), Some(0));
        assert!(!run_dir.exists(), "context must be scrubbed");
        assert_eq!(chains(&env.db).len(), 1);
        assert_eq!(factory.launch_count(), 1, "no new chain may start");
        let kinds = activity_kinds(&env.db);
        assert_eq!(
            kinds
                .iter()
                .filter(|kind| *kind == "service_stopped")
                .count(),
            1,
            "pending exit must be projected exactly once: {kinds:?}"
        );
        for forbidden in [
            "service_crashed",
            "service_start_failed",
            "service_restarting",
            "service_restart_scheduled",
        ] {
            assert!(
                !kinds.iter().any(|kind| kind == forbidden),
                "shutdown must not project {forbidden}: {kinds:?}"
            );
        }
        let stopped_activity = activities(&env.db)
            .into_iter()
            .find(|row| text(row, "kind") == "service_stopped")
            .unwrap();
        let payload: Value =
            serde_json::from_str(stopped_activity["payload_json"].as_str().unwrap()).unwrap();
        assert_eq!(payload["exitCode"].as_i64(), Some(0));
        assert!(notifications.lock().unwrap().is_empty());
        assert_eq!(
            factory.cancel_reasons(&session0),
            vec![CancelReason::Restart]
        );
    }

    #[test]
    fn shutdown_during_force_terminate_consumes_pending_exit_and_cleans_context() {
        let mut policy = base_policy();
        policy.stop_grace_seconds = 300;
        let harness = Harness::new_with_wait_budget(
            "shutdown-force-race",
            policy,
            StdDuration::from_millis(150),
        );
        let Harness {
            env,
            _pkg,
            registration_id,
            clock,
            factory,
            notifications,
            service,
        } = harness;
        let first = service
            .start(&registration_id, ServiceTrigger::Manual)
            .unwrap();
        let session0 = first.session_id.unwrap();
        factory.emit_ready(&session0, "http://127.0.0.1:7701");
        wait_until_within(
            "ready before force race".into(),
            StdDuration::from_secs(3),
            || {
                let snapshot = service.snapshot(&registration_id).ok().flatten();
                if snapshot.map(|snapshot| snapshot.state) == Some(ServiceState::Ready) {
                    Some(())
                } else {
                    None
                }
            },
        );
        let run_dir = env.data_dir.join("runs").join(&session0);
        assert!(run_dir.join("context.json").is_file());

        let process = factory.process(&session0);
        let (force_entered_rx, force_release_tx) = block_process_termination(&process);
        let stopping = service.stop(&registration_id).unwrap();
        assert_eq!(stopping.state, ServiceState::Stopping);
        clock.advance_secs(300);
        force_entered_rx
            .recv_timeout(StdDuration::from_secs(5))
            .expect("actor blocked in force_terminate");
        let drop_started = Instant::now();
        drop(service);
        assert!(
            drop_started.elapsed() < StdDuration::from_secs(1),
            "Drop must stay bounded while force_terminate is blocked; took {:?}",
            drop_started.elapsed()
        );
        force_release_tx.send(()).unwrap();

        let expected_code = JOB_TERMINATED_EXIT_CODE as i64;
        wait_until_within(
            "shutdown force cleanup".into(),
            StdDuration::from_secs(3),
            || {
                let rows = sessions(&env.db);
                let last = rows.last()?;
                let kinds = activity_kinds(&env.db);
                let stopped_count = kinds
                    .iter()
                    .filter(|kind| *kind == "service_stopped")
                    .count();
                if text(last, "state") == "stopped"
                    && last["exit_code"].as_i64() == Some(expected_code)
                    && stopped_count == 1
                    && !run_dir.exists()
                {
                    Some(())
                } else {
                    None
                }
            },
        );
        let rows = sessions(&env.db);
        assert_eq!(rows.len(), 1);
        assert_eq!(text(&rows[0], "state"), "stopped");
        assert_eq!(rows[0]["exit_code"].as_i64(), Some(expected_code));
        assert!(!run_dir.exists(), "context must be scrubbed");
        assert_eq!(chains(&env.db).len(), 1);
        assert_eq!(factory.launch_count(), 1, "no new chain may start");
        let kinds = activity_kinds(&env.db);
        assert_eq!(
            kinds
                .iter()
                .filter(|kind| *kind == "service_stopped")
                .count(),
            1,
            "forced exit must be projected exactly once: {kinds:?}"
        );
        assert!(!kinds.iter().any(|kind| kind == "service_crashed"));
        assert!(!kinds.iter().any(|kind| kind == "service_start_failed"));
        assert!(!kinds.iter().any(|kind| kind == "service_restarting"));
        let stopped_activity = activities(&env.db)
            .into_iter()
            .find(|row| text(row, "kind") == "service_stopped")
            .unwrap();
        let payload: Value =
            serde_json::from_str(stopped_activity["payload_json"].as_str().unwrap()).unwrap();
        assert_eq!(payload["exitCode"].as_i64(), Some(expected_code));
        assert!(notifications.lock().unwrap().is_empty());
        assert_eq!(factory.cancel_reasons(&session0), vec![CancelReason::User]);
    }

    #[test]
    fn spawn_failure_is_classified_as_start_failed_and_scrubs_context() {
        let harness = Harness::new("spawn-fail", base_policy());
        harness.factory.set_fail_launches(true);
        let started = harness
            .service
            .start(&harness.registration_id, ServiceTrigger::Manual)
            .unwrap();
        assert_eq!(started.state, ServiceState::StartFailed);
        let session_id = started.session_id.clone().unwrap();
        let row = &sessions(&harness.env.db)[0];
        assert_eq!(text(row, "state"), "start_failed");
        assert!(row["summary"]
            .as_str()
            .unwrap_or("")
            .contains("fake spawn failure"));
        assert!(activity_kinds(&harness.env.db).contains(&"service_start_failed".to_string()));
        let context_path = harness
            .env
            .data_dir
            .join("runs")
            .join(&session_id)
            .join("context.json");
        assert!(
            !context_path.exists(),
            "failed launch must not leave context.json"
        );
        let notifications = harness.notifications();
        assert_eq!(notifications.len(), 1);
        assert_eq!(
            notifications[0].kind,
            RecoveryNotificationKind::FailureRetained
        );
    }
}
