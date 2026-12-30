//! Service subdomain types: public DTOs/components, target loading and
//! notification/session helpers shared by the sibling modules.

use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::application::ai_gateway::AiGateway;
use crate::application::registration_service::ServicePolicy;
use crate::domain::service_state::ServiceState;
use crate::infrastructure::db::{Database, DbError};
use crate::protocol::context_builder::{ExternalCaller, TriggerInput};
use crate::protocol::manifest_loader::HostSupport;
use crate::runtime::service_supervisor::{
    ProcessServiceFactory, RecoveryNotificationKind, ServiceClock, ServiceProcessFactory,
    ServiceRunRequest, ServiceSupervisorEvent, ServiceTrigger, SupervisorPolicy,
    SystemServiceClock,
};
// ---------------------------------------------------------------------------
// Service definition target
// ---------------------------------------------------------------------------

pub(super) struct ServiceTarget {
    pub(super) service_id: String,
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub(super) registration_id: String,
    pub(super) display_name: String,
    pub(super) package_path: String,
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub(super) auto_start: bool,
    pub(super) available: bool,
    pub(super) trusted: bool,
    pub(super) removed_at: Option<String>,
    pub(super) policy: ServicePolicy,
}

impl ServiceTarget {
    pub(super) fn is_runnable(&self) -> bool {
        self.available && self.trusted && self.removed_at.is_none()
    }
}

pub(super) fn load_service_target(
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

pub(super) fn supervisor_policy(policy: &ServicePolicy) -> SupervisorPolicy {
    SupervisorPolicy {
        ready_timeout_seconds: policy.ready_timeout_seconds,
        max_restarts: policy.max_restarts,
        backoff_seconds: policy.restart_backoff_seconds.clone(),
        auto_restart_enabled: policy.auto_restart_enabled,
        stable_reset_seconds: policy.stable_reset_seconds,
        stop_grace_seconds: policy.stop_grace_seconds,
    }
}

pub(super) fn format_ts(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

pub(super) fn service_state_str(state: ServiceState) -> &'static str {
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

pub(super) fn stop_mode_str(mode: process_supervisor::StopMode) -> &'static str {
    match mode {
        process_supervisor::StopMode::Natural => "natural",
        process_supervisor::StopMode::Graceful => "graceful",
        process_supervisor::StopMode::Terminated => "terminated",
    }
}

use crate::runtime::process_supervisor;

pub(super) fn service_trigger_input(trigger: &ServiceTrigger) -> TriggerInput {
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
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

pub(super) struct ServiceHostContext {
    pub(super) db: Arc<Database>,
    pub(super) data_dir: PathBuf,
    pub(super) host: HostSupport,
    pub(super) clock: Arc<dyn ServiceClock>,
    pub(super) factory: Arc<dyn ServiceProcessFactory>,
    pub(super) ai_gateway: Option<AiGateway>,
    pub(super) wait_budget: Option<StdDuration>,
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub(super) event_hook: Mutex<Option<ServiceEventHook>>,
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub(super) persist_hook: Mutex<Option<ServicePersistHook>>,
    pub(super) listeners: Mutex<Vec<(u64, ServiceNotificationListener)>>,
    pub(super) next_listener_id: AtomicU64,
}

impl ServiceHostContext {
    pub(super) fn emit_notification(&self, request: ServiceNotificationRequest) {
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
