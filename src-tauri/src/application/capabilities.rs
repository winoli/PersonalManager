//! Shared capability application service used by the Tauri bridge, the
//! loopback HTTP API and the MCP server (doc/01 搂6.12, doc/02 搂19.3,
//! doc/03 搂28鈥撀?0).
//!
//! No state machine is duplicated here: task requests/executions are owned by
//! `TaskService`, service lifecycle by `ServiceService`, model governance and
//! control-plane rate limiting by `AiGateway`, and execution watch
//! subscriptions by `RequestWatch`. This layer authenticates external callers,
//! enforces the per-registration ACL/ownership rules, maps shared DTOs and
//! appends sanitized `gateway_audit_ledger` summaries.

mod acl;
mod audit;
mod services;
mod tasks;
mod watch;

#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;

pub use acl::{
    CapabilityCaller, CapabilityError, CapabilityErrorCode, CapabilityTarget,
    GatewayTaskAuthorizer, ServiceControlReceipt, TaskRunReceipt,
};

use crate::application::ai_gateway::{AiGateway, GatewayEntryType, PrincipalType};
use crate::application::request_repository::{
    Principal, PrincipalType as RequestPrincipalType, TriggerType,
};
use crate::application::request_watch::{RequestWatch, WatchAuthorizer};
use crate::application::service_service::ServiceService;
use crate::application::task_service::{Clock, TaskService};
use crate::infrastructure::db::{Database, ReadRow};
use crate::runtime::service_supervisor::ServiceTrigger;
use acl::CapabilityWatchAuthorizer;
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

#[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
pub const MAX_INPUT_ROOTS: usize = 32;
pub const RESULT_PAGE_LIMIT: usize = 50;

// ---------------------------------------------------------------------------
// Shared helpers / DTO plumbing
// ---------------------------------------------------------------------------

fn row_text(row: &ReadRow, key: &str) -> String {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn row_i64(row: &ReadRow, key: &str) -> i64 {
    row.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn row_flag(row: &ReadRow, key: &str) -> bool {
    row_i64(row, key) != 0
}

fn format_ts(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn sanitize_audit_text(text: &str, max: usize) -> String {
    let cleaned: String = text
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= max {
        trimmed.to_string()
    } else {
        trimmed.chars().take(max).collect()
    }
}

fn caller_principal(caller: &CapabilityCaller) -> Principal {
    let principal_type = match caller.principal_type {
        PrincipalType::ExternalCaller => RequestPrincipalType::ExternalCaller,
        PrincipalType::Plugin => RequestPrincipalType::Plugin,
    };
    Principal::new(principal_type, caller.caller_id.clone())
}

fn trigger_type_for(caller: &CapabilityCaller) -> TriggerType {
    match caller.principal_type {
        PrincipalType::Plugin => TriggerType::Plugin,
        PrincipalType::ExternalCaller => match caller.entry_type {
            GatewayEntryType::Mcp => TriggerType::Mcp,
            _ => TriggerType::Api,
        },
    }
}

fn service_trigger_for(caller: &CapabilityCaller) -> ServiceTrigger {
    match caller.principal_type {
        PrincipalType::Plugin => ServiceTrigger::Plugin {
            plugin_id: caller.caller_id.clone(),
            plugin_name: caller.name.clone(),
        },
        PrincipalType::ExternalCaller => match caller.entry_type {
            GatewayEntryType::Mcp => ServiceTrigger::Mcp {
                caller_id: caller.caller_id.clone(),
                caller_name: caller.name.clone(),
            },
            _ => ServiceTrigger::Api {
                caller_id: caller.caller_id.clone(),
                caller_name: caller.name.clone(),
            },
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GatewayCapabilityKind {
    Read,
    Trigger,
    Stop,
    Restart,
}

// ---------------------------------------------------------------------------
// CapabilitiesService
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct CapabilitiesService {
    db: Arc<Database>,
    clock: Arc<dyn Clock>,
    tasks: TaskService,
    services: ServiceService,
    ai_gateway: AiGateway,
    watch: RequestWatch,
    mounts: Arc<Mutex<HashSet<String>>>,
    streams: Arc<Mutex<HashMap<String, HashSet<String>>>>,
}

impl CapabilitiesService {
    pub fn new(
        db: Arc<Database>,
        clock: Arc<dyn Clock>,
        tasks: TaskService,
        services: ServiceService,
        ai_gateway: AiGateway,
    ) -> Self {
        let authorizer: Arc<dyn WatchAuthorizer> = Arc::new(CapabilityWatchAuthorizer {
            db: db.clone(),
        });
        let watch = RequestWatch::new(tasks.clone(), authorizer, clock.clone());
        Self {
            db,
            clock,
            tasks,
            services,
            ai_gateway,
            watch,
            mounts: Arc::new(Mutex::new(HashSet::new())),
            streams: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn database(&self) -> Arc<Database> {
        self.db.clone()
    }

    pub fn tasks(&self) -> TaskService {
        self.tasks.clone()
    }

    pub fn services(&self) -> ServiceService {
        self.services.clone()
    }

    pub fn ai_gateway(&self) -> AiGateway {
        self.ai_gateway.clone()
    }

    pub fn request_watch(&self) -> RequestWatch {
        self.watch.clone()
    }
}
