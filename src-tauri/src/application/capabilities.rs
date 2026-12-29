//! Shared capability application service used by the Tauri bridge, the
//! loopback HTTP API and the MCP server (doc/01 §6.12, doc/02 §19.3,
//! doc/03 §28–§30).
//!
//! No state machine is duplicated here: task requests/executions are owned by
//! `TaskService`, service lifecycle by `ServiceService`, model governance and
//! control-plane rate limiting by `AiGateway`, and execution watch
//! subscriptions by `RequestWatch`. This layer authenticates external callers,
//! enforces the per-registration ACL/ownership rules, maps shared DTOs and
//! appends sanitized `gateway_audit_ledger` summaries.
#![allow(dead_code)]

use crate::application::ai_gateway::{
    AiGateway, AiGatewayError, AiGatewayErrorCode, GatewayEntryType, GatewayPrincipal,
    PrincipalType,
};
use crate::application::request_repository::{
    Principal, PrincipalType as RequestPrincipalType, TriggerType,
};
use crate::domain::request_state::RequestOutcome;
use crate::application::request_watch::{
    RequestWatch, WatchAccess, WatchAuthorizer, WatchCaller, WatchCallback, WatchError,
    WatchErrorCode, WatchHandle,
};
use crate::application::service_service::{ServiceError, ServiceErrorCode, ServiceService};
use crate::application::task_service::{
    Clock, ExecutionSnapshot, TaskAuthorizer, TaskError, TaskErrorCode, TaskService,
};
use crate::domain::types::ExecutionState;
use crate::infrastructure::db::{Database, DbError, ReadRow};
use crate::runtime::service_supervisor::ServiceTrigger;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Instant;

pub const MAX_INPUT_ROOTS: usize = 32;
pub const RESULT_PAGE_LIMIT: usize = 50;

// ---------------------------------------------------------------------------
// Errors / caller / DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapabilityErrorCode {
    Unauthorized,
    Forbidden,
    AclDenied,
    InvalidArgument,
    NotFound,
    Conflict,
    NotReady,
    HistoryGone,
    RateLimited,
    ConcurrencyLimit,
    Unavailable,
    Internal,
}

impl CapabilityErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unauthorized => "unauthorized",
            Self::Forbidden => "forbidden",
            Self::AclDenied => "acl_denied",
            Self::InvalidArgument => "invalid_argument",
            Self::NotFound => "not_found",
            Self::Conflict => "conflict",
            Self::NotReady => "not_ready",
            Self::HistoryGone => "history_gone",
            Self::RateLimited => "rate_limited",
            Self::ConcurrencyLimit => "concurrency_limit",
            Self::Unavailable => "unavailable",
            Self::Internal => "internal_error",
        }
    }

    pub fn status_code(self) -> u16 {
        match self {
            Self::Unauthorized => 401,
            Self::Forbidden | Self::AclDenied => 403,
            Self::InvalidArgument => 400,
            Self::NotFound => 404,
            Self::Conflict | Self::NotReady => 409,
            Self::HistoryGone => 410,
            Self::RateLimited | Self::ConcurrencyLimit => 429,
            Self::Unavailable => 503,
            Self::Internal => 500,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityError {
    pub code: CapabilityErrorCode,
    pub message: String,
}

impl CapabilityError {
    pub fn new(code: CapabilityErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(CapabilityErrorCode::Unauthorized, message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(CapabilityErrorCode::Forbidden, message)
    }

    pub fn acl_denied() -> Self {
        Self::new(
            CapabilityErrorCode::AclDenied,
            "caller has no permission for this target or action",
        )
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(CapabilityErrorCode::InvalidArgument, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(CapabilityErrorCode::NotFound, message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(CapabilityErrorCode::Conflict, message)
    }

    pub fn not_ready(message: impl Into<String>) -> Self {
        Self::new(CapabilityErrorCode::NotReady, message)
    }

    pub fn history_gone(message: impl Into<String>) -> Self {
        Self::new(CapabilityErrorCode::HistoryGone, message)
    }

    pub fn rate_limited(message: impl Into<String>) -> Self {
        Self::new(CapabilityErrorCode::RateLimited, message)
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(CapabilityErrorCode::Unavailable, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(CapabilityErrorCode::Internal, message)
    }

    pub fn status_code(&self) -> u16 {
        self.code.status_code()
    }

    pub fn to_json(&self) -> Value {
        json!({
            "code": self.code.as_str(),
            "message": self.message,
        })
    }
}

impl fmt::Display for CapabilityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for CapabilityError {}

impl From<DbError> for CapabilityError {
    fn from(error: DbError) -> Self {
        Self::internal(error.to_string())
    }
}

impl From<rusqlite::Error> for CapabilityError {
    fn from(error: rusqlite::Error) -> Self {
        Self::internal(error.to_string())
    }
}

impl From<AiGatewayError> for CapabilityError {
    fn from(error: AiGatewayError) -> Self {
        let code = match error.code {
            AiGatewayErrorCode::Validation => CapabilityErrorCode::InvalidArgument,
            AiGatewayErrorCode::NotFound => CapabilityErrorCode::NotFound,
            AiGatewayErrorCode::Conflict => CapabilityErrorCode::Conflict,
            AiGatewayErrorCode::Forbidden => CapabilityErrorCode::Forbidden,
            AiGatewayErrorCode::Unauthorized => CapabilityErrorCode::Unauthorized,
            AiGatewayErrorCode::RateLimited => CapabilityErrorCode::RateLimited,
            AiGatewayErrorCode::Storage => CapabilityErrorCode::Internal,
            AiGatewayErrorCode::CredentialUnavailable => CapabilityErrorCode::Unavailable,
            AiGatewayErrorCode::Unavailable => CapabilityErrorCode::Unavailable,
        };
        Self::new(code, error.message)
    }
}

impl From<TaskError> for CapabilityError {
    fn from(error: TaskError) -> Self {
        let code = match error.code {
            TaskErrorCode::InvalidArgument | TaskErrorCode::InvalidInput => {
                CapabilityErrorCode::InvalidArgument
            }
            TaskErrorCode::Forbidden => CapabilityErrorCode::AclDenied,
            TaskErrorCode::TargetNotFound | TaskErrorCode::NotFound => CapabilityErrorCode::NotFound,
            TaskErrorCode::TargetUnavailable => CapabilityErrorCode::Unavailable,
            TaskErrorCode::Conflict => CapabilityErrorCode::Conflict,
            TaskErrorCode::IdempotencyUnavailable => CapabilityErrorCode::Unavailable,
            TaskErrorCode::Storage | TaskErrorCode::Internal => CapabilityErrorCode::Internal,
        };
        Self::new(code, error.message)
    }
}

impl From<ServiceError> for CapabilityError {
    fn from(error: ServiceError) -> Self {
        let code = match error.code {
            ServiceErrorCode::InvalidArgument => CapabilityErrorCode::InvalidArgument,
            ServiceErrorCode::TargetNotFound => CapabilityErrorCode::NotFound,
            ServiceErrorCode::TargetUnavailable => CapabilityErrorCode::Unavailable,
            ServiceErrorCode::Conflict | ServiceErrorCode::RestartAcceptedPendingConfirmation => {
                CapabilityErrorCode::Conflict
            }
            ServiceErrorCode::Storage | ServiceErrorCode::Internal => CapabilityErrorCode::Internal,
        };
        Self::new(code, error.message)
    }
}

impl From<WatchError> for CapabilityError {
    fn from(error: WatchError) -> Self {
        let code = match error.code {
            WatchErrorCode::Forbidden => CapabilityErrorCode::Forbidden,
            WatchErrorCode::AclDenied => CapabilityErrorCode::AclDenied,
            WatchErrorCode::NotFound => CapabilityErrorCode::NotFound,
            WatchErrorCode::HistoryGone => CapabilityErrorCode::HistoryGone,
            WatchErrorCode::InvalidArgument => CapabilityErrorCode::InvalidArgument,
            WatchErrorCode::ConcurrencyLimit => CapabilityErrorCode::ConcurrencyLimit,
            WatchErrorCode::Cancelled => CapabilityErrorCode::Conflict,
            WatchErrorCode::InternalError => CapabilityErrorCode::Internal,
        };
        Self::new(code, error.message)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapabilityCaller {
    pub caller_id: String,
    pub name: String,
    pub entry_type: GatewayEntryType,
    /// `ExternalCaller` for HTTP/MCP bearer callers, `Plugin` for host-bound
    /// plugin bridge callers (`registrationId`).
    pub principal_type: PrincipalType,
}

impl CapabilityCaller {
    pub fn plugin(registration_id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            caller_id: registration_id.into(),
            name: name.into(),
            entry_type: GatewayEntryType::PluginBridge,
            principal_type: PrincipalType::Plugin,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityGrants {
    pub read: bool,
    pub trigger: bool,
    pub stop: bool,
}

impl CapabilityGrants {
    pub fn any(self) -> bool {
        self.read || self.trigger || self.stop
    }

    fn from_row(row: &ReadRow) -> Self {
        Self {
            read: row_i64(row, "can_read") != 0,
            trigger: row_i64(row, "can_trigger") != 0,
            stop: row_i64(row, "can_stop") != 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityTarget {
    pub registration_id: String,
    pub manifest_id: String,
    pub name: String,
    pub kind: String,
    pub status: String,
    pub grants: CapabilityGrants,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRunReceipt {
    pub request_id: String,
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceControlReceipt {
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

// ---------------------------------------------------------------------------
// Shared ACL helpers (also used by TaskService authorizer)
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

/// Re-checks the current external-caller grant at TaskService admission,
/// dequeue and retry boundaries (doc/03 §28.1, §30.1).
pub struct GatewayTaskAuthorizer {
    db: Arc<Database>,
    fallback: Arc<dyn TaskAuthorizer>,
}

impl GatewayTaskAuthorizer {
    pub fn new(db: Arc<Database>, fallback: Arc<dyn TaskAuthorizer>) -> Self {
        Self { db, fallback }
    }
}

impl TaskAuthorizer for GatewayTaskAuthorizer {
    fn authorize(&self, principal: &Principal, registration_id: &str) -> Result<(), TaskError> {
        if principal.principal_type == RequestPrincipalType::ExternalCaller {
            let rows = self
                .db
                .read_json(
                    "SELECT COALESCE(c.enabled, 0) AS caller_enabled,
                            COALESCE(p.can_trigger, 0) AS can_trigger
                     FROM external_callers c
                     LEFT JOIN caller_script_permissions p
                       ON p.principal_type = 'external_caller'
                      AND p.principal_id = c.id
                      AND p.registration_id = ?2
                     WHERE c.id = ?1",
                    &[&principal.principal_id, &registration_id],
                )
                .map_err(|error| TaskError::new(TaskErrorCode::Storage, error.to_string()))?;
            let allowed = rows.first().is_some_and(|row| {
                row_flag(row, "caller_enabled") && row_flag(row, "can_trigger")
            });
            if !allowed {
                return Err(TaskError::forbidden("acl_denied"));
            }
        }
        if principal.principal_type == RequestPrincipalType::Plugin {
            let rows = self
                .db
                .read_json(
                    "SELECT COALESCE(p.can_trigger, 0) AS can_trigger,
                            COALESCE(r.trusted, 0) AS trusted,
                            COALESCE(r.available, 0) AS available,
                            r.permissions_json AS permissions_json
                     FROM registered_scripts r
                     LEFT JOIN caller_script_permissions p
                       ON p.principal_type = 'plugin'
                      AND p.principal_id = r.id
                      AND p.registration_id = ?2
                     WHERE r.id = ?1 AND r.removed_at IS NULL",
                    &[&principal.principal_id, &registration_id],
                )
                .map_err(|error| TaskError::new(TaskErrorCode::Storage, error.to_string()))?;
            let allowed = rows.first().is_some_and(|row| {
                let permissions: Vec<String> = row
                    .get("permissions_json")
                    .and_then(Value::as_str)
                    .and_then(|raw| serde_json::from_str(raw).ok())
                    .unwrap_or_default();
                row_flag(row, "trusted")
                    && row_flag(row, "available")
                    && permissions.iter().any(|permission| permission == "capabilities")
                    && row_flag(row, "can_trigger")
            });
            if !allowed {
                return Err(TaskError::forbidden("acl_denied"));
            }
        }
        self.fallback.authorize(principal, registration_id)
    }
}

// ---------------------------------------------------------------------------
// Watch authorizer / service
// ---------------------------------------------------------------------------

struct CapabilityWatchAuthorizer {
    db: Arc<Database>,
}

impl WatchAuthorizer for CapabilityWatchAuthorizer {
    fn access(
        &self,
        caller: &WatchCaller,
        registration_id: &str,
    ) -> Result<WatchAccess, WatchError> {
        match caller.principal.principal_type {
            RequestPrincipalType::ExternalCaller => {
                let rows = self
                    .db
                    .read_json(
                        "SELECT COALESCE(c.enabled, 0) AS caller_enabled,
                                COALESCE(p.can_read, 0) AS can_read,
                                COALESCE(p.can_trigger, 0) AS can_trigger
                         FROM external_callers c
                         LEFT JOIN caller_script_permissions p
                           ON p.principal_type = 'external_caller'
                          AND p.principal_id = c.id
                          AND p.registration_id = ?2
                         WHERE c.id = ?1",
                        &[&caller.principal.principal_id, &registration_id],
                    )
                    .map_err(|error| {
                        WatchError::new(WatchErrorCode::InternalError, error.to_string())
                    })?;
                let Some(row) = rows.first() else {
                    return Err(WatchError::new(
                        WatchErrorCode::AclDenied,
                        "caller has no target grant",
                    ));
                };
                if !row_flag(row, "caller_enabled") {
                    return Err(WatchError::new(
                        WatchErrorCode::AclDenied,
                        "caller is disabled",
                    ));
                }
                watch_access_from_row(row)
            }
            RequestPrincipalType::Plugin => {
                let rows = self
                    .db
                    .read_json(
                        "SELECT COALESCE(r.trusted, 0) AS trusted,
                                COALESCE(r.available, 0) AS available,
                                r.permissions_json AS permissions_json,
                                COALESCE(p.can_read, 0) AS can_read,
                                COALESCE(p.can_trigger, 0) AS can_trigger
                         FROM registered_scripts r
                         LEFT JOIN caller_script_permissions p
                           ON p.principal_type = 'plugin'
                          AND p.principal_id = r.id
                          AND p.registration_id = ?2
                         WHERE r.id = ?1 AND r.removed_at IS NULL",
                        &[&caller.principal.principal_id, &registration_id],
                    )
                    .map_err(|error| {
                        WatchError::new(WatchErrorCode::InternalError, error.to_string())
                    })?;
                let Some(row) = rows.first() else {
                    return Err(WatchError::new(
                        WatchErrorCode::AclDenied,
                        "plugin registration is unavailable",
                    ));
                };
                let permissions: Vec<String> = row
                    .get("permissions_json")
                    .and_then(Value::as_str)
                    .and_then(|raw| serde_json::from_str(raw).ok())
                    .unwrap_or_default();
                if !row_flag(row, "trusted")
                    || !row_flag(row, "available")
                    || !permissions.iter().any(|permission| permission == "capabilities")
                {
                    return Err(WatchError::new(
                        WatchErrorCode::AclDenied,
                        "plugin capabilities are unavailable",
                    ));
                }
                watch_access_from_row(row)
            }
            _ => Err(WatchError::new(
                WatchErrorCode::AclDenied,
                "watch is not available to this principal",
            )),
        }
    }
}

fn watch_access_from_row(row: &ReadRow) -> Result<WatchAccess, WatchError> {
    if row_flag(row, "can_read") {
        Ok(WatchAccess::Read)
    } else if row_flag(row, "can_trigger") {
        Ok(WatchAccess::TriggerOwned)
    } else {
        Err(WatchError::new(
            WatchErrorCode::AclDenied,
            "caller has no read or trigger grant",
        ))
    }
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

    // -- Authentication ----------------------------------------------------

    pub fn authenticate(
        &self,
        bearer_token: &str,
        entry: GatewayEntryType,
    ) -> Result<CapabilityCaller, CapabilityError> {
        match self.ai_gateway.authorize_control_entry(bearer_token, entry) {
            Ok(GatewayPrincipal::ExternalCaller { caller_id }) => {
                let rows = self.db.read_json(
                    "SELECT name FROM external_callers WHERE id = ?1 AND enabled = 1",
                    &[&caller_id],
                );
                let name = rows
                    .ok()
                    .and_then(|rows| rows.first().map(|row| row_text(row, "name")))
                    .unwrap_or_default();
                if name.is_empty() {
                    let error = CapabilityError::unauthorized("external caller is unavailable");
                    self.audit_auth_failure(entry, &error);
                    return Err(error);
                }
                Ok(CapabilityCaller {
                    caller_id,
                    name,
                    entry_type: entry,
                    principal_type: PrincipalType::ExternalCaller,
                })
            }
            Ok(_) => {
                let error = CapabilityError::forbidden(
                    "run-scoped AI tokens cannot access capability control endpoints",
                );
                self.audit_auth_failure(entry, &error);
                Err(error)
            }
            Err(error) => {
                let mapped = CapabilityError::from(error);
                self.audit_auth_failure(entry, &mapped);
                Err(mapped)
            }
        }
    }

    fn audit_auth_failure(&self, entry: GatewayEntryType, error: &CapabilityError) {
        let started = Instant::now();
        let _ = self.insert_audit(
            "system",
            "unauthenticated",
            entry,
            "authenticate",
            None,
            None,
            error.status_code(),
            Some(error.code.as_str()),
            started,
        );
    }

    /// Resolve a host-bound plugin bridge caller (`plugin + registrationId`)
    /// after verifying the registration is live, trusted, available and still
    /// has the granted `capabilities` permission (doc/03 §30.1).
    pub fn plugin_caller(
        &self,
        registration_id: &str,
    ) -> Result<CapabilityCaller, CapabilityError> {
        let rows = self.db.read_json(
            "SELECT name, trusted, available, permissions_json, removed_at
             FROM registered_scripts WHERE id = ?1",
            &[&registration_id],
        )?;
        let Some(row) = rows.first() else {
            return Err(CapabilityError::not_found(
                "plugin registration was not found",
            ));
        };
        if row.get("removed_at").and_then(Value::as_str).is_some() {
            return Err(CapabilityError::not_found(
                "plugin registration was not found",
            ));
        }
        if !row_flag(row, "trusted") || !row_flag(row, "available") {
            return Err(CapabilityError::forbidden(
                "plugin registration is not available",
            ));
        }
        let permissions: Vec<String> = row
            .get("permissions_json")
            .and_then(Value::as_str)
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default();
        if !permissions.iter().any(|permission| permission == "capabilities") {
            return Err(CapabilityError::forbidden(
                "capabilities permission is required",
            ));
        }
        Ok(CapabilityCaller::plugin(
            registration_id,
            row_text(row, "name"),
        ))
    }

    // -- Audit -------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn insert_audit(
        &self,
        principal_type: &str,
        principal_id: &str,
        entry: GatewayEntryType,
        action: &str,
        target_registration_id: Option<&str>,
        target_model: Option<&str>,
        status_code: u16,
        error_code: Option<&str>,
        started: Instant,
    ) -> Result<i64, CapabilityError> {
        let created_at = format_ts(self.clock.now());
        let duration_ms = started.elapsed().as_millis().min(i64::MAX as u128) as i64;
        let action = sanitize_audit_text(action, 100);
        let action = if action.is_empty() {
            "unknown".to_string()
        } else {
            action
        };
        let principal_id = sanitize_audit_text(principal_id, 128);
        let target_registration = target_registration_id.map(|text| sanitize_audit_text(text, 128));
        let target_model = target_model.map(|text| sanitize_audit_text(text, 64));
        let error_code = error_code.map(|text| sanitize_audit_text(text, 100));
        let id = self
            .db
            .with_write_txn(|tx| {
                tx.execute(
                    "INSERT INTO gateway_audit_ledger
                         (created_at, principal_type, principal_id, entry_type, action,
                          target_model, target_registration_id, upstream_provider,
                          upstream_model, duration_ms, input_tokens, output_tokens,
                          status_code, error_code)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL, ?8, NULL, NULL, ?9, ?10)",
                    rusqlite::params![
                        created_at,
                        principal_type,
                        principal_id,
                        entry.as_str(),
                        action,
                        target_model,
                        target_registration,
                        duration_ms,
                        status_code as i64,
                        error_code,
                    ],
                )?;
                Ok(tx.last_insert_rowid())
            })
            .map_err(|error| CapabilityError::internal(error.to_string()))?;
        Ok(id)
    }

    fn audit_result<T>(
        &self,
        caller: &CapabilityCaller,
        action: &str,
        target_registration_id: Option<&str>,
        success_status: u16,
        result: &Result<T, CapabilityError>,
        started: Instant,
    ) {
        let (status, error_code) = match result {
            Ok(_) => (success_status, None),
            Err(error) => (error.status_code(), Some(error.code.as_str())),
        };
        if let Err(error) = self.insert_audit(
            caller.principal_type.as_str(),
            &caller.caller_id,
            caller.entry_type,
            action,
            target_registration_id,
            None,
            status,
            error_code,
            started,
        ) {
            tracing::warn!(%error, action, "failed to append gateway audit ledger entry");
        }
    }

    fn audit_ok<T>(
        &self,
        caller: &CapabilityCaller,
        action: &str,
        target_registration_id: Option<&str>,
        success_status: u16,
        result: Result<T, CapabilityError>,
        started: Instant,
    ) -> Result<T, CapabilityError> {
        self.audit_result(
            caller,
            action,
            target_registration_id,
            success_status,
            &result,
            started,
        );
        result
    }

    // -- ACL helpers -------------------------------------------------------

    fn ensure_caller_active(&self, caller: &CapabilityCaller) -> Result<String, CapabilityError> {
        match caller.principal_type {
            PrincipalType::ExternalCaller => {
                let rows = self.db.read_json(
                    "SELECT name FROM external_callers WHERE id = ?1 AND enabled = 1",
                    &[&caller.caller_id],
                )?;
                match rows.first() {
                    Some(row) => {
                        let name = row_text(row, "name");
                        if name.is_empty() {
                            Err(CapabilityError::unauthorized("external caller is unavailable"))
                        } else {
                            Ok(name)
                        }
                    }
                    None => Err(CapabilityError::unauthorized("external caller is unavailable")),
                }
            }
            PrincipalType::Plugin => {
                let rows = self.db.read_json(
                    "SELECT permissions_json, trusted, available
                     FROM registered_scripts
                     WHERE id = ?1 AND removed_at IS NULL",
                    &[&caller.caller_id],
                )?;
                let Some(row) = rows.first() else {
                    return Err(CapabilityError::forbidden(
                        "plugin registration is not available",
                    ));
                };
                if !row_flag(row, "trusted") || !row_flag(row, "available") {
                    return Err(CapabilityError::forbidden(
                        "plugin registration is not available",
                    ));
                }
                let permissions: Vec<String> = row
                    .get("permissions_json")
                    .and_then(Value::as_str)
                    .and_then(|raw| serde_json::from_str(raw).ok())
                    .unwrap_or_default();
                if !permissions.iter().any(|permission| permission == "capabilities") {
                    return Err(CapabilityError::forbidden(
                        "capabilities permission is required",
                    ));
                }
                Ok(caller.name.clone())
            }
        }
    }

    fn live_registration(&self, registration_id: &str) -> Result<ReadRow, CapabilityError> {
        let rows = self.db.read_json(
            "SELECT id, manifest_id, name, kind, trusted, available
             FROM registered_scripts
             WHERE id = ?1 AND removed_at IS NULL",
            &[&registration_id],
        )?;
        rows.into_iter()
            .next()
            .ok_or_else(|| CapabilityError::not_found("target registration was not found"))
    }

    fn grants_for(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
    ) -> Result<CapabilityGrants, CapabilityError> {
        let rows = self.db.read_json(
            "SELECT can_read, can_trigger, can_stop
             FROM caller_script_permissions
             WHERE principal_type = ?1
               AND principal_id = ?2 AND registration_id = ?3",
            &[
                &caller.principal_type.as_str(),
                &caller.caller_id,
                &registration_id,
            ],
        )?;
        Ok(rows
            .first()
            .map(CapabilityGrants::from_row)
            .unwrap_or_default())
    }

    fn require_target_grant(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
        capability: GatewayCapabilityKind,
    ) -> Result<(ReadRow, CapabilityGrants), CapabilityError> {
        self.ensure_caller_active(caller)?;
        let registration = self.live_registration(registration_id)?;
        let grants = self.grants_for(caller, registration_id)?;
        let allowed = match capability {
            GatewayCapabilityKind::Read => grants.read,
            GatewayCapabilityKind::Trigger => grants.trigger,
            GatewayCapabilityKind::Stop => grants.stop,
            GatewayCapabilityKind::Restart => grants.trigger && grants.stop,
        };
        if !allowed {
            return Err(CapabilityError::acl_denied());
        }
        Ok((registration, grants))
    }

    fn target_from_row(&self, registration: &ReadRow, grants: CapabilityGrants) -> CapabilityTarget {
        let id = row_text(registration, "id");
        let kind = row_text(registration, "kind");
        let status = self.target_status(registration);
        CapabilityTarget {
            registration_id: id,
            manifest_id: row_text(registration, "manifest_id"),
            name: row_text(registration, "name"),
            kind,
            status,
            grants,
        }
    }

    fn target_status(&self, registration: &ReadRow) -> String {
        let kind = row_text(registration, "kind");
        let id = row_text(registration, "id");
        if !row_flag(registration, "available") {
            return "unavailable".to_string();
        }
        if !row_flag(registration, "trusted") {
            return "untrusted".to_string();
        }
        if kind == "service" {
            match self.services.snapshot(&id) {
                Ok(Some(snapshot)) => serde_json::to_value(snapshot.state)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_string))
                    .unwrap_or_else(|| "stopped".to_string()),
                _ => "stopped".to_string(),
            }
        } else if kind == "task" {
            let active = self
                .db
                .read_json(
                    "SELECT COUNT(*) AS n
                     FROM executions e
                     JOIN task_definitions t ON t.id = e.task_id
                     WHERE t.registration_id = ?1
                       AND e.state IN ('starting', 'running', 'waiting_retry', 'stopping')",
                    &[&id],
                )
                .ok()
                .and_then(|rows| rows.first().map(|row| row_i64(row, "n")))
                .unwrap_or(0);
            if active > 0 {
                "running".to_string()
            } else {
                "available".to_string()
            }
        } else {
            "available".to_string()
        }
    }

    // -- List / status -----------------------------------------------------

    pub fn targets(&self, caller: &CapabilityCaller) -> Result<Vec<CapabilityTarget>, CapabilityError> {
        let started = Instant::now();
        let result = self.targets_inner(caller);
        self.audit_ok(caller, "capabilities.list", None, 200, result, started)
    }

    fn targets_inner(
        &self,
        caller: &CapabilityCaller,
    ) -> Result<Vec<CapabilityTarget>, CapabilityError> {
        self.ensure_caller_active(caller)?;
        let rows = self.db.read_json(
            "SELECT id, manifest_id, name, kind, trusted, available
             FROM registered_scripts
             WHERE removed_at IS NULL AND kind IN ('task', 'service')
             ORDER BY created_at ASC, id ASC",
            &[],
        )?;
        let mut targets = Vec::new();
        for row in &rows {
            let id = row_text(row, "id");
            let grants = self.grants_for(caller, &id)?;
            if grants.any() {
                targets.push(self.target_from_row(row, grants));
            }
        }
        Ok(targets)
    }

    pub fn task_status(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
    ) -> Result<CapabilityTarget, CapabilityError> {
        let started = Instant::now();
        let result = self.task_status_inner(caller, registration_id);
        self.audit_ok(
            caller,
            "task.status",
            Some(registration_id),
            200,
            result,
            started,
        )
    }

    fn task_status_inner(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
    ) -> Result<CapabilityTarget, CapabilityError> {
        let (registration, grants) =
            self.require_target_grant(caller, registration_id, GatewayCapabilityKind::Read)?;
        if row_text(&registration, "kind") != "task" {
            return Err(CapabilityError::not_found(
                "task registration was not found",
            ));
        }
        Ok(self.target_from_row(&registration, grants))
    }

    // -- Task operations ---------------------------------------------------

    pub fn run_task(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
        inputs: Option<Map<String, Value>>,
        idempotency_key: Option<&str>,
    ) -> Result<TaskRunReceipt, CapabilityError> {
        let started = Instant::now();
        let result = self.run_task_inner(caller, registration_id, inputs, idempotency_key);
        self.audit_ok(
            caller,
            "task.run",
            Some(registration_id),
            202,
            result,
            started,
        )
    }

    fn run_task_inner(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
        inputs: Option<Map<String, Value>>,
        idempotency_key: Option<&str>,
    ) -> Result<TaskRunReceipt, CapabilityError> {
        let (registration, _) =
            self.require_target_grant(caller, registration_id, GatewayCapabilityKind::Trigger)?;
        if row_text(&registration, "kind") != "task" {
            return Err(CapabilityError::not_found(
                "task registration was not found",
            ));
        }
        if let Some(key) = idempotency_key {
            if !valid_idempotency_key(key) {
                return Err(CapabilityError::invalid_argument(
                    "Idempotency-Key must match ^[A-Za-z0-9_-]{1,64}$",
                ));
            }
        }
        let mut request = crate::application::task_service::SubmitRequest::new(
            registration_id,
            caller_principal(caller),
        )
        .with_trigger(trigger_type_for(caller));
        if let Some(inputs) = inputs {
            request = request.with_inputs(inputs);
        }
        if let Some(key) = idempotency_key {
            request = request.with_idempotency_key(key);
        }
        let receipt = self.tasks.submit(request)?;
        let outcome = match receipt.outcome {
            RequestOutcome::Started => "started",
            RequestOutcome::Queued => "queued",
            RequestOutcome::Skipped => "skipped",
        };
        Ok(TaskRunReceipt {
            request_id: receipt.request_id,
            outcome: outcome.to_string(),
            execution_id: receipt.execution_id,
        })
    }

    pub fn get_request(
        &self,
        caller: &CapabilityCaller,
        request_id: &str,
    ) -> Result<Value, CapabilityError> {
        self.get_request_scoped(caller, None, request_id)
    }

    pub fn get_request_scoped(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        request_id: &str,
    ) -> Result<Value, CapabilityError> {
        let started = Instant::now();
        let result = self.get_request_inner(caller, bound_registration_id, request_id);
        let target = self
            .tasks
            .get_request(request_id)
            .ok()
            .flatten()
            .map(|view| view.registration_id)
            .or_else(|| bound_registration_id.map(str::to_string));
        self.audit_ok(
            caller,
            "request.get",
            target.as_deref(),
            200,
            result,
            started,
        )
    }

    fn get_request_inner(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        request_id: &str,
    ) -> Result<Value, CapabilityError> {
        self.ensure_caller_active(caller)?;
        if request_id.trim().is_empty() {
            return Err(CapabilityError::invalid_argument(
                "requestId must be a non-empty string",
            ));
        }
        let Some(view) = self.tasks.get_request(request_id)? else {
            return Err(CapabilityError::not_found("request was not found"));
        };
        if bound_registration_id.is_some_and(|bound| bound != view.registration_id) {
            return Err(CapabilityError::not_found("request was not found"));
        }
        let grants = self.grants_for(caller, &view.registration_id)?;
        if !grants.any() {
            return Err(CapabilityError::not_found("request was not found"));
        }
        if !grants.read {
            if grants.trigger {
                let owner = self
                    .tasks
                    .request_principal(request_id)?
                    .is_some_and(|principal| principal == caller_principal(caller));
                if !owner {
                    return Err(CapabilityError::not_found("request was not found"));
                }
            } else {
                return Err(CapabilityError::acl_denied());
            }
        }
        serde_json::to_value(view).map_err(|error| CapabilityError::internal(error.to_string()))
    }

    pub fn cancel_request(
        &self,
        caller: &CapabilityCaller,
        request_id: &str,
    ) -> Result<Value, CapabilityError> {
        self.cancel_request_scoped(caller, None, request_id)
    }

    pub fn cancel_request_scoped(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        request_id: &str,
    ) -> Result<Value, CapabilityError> {
        let started = Instant::now();
        let result = self.cancel_request_inner(caller, bound_registration_id, request_id);
        let target = self
            .tasks
            .get_request(request_id)
            .ok()
            .flatten()
            .map(|view| view.registration_id)
            .or_else(|| bound_registration_id.map(str::to_string));
        self.audit_ok(
            caller,
            "request.cancel",
            target.as_deref(),
            200,
            result,
            started,
        )
    }

    fn cancel_request_inner(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        request_id: &str,
    ) -> Result<Value, CapabilityError> {
        self.ensure_caller_active(caller)?;
        if request_id.trim().is_empty() {
            return Err(CapabilityError::invalid_argument(
                "requestId must be a non-empty string",
            ));
        }
        let Some(view) = self.tasks.get_request(request_id)? else {
            return Err(CapabilityError::not_found("request was not found"));
        };
        if bound_registration_id.is_some_and(|bound| bound != view.registration_id) {
            return Err(CapabilityError::not_found("request was not found"));
        }
        let grants = self.grants_for(caller, &view.registration_id)?;
        if !grants.any() {
            return Err(CapabilityError::not_found("request was not found"));
        }
        if !grants.stop {
            return Err(CapabilityError::acl_denied());
        }
        let cancelled = self.tasks.cancel_request(request_id)?;
        serde_json::to_value(cancelled)
            .map_err(|error| CapabilityError::internal(error.to_string()))
    }

    pub fn get_execution(
        &self,
        caller: &CapabilityCaller,
        execution_id: &str,
    ) -> Result<Value, CapabilityError> {
        self.get_execution_scoped(caller, None, execution_id)
    }

    pub fn get_execution_scoped(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        execution_id: &str,
    ) -> Result<Value, CapabilityError> {
        let started = Instant::now();
        let result = self.get_execution_inner(caller, bound_registration_id, execution_id);
        let target = self
            .tasks
            .get_execution(execution_id)
            .ok()
            .flatten()
            .map(|snapshot| snapshot.registration_id)
            .or_else(|| bound_registration_id.map(str::to_string));
        self.audit_ok(
            caller,
            "execution.get",
            target.as_deref(),
            200,
            result,
            started,
        )
    }

    fn get_execution_inner(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        execution_id: &str,
    ) -> Result<Value, CapabilityError> {
        self.ensure_caller_active(caller)?;
        if execution_id.trim().is_empty() {
            return Err(CapabilityError::invalid_argument(
                "executionId must be a non-empty string",
            ));
        }
        let Some(snapshot) = self.tasks.get_execution(execution_id)? else {
            return Err(CapabilityError::not_found("execution was not found"));
        };
        self.authorize_execution_view(caller, bound_registration_id, &snapshot)?;
        serde_json::to_value(snapshot)
            .map_err(|error| CapabilityError::internal(error.to_string()))
    }

    fn authorize_execution_view(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        snapshot: &ExecutionSnapshot,
    ) -> Result<(), CapabilityError> {
        if bound_registration_id.is_some_and(|bound| bound != snapshot.registration_id) {
            return Err(CapabilityError::not_found("execution was not found"));
        }
        let grants = self.grants_for(caller, &snapshot.registration_id)?;
        if !grants.any() {
            return Err(CapabilityError::not_found("execution was not found"));
        }
        if grants.read {
            return Ok(());
        }
        if grants.trigger {
            let owner = self
                .tasks
                .request_principal(&snapshot.request_id)?
                .is_some_and(|principal| principal == caller_principal(caller));
            if owner {
                return Ok(());
            }
            return Err(CapabilityError::not_found("execution was not found"));
        }
        Err(CapabilityError::acl_denied())
    }

    pub fn stop_execution(
        &self,
        caller: &CapabilityCaller,
        execution_id: &str,
    ) -> Result<Value, CapabilityError> {
        self.stop_execution_scoped(caller, None, execution_id)
    }

    pub fn stop_execution_scoped(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        execution_id: &str,
    ) -> Result<Value, CapabilityError> {
        let started = Instant::now();
        let result = self.stop_execution_inner(caller, bound_registration_id, execution_id);
        let target = self
            .tasks
            .get_execution(execution_id)
            .ok()
            .flatten()
            .map(|snapshot| snapshot.registration_id)
            .or_else(|| bound_registration_id.map(str::to_string));
        self.audit_ok(
            caller,
            "execution.stop",
            target.as_deref(),
            202,
            result,
            started,
        )
    }

    fn stop_execution_inner(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        execution_id: &str,
    ) -> Result<Value, CapabilityError> {
        self.ensure_caller_active(caller)?;
        if execution_id.trim().is_empty() {
            return Err(CapabilityError::invalid_argument(
                "executionId must be a non-empty string",
            ));
        }
        let Some(snapshot) = self.tasks.get_execution(execution_id)? else {
            return Err(CapabilityError::not_found("execution was not found"));
        };
        if bound_registration_id.is_some_and(|bound| bound != snapshot.registration_id) {
            return Err(CapabilityError::not_found("execution was not found"));
        }
        let grants = self.grants_for(caller, &snapshot.registration_id)?;
        if !grants.any() {
            return Err(CapabilityError::not_found("execution was not found"));
        }
        if !grants.stop {
            return Err(CapabilityError::acl_denied());
        }
        let stopped = self.tasks.stop_execution(execution_id)?;
        serde_json::to_value(stopped)
            .map_err(|error| CapabilityError::internal(error.to_string()))
    }

    // -- Execution result / artifacts -------------------------------------

    pub fn get_execution_result(
        &self,
        caller: &CapabilityCaller,
        execution_id: &str,
        cursor: Option<&str>,
    ) -> Result<Value, CapabilityError> {
        self.get_execution_result_scoped(caller, None, execution_id, cursor)
    }

    pub fn get_execution_result_scoped(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        execution_id: &str,
        cursor: Option<&str>,
    ) -> Result<Value, CapabilityError> {
        let started = Instant::now();
        let result =
            self.get_execution_result_inner(caller, bound_registration_id, execution_id, cursor);
        let target = self
            .tasks
            .get_execution(execution_id)
            .ok()
            .flatten()
            .map(|snapshot| snapshot.registration_id)
            .or_else(|| bound_registration_id.map(str::to_string));
        self.audit_ok(
            caller,
            "execution.result",
            target.as_deref(),
            200,
            result,
            started,
        )
    }

    fn get_execution_result_inner(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        execution_id: &str,
        cursor: Option<&str>,
    ) -> Result<Value, CapabilityError> {
        self.ensure_caller_active(caller)?;
        if execution_id.trim().is_empty() {
            return Err(CapabilityError::invalid_argument(
                "executionId must be a non-empty string",
            ));
        }
        let Some(snapshot) = self.tasks.get_execution(execution_id)? else {
            return Err(CapabilityError::not_found("execution was not found"));
        };
        self.authorize_execution_view(caller, bound_registration_id, &snapshot)?;
        ensure_terminal(&snapshot)?;
        let offset = match cursor {
            Some(cursor) => decode_cursor("result", &caller.caller_id, execution_id, cursor)?,
            None => 0,
        };
        let attempt = load_last_attempt_meta(&self.db, execution_id, snapshot.run_id.as_deref())?;
        let rows = self.db.read_json(
            "SELECT event_type, payload_json
             FROM structured_events
             WHERE execution_id = ?1 AND event_type IN ('result', 'link')
             ORDER BY seq ASC, id ASC",
            &[&execution_id],
        )?;
        let mut items = Vec::new();
        for row in &rows {
            let event_type = row_text(row, "event_type");
            let payload_text = row_text(row, "payload_json");
            let Ok(payload) = serde_json::from_str::<Value>(&payload_text) else {
                continue;
            };
            if let Some(item) = map_result_item(&event_type, &payload) {
                items.push(item);
            }
        }
        let page = paginate(items, offset, |offset, surface, execution| {
            encode_cursor(surface, &caller.caller_id, execution, offset)
        }, "result", &caller.caller_id, execution_id)?;
        Ok(json!({
            "executionId": execution_id,
            "runId": snapshot.run_id,
            "items": page.items,
            "nextCursor": page.next_cursor,
            "truncated": attempt.results_truncated,
        }))
    }

    pub fn get_artifacts(
        &self,
        caller: &CapabilityCaller,
        execution_id: &str,
        cursor: Option<&str>,
    ) -> Result<Value, CapabilityError> {
        self.get_artifacts_scoped(caller, None, execution_id, cursor)
    }

    pub fn get_artifacts_scoped(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        execution_id: &str,
        cursor: Option<&str>,
    ) -> Result<Value, CapabilityError> {
        let started = Instant::now();
        let result = self.get_artifacts_inner(caller, bound_registration_id, execution_id, cursor);
        let target = self
            .tasks
            .get_execution(execution_id)
            .ok()
            .flatten()
            .map(|snapshot| snapshot.registration_id)
            .or_else(|| bound_registration_id.map(str::to_string));
        self.audit_ok(
            caller,
            "execution.artifacts",
            target.as_deref(),
            200,
            result,
            started,
        )
    }

    fn get_artifacts_inner(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        execution_id: &str,
        cursor: Option<&str>,
    ) -> Result<Value, CapabilityError> {
        self.ensure_caller_active(caller)?;
        if execution_id.trim().is_empty() {
            return Err(CapabilityError::invalid_argument(
                "executionId must be a non-empty string",
            ));
        }
        let Some(snapshot) = self.tasks.get_execution(execution_id)? else {
            return Err(CapabilityError::not_found("execution was not found"));
        };
        self.authorize_execution_view(caller, bound_registration_id, &snapshot)?;
        ensure_terminal(&snapshot)?;
        let offset = match cursor {
            Some(cursor) => decode_cursor("artifacts", &caller.caller_id, execution_id, cursor)?,
            None => 0,
        };
        let attempt = load_last_attempt_meta(&self.db, execution_id, snapshot.run_id.as_deref())?;
        let rows = self.db.read_json(
            "SELECT id, kind, label, description, available, truncated
             FROM artifacts
             WHERE execution_id = ?1 AND (run_id IS NULL OR run_id = ?2)
             ORDER BY created_at ASC, id ASC",
            &[&execution_id, &snapshot.run_id],
        )?;
        let truncated = rows.iter().any(|row| row_flag(row, "truncated"))
            || attempt.results_truncated;
        let mut items = Vec::new();
        for row in &rows {
            let mut item = Map::new();
            item.insert("artifactId".to_string(), json!(row_text(row, "id")));
            item.insert("kind".to_string(), json!(row_text(row, "kind")));
            if let Some(label) = row.get("label").and_then(Value::as_str) {
                item.insert("label".to_string(), json!(label));
            }
            if let Some(description) = row.get("description").and_then(Value::as_str) {
                item.insert("description".to_string(), json!(description));
            }
            item.insert("available".to_string(), json!(row_flag(row, "available")));
            items.push(Value::Object(item));
        }
        let page = paginate(items, offset, |offset, surface, execution| {
            encode_cursor(surface, &caller.caller_id, execution, offset)
        }, "artifacts", &caller.caller_id, execution_id)?;
        Ok(json!({
            "executionId": execution_id,
            "runId": snapshot.run_id,
            "items": page.items,
            "nextCursor": page.next_cursor,
            "truncated": truncated,
        }))
    }

    // -- Service control ---------------------------------------------------

    pub fn service_start(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
    ) -> Result<ServiceControlReceipt, CapabilityError> {
        let started = Instant::now();
        let result = self.service_start_inner(caller, registration_id);
        self.audit_ok(
            caller,
            "service.start",
            Some(registration_id),
            202,
            result,
            started,
        )
    }

    fn service_start_inner(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
    ) -> Result<ServiceControlReceipt, CapabilityError> {
        let (registration, _) =
            self.require_target_grant(caller, registration_id, GatewayCapabilityKind::Trigger)?;
        if row_text(&registration, "kind") != "service" {
            return Err(CapabilityError::not_found(
                "service registration was not found",
            ));
        }
        let before = self.services.snapshot(registration_id)?;
        if let Some(before) = before.as_ref() {
            if service_is_running_or_starting(&before.state) {
                return Ok(ServiceControlReceipt {
                    outcome: "already_running".to_string(),
                    session_id: before.session_id.clone(),
                });
            }
        }
        let snapshot = self
            .services
            .start(registration_id, service_trigger_for(caller))?;
        Ok(ServiceControlReceipt {
            outcome: "started".to_string(),
            session_id: snapshot.session_id,
        })
    }

    pub fn service_stop(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
    ) -> Result<ServiceControlReceipt, CapabilityError> {
        let started = Instant::now();
        let result = self.service_stop_inner(caller, registration_id);
        self.audit_ok(
            caller,
            "service.stop",
            Some(registration_id),
            202,
            result,
            started,
        )
    }

    fn service_stop_inner(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
    ) -> Result<ServiceControlReceipt, CapabilityError> {
        let (registration, _) =
            self.require_target_grant(caller, registration_id, GatewayCapabilityKind::Stop)?;
        if row_text(&registration, "kind") != "service" {
            return Err(CapabilityError::not_found(
                "service registration was not found",
            ));
        }
        let snapshot = self.services.stop(registration_id)?;
        Ok(ServiceControlReceipt {
            outcome: "stopped".to_string(),
            session_id: snapshot.session_id,
        })
    }

    pub fn service_restart(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
    ) -> Result<ServiceControlReceipt, CapabilityError> {
        let started = Instant::now();
        let result = self.service_restart_inner(caller, registration_id);
        self.audit_ok(
            caller,
            "service.restart",
            Some(registration_id),
            202,
            result,
            started,
        )
    }

    fn service_restart_inner(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
    ) -> Result<ServiceControlReceipt, CapabilityError> {
        let (registration, _) =
            self.require_target_grant(caller, registration_id, GatewayCapabilityKind::Restart)?;
        if row_text(&registration, "kind") != "service" {
            return Err(CapabilityError::not_found(
                "service registration was not found",
            ));
        }
        let snapshot = self.services.restart(registration_id)?;
        Ok(ServiceControlReceipt {
            outcome: "restarted".to_string(),
            session_id: snapshot.session_id,
        })
    }

    pub fn service_status(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
    ) -> Result<Value, CapabilityError> {
        let started = Instant::now();
        let result = self.service_status_inner(caller, registration_id);
        self.audit_ok(
            caller,
            "service.status",
            Some(registration_id),
            200,
            result,
            started,
        )
    }

    fn service_status_inner(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
    ) -> Result<Value, CapabilityError> {
        self.ensure_caller_active(caller)?;
        let registration = self.live_registration(registration_id)?;
        if row_text(&registration, "kind") != "service" {
            return Err(CapabilityError::not_found(
                "service registration was not found",
            ));
        }
        let grants = self.grants_for(caller, registration_id)?;
        if !grants.any() {
            return Err(CapabilityError::not_found(
                "service registration was not found",
            ));
        }
        let snapshot = self.services.snapshot(registration_id)?;
        if !grants.read {
            if !grants.trigger {
                return Err(CapabilityError::acl_denied());
            }
            let Some(snapshot) = snapshot.as_ref() else {
                return Err(CapabilityError::not_found(
                    "service registration was not found",
                ));
            };
            let Some(session_id) = snapshot.session_id.as_deref() else {
                return Err(CapabilityError::not_found(
                    "service registration was not found",
                ));
            };
            let rows = self.db.read_json(
                "SELECT caller_id FROM service_sessions WHERE id = ?1",
                &[&session_id],
            )?;
            let owned = rows
                .first()
                .and_then(|row| row.get("caller_id"))
                .and_then(Value::as_str)
                .is_some_and(|caller_id| caller_id == caller.caller_id);
            if !owned {
                return Err(CapabilityError::not_found(
                    "service registration was not found",
                ));
            }
        }
        let value = match snapshot {
            Some(snapshot) => json!({
                "registrationId": registration_id,
                "manifestId": row_text(&registration, "manifest_id"),
                "name": row_text(&registration, "name"),
                "kind": "service",
                "state": serde_json::to_value(snapshot.state).unwrap_or(Value::Null),
                "sessionId": snapshot.session_id,
                "readyUrl": snapshot.ready.as_ref().map(|ready| ready.url.clone()),
            }),
            None => json!({
                "registrationId": registration_id,
                "manifestId": row_text(&registration, "manifest_id"),
                "name": row_text(&registration, "name"),
                "kind": "service",
                "state": "stopped",
                "sessionId": Value::Null,
                "readyUrl": Value::Null,
            }),
        };
        Ok(value)
    }

    // -- RequestWatch subscriptions / connection cleanup -------------------

    pub fn watch_execution(
        &self,
        caller_id: &str,
        mount_id: &str,
        execution_id: &str,
        callback: WatchCallback,
    ) -> Result<WatchHandle, CapabilityError> {
        let active = self.db.read_json(
            "SELECT name FROM external_callers WHERE id = ?1 AND enabled = 1",
            &[&caller_id],
        )?;
        let Some(row) = active.first() else {
            return Err(CapabilityError::unauthorized(
                "external caller is unavailable",
            ));
        };
        let caller = CapabilityCaller {
            caller_id: caller_id.to_string(),
            name: row_text(row, "name"),
            entry_type: GatewayEntryType::HttpApi,
            principal_type: PrincipalType::ExternalCaller,
        };
        self.watch_execution_for(&caller, mount_id, execution_id, callback)
    }

    /// Plugin bridge `watchExecution` subscription entry (PMSP §28.3).
    pub fn watch_execution_for(
        &self,
        caller: &CapabilityCaller,
        mount_id: &str,
        execution_id: &str,
        callback: WatchCallback,
    ) -> Result<WatchHandle, CapabilityError> {
        if mount_id.trim().is_empty() {
            return Err(CapabilityError::invalid_argument(
                "mountId must be a non-empty string",
            ));
        }
        if execution_id.trim().is_empty() {
            return Err(CapabilityError::invalid_argument(
                "executionId must be a non-empty string",
            ));
        }
        self.ensure_caller_active(caller)?;
        let watch_caller = WatchCaller::new(mount_id, caller_principal(caller));
        self.mounts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(mount_id.to_string());
        let handle = match self.watch.subscribe(watch_caller, execution_id, callback) {
            Ok(handle) => handle,
            Err(error) => {
                self.release_if_empty(mount_id);
                return Err(error.into());
            }
        };
        match self.watch.activate(&handle) {
            Ok(true) => Ok(handle),
            Ok(false) => {
                self.watch.release_mount(mount_id);
                self.mounts
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(mount_id);
                Err(CapabilityError::not_found("execution was not found"))
            }
            Err(error) => {
                self.watch.release_mount(mount_id);
                self.mounts
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(mount_id);
                Err(error.into())
            }
        }
    }

    fn release_if_empty(&self, mount_id: &str) {
        if self.watch.active_subscriptions_for_mount(mount_id) == 0 {
            self.mounts
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(mount_id);
        }
    }

    pub fn unsubscribe(&self, handle: &WatchHandle) -> bool {
        let removed = self.watch.unsubscribe(handle);
        self.release_if_empty(handle.mount_id());
        removed
    }

    pub fn release_mount(&self, mount_id: &str) -> usize {
        self.mounts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(mount_id);
        self.watch.release_mount(mount_id)
    }

    pub fn cancel_mount(&self, mount_id: &str, message: &str) -> usize {
        let count = self.watch.cancel_mount(mount_id, message);
        self.release_if_empty(mount_id);
        count
    }

    pub fn release_all_mounts(&self) {
        let mounts: Vec<String> = self
            .mounts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain()
            .collect();
        for mount in mounts {
            self.watch.release_mount(&mount);
        }
        let streams: Vec<String> = self
            .streams
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain()
            .map(|(mount, _)| mount)
            .collect();
        let _ = streams;
    }

    pub fn active_watch_subscriptions(&self) -> usize {
        self.watch.active_subscription_count()
    }

    pub fn active_watch_subscriptions_for_mount(&self, mount_id: &str) -> usize {
        self.watch.active_subscriptions_for_mount(mount_id)
    }

    pub fn begin_stream(&self, mount_id: &str) -> String {
        let stream_id = uuid::Uuid::new_v4().to_string();
        self.streams
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(mount_id.to_string())
            .or_default()
            .insert(stream_id.clone());
        stream_id
    }

    pub fn end_stream(&self, mount_id: &str, stream_id: &str) {
        let mut streams = self
            .streams
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(set) = streams.get_mut(mount_id) {
            set.remove(stream_id);
            if set.is_empty() {
                streams.remove(mount_id);
            }
        }
    }

    pub fn abort_mount_streams(&self, mount_id: &str) -> usize {
        self.streams
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(mount_id)
            .map(|set| set.len())
            .unwrap_or(0)
    }

    pub fn active_streams(&self) -> usize {
        self.streams
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .map(HashSet::len)
            .sum()
    }

    /// Cleanup performed by the HTTP listener when one client connection ends:
    /// releases every watch subscription and aborts streams bound to the
    /// connection-scoped mount id.
    pub fn connection_closed(&self, mount_id: &str) -> (usize, usize) {
        let streams = self.abort_mount_streams(mount_id);
        let watches = self.release_mount(mount_id);
        (watches, streams)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GatewayCapabilityKind {
    Read,
    Trigger,
    Stop,
    Restart,
}

fn valid_idempotency_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

fn service_is_running_or_starting(state: &crate::domain::service_state::ServiceState) -> bool {
    use crate::domain::service_state::ServiceState;
    matches!(
        state,
        ServiceState::Starting | ServiceState::Ready | ServiceState::RunningNotReady
    )
}

fn ensure_terminal(snapshot: &ExecutionSnapshot) -> Result<(), CapabilityError> {
    match snapshot.status {
        ExecutionState::Succeeded
        | ExecutionState::Failed
        | ExecutionState::TimedOut
        | ExecutionState::Cancelled
        | ExecutionState::Interrupted => Ok(()),
        _ => Err(CapabilityError::not_ready(
            "execution has not reached a terminal state",
        )),
    }
}

struct AttemptMeta {
    results_truncated: bool,
}

fn load_last_attempt_meta(
    db: &Database,
    execution_id: &str,
    run_id: Option<&str>,
) -> Result<AttemptMeta, CapabilityError> {
    let Some(run_id) = run_id else {
        return Ok(AttemptMeta {
            results_truncated: false,
        });
    };
    let rows = db.read_json(
        "SELECT results_truncated FROM attempts WHERE id = ?1 AND execution_id = ?2",
        &[&run_id, &execution_id],
    )?;
    Ok(AttemptMeta {
        results_truncated: rows
            .first()
            .is_some_and(|row| row_flag(row, "results_truncated")),
    })
}

fn map_result_item(event_type: &str, payload: &Value) -> Option<Value> {
    match event_type {
        "result" => {
            let items = payload.get("items")?.as_array()?;
            let mut mapped_items = Vec::new();
            for item in items {
                let label = item.get("label")?.as_str()?;
                let value = item.get("value")?;
                if !matches!(
                    value,
                    Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null
                ) {
                    continue;
                }
                mapped_items.push(json!({"label": label, "value": value}));
            }
            let mut object = Map::new();
            object.insert("type".to_string(), json!("result"));
            if let Some(title) = payload.get("title").and_then(Value::as_str) {
                object.insert("title".to_string(), json!(title));
            }
            object.insert("items".to_string(), Value::Array(mapped_items));
            Some(Value::Object(object))
        }
        "link" => {
            let label = payload.get("label")?.as_str()?;
            let url = payload.get("url")?.as_str()?;
            let parsed = url::Url::parse(url).ok()?;
            if !matches!(parsed.scheme(), "http" | "https") {
                return None;
            }
            let mut object = Map::new();
            object.insert("type".to_string(), json!("link"));
            object.insert("label".to_string(), json!(label));
            object.insert("url".to_string(), json!(url));
            if let Some(description) = payload.get("description").and_then(Value::as_str) {
                object.insert("description".to_string(), json!(description));
            }
            Some(Value::Object(object))
        }
        _ => None,
    }
}

struct Page<T> {
    items: Vec<T>,
    next_cursor: Option<String>,
}

fn paginate<F>(
    items: Vec<Value>,
    offset: usize,
    make_cursor: F,
    surface: &str,
    caller_id: &str,
    execution_id: &str,
) -> Result<Page<Value>, CapabilityError>
where
    F: Fn(usize, &str, &str) -> String,
{
    if offset > items.len() {
        return Err(CapabilityError::invalid_argument("cursor is invalid"));
    }
    let end = (offset + RESULT_PAGE_LIMIT).min(items.len());
    let page_items: Vec<Value> = items[offset..end].to_vec();
    let next_cursor = if end < items.len() {
        Some(make_cursor(end, surface, execution_id))
    } else {
        None
    };
    let _ = caller_id;
    Ok(Page {
        items: page_items,
        next_cursor,
    })
}

fn decode_cursor(
    surface: &str,
    caller_id: &str,
    execution_id: &str,
    cursor: &str,
) -> Result<usize, CapabilityError> {
    let bytes = hex_decode(cursor).ok_or_else(|| CapabilityError::invalid_argument("cursor is invalid"))?;
    let text = String::from_utf8(bytes)
        .map_err(|_| CapabilityError::invalid_argument("cursor is invalid"))?;
    let parts: Vec<&str> = text.split('\n').collect();
    if parts.len() != 4
        || parts[0] != surface
        || parts[1] != caller_id
        || parts[2] != execution_id
    {
        return Err(CapabilityError::invalid_argument("cursor is invalid"));
    }
    parts[3]
        .parse::<usize>()
        .map_err(|_| CapabilityError::invalid_argument("cursor is invalid"))
}

fn encode_cursor(surface: &str, caller_id: &str, execution_id: &str, offset: usize) -> String {
    hex_encode(format!("{surface}\n{caller_id}\n{execution_id}\n{offset}").as_bytes())
}

fn hex_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(TABLE[(byte >> 4) as usize] as char);
        out.push(TABLE[(byte & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || text.is_empty() {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        let high = (pair[0] as char).to_digit(16)?;
        let low = (pair[1] as char).to_digit(16)?;
        out.push(((high << 4) | low) as u8);
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Test support shared by capabilities / MCP / HTTP unit tests (no real
// processes, no network; 127.0.0.1 ephemeral ports only in HTTP tests).
// ---------------------------------------------------------------------------

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::application::ai_gateway::{
        AiGateway, AiGatewayOptions, ExternalCallerInput, GatewaySettings, ModelRouteInput,
        ModelTarget,
    };
    use crate::application::registration_service::{
        RegisterRequest, RegistrationService, ServicePolicy, TaskPolicy,
    };
    use crate::application::request_watch::WatchFrame;
    use crate::application::service_service::{ServiceComponents, ServiceService};
    use crate::application::task_service::{
        AllowAllAuthorizer, AttemptJob, ExecutorError, ExecutorOutcome, RunControl, ScriptExecutor,
        SubmitRequest, TaskComponents,
    };
    use crate::domain::types::OverlapPolicy;
    use crate::infrastructure::channels::{
        HttpRequest, HttpResponse, HttpTransport, TransportError,
    };
    use crate::platform::windows::credentials::{
        CredentialError, RequestKeyStore, SecretProtector,
    };
    use crate::runtime::process_supervisor::{CancelReason, StopMode};
    use crate::runtime::service_supervisor::{
        ServiceClock, ServiceLaunchSpec, ServiceProcessFactory, ServiceProcessHandle,
        ServiceProcessObserver, ServiceProcessOutcome,
    };
    use crate::infrastructure::db::Database;
    use chrono::{DateTime, Duration, Utc};
    use serde_json::json;
    use std::collections::{HashMap, VecDeque};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::time::Duration as StdDuration;
    use uuid::Uuid;

    pub(crate) const T0: &str = "2026-01-01T00:00:00.000Z";

    pub(crate) struct TempRoot {
        pub path: PathBuf,
    }

    impl TempRoot {
        pub fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!("pm-cap-{label}-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    pub(crate) struct TestClock {
        now: Mutex<DateTime<Utc>>,
    }

    impl TestClock {
        pub fn new() -> Self {
            Self {
                now: Mutex::new(T0.parse().unwrap()),
            }
        }

        pub fn set(&self, now: DateTime<Utc>) {
            *self.now.lock().unwrap() = now;
        }

        pub fn advance(&self, duration: Duration) {
            *self.now.lock().unwrap() += duration;
        }
    }

    impl Clock for TestClock {
        fn now(&self) -> DateTime<Utc> {
            *self.now.lock().unwrap()
        }
    }

    impl ServiceClock for TestClock {
        fn now(&self) -> DateTime<Utc> {
            *self.now.lock().unwrap()
        }
    }

    pub(crate) struct XorProtector;

    impl SecretProtector for XorProtector {
        fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            let mut out = b"PMENC:".to_vec();
            out.extend(plaintext.iter().map(|byte| byte ^ 0x5A));
            Ok(out)
        }

        fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            if !ciphertext.starts_with(b"PMENC:") {
                return Err(CredentialError::Unprotect("bad envelope".into()));
            }
            Ok(ciphertext[6..].iter().map(|byte| byte ^ 0x5A).collect())
        }
    }

    #[derive(Clone)]
    pub(crate) enum Reply {
        Ok(u16, String),
        Timeout,
    }

    pub(crate) struct ScriptedTransport {
        replies: Mutex<VecDeque<Reply>>,
        calls: Mutex<Vec<HttpRequest>>,
    }

    impl ScriptedTransport {
        pub fn new() -> Arc<Self> {
            Arc::new(Self {
                replies: Mutex::new(VecDeque::new()),
                calls: Mutex::new(Vec::new()),
            })
        }

        pub fn push(&self, reply: Reply) {
            self.replies.lock().unwrap().push_back(reply);
        }

        pub fn calls(&self) -> Vec<HttpRequest> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl HttpTransport for ScriptedTransport {
        fn send(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
            self.calls.lock().unwrap().push(request.clone());
            let reply = self.replies.lock().unwrap().pop_front();
            match reply.unwrap_or_else(|| Reply::Ok(200, "{}".to_string())) {
                Reply::Ok(status, body) => Ok(HttpResponse { status, body }),
                Reply::Timeout => Err(TransportError::Timeout),
            }
        }
    }

    pub(crate) struct ImmediateExecutor {
        pub calls: Mutex<Vec<AttemptJob>>,
        pub environments: Mutex<Vec<HashMap<String, String>>>,
        hold_started: Mutex<Option<mpsc::Sender<()>>>,
        hold_release: Mutex<Option<mpsc::Receiver<()>>>,
    }

    impl ImmediateExecutor {
        pub fn new() -> Arc<Self> {
            Arc::new(Self {
                calls: Mutex::new(Vec::new()),
                environments: Mutex::new(Vec::new()),
                hold_started: Mutex::new(None),
                hold_release: Mutex::new(None),
            })
        }

        pub fn last_environment(&self) -> Option<HashMap<String, String>> {
            self.environments.lock().unwrap().last().cloned()
        }

        /// Make the next execution block after `on_started` until the test
        /// releases it; returns `(started_receiver, release_sender)`.
        pub fn hold_next(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
            let (started_tx, started_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            *self.hold_started.lock().unwrap() = Some(started_tx);
            *self.hold_release.lock().unwrap() = Some(release_rx);
            (started_rx, release_tx)
        }
    }

    impl ScriptExecutor for ImmediateExecutor {
        fn execute(
            &self,
            job: AttemptJob,
            _control: Arc<RunControl>,
            on_started: &(dyn Fn() + Send + Sync),
        ) -> Result<ExecutorOutcome, ExecutorError> {
            self.environments.lock().unwrap().push(
                job.environment
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect(),
            );
            self.calls.lock().unwrap().push(job);
            on_started();
            if let Some(started) = self.hold_started.lock().unwrap().take() {
                let _ = started.send(());
                if let Some(release) = self.hold_release.lock().unwrap().take() {
                    let _ = release.recv();
                }
            }
            Ok(ExecutorOutcome::Exited { exit_code: 0 })
        }
    }

    struct FakeServiceState {
        exited: bool,
    }

    struct FakeServiceProcess {
        state: Arc<Mutex<FakeServiceState>>,
        pid: u32,
    }

    impl ServiceProcessHandle for FakeServiceProcess {
        fn pid(&self) -> u32 {
            self.pid
        }

        fn wait_for_exit(&mut self, _timeout: StdDuration) -> Result<Option<i64>, String> {
            let state = self.state.lock().unwrap();
            Ok(state.exited.then_some(0))
        }

        fn request_cancel(&mut self, _reason: CancelReason) -> Result<(), String> {
            self.state.lock().unwrap().exited = true;
            Ok(())
        }

        fn finish(&mut self) -> Result<ServiceProcessOutcome, String> {
            self.state.lock().unwrap().exited = true;
            Ok(ServiceProcessOutcome {
                exit_code: 0,
                stop_mode: Some(StopMode::Graceful),
                logging_degraded: false,
                log_truncated: false,
            })
        }

        fn force_terminate(&mut self) -> Result<ServiceProcessOutcome, String> {
            self.state.lock().unwrap().exited = true;
            Ok(ServiceProcessOutcome {
                exit_code: 0,
                stop_mode: Some(StopMode::Terminated),
                logging_degraded: false,
                log_truncated: false,
            })
        }
    }

    pub(crate) struct FakeServiceFactory {
        next_pid: AtomicU32,
        specs: Mutex<Vec<(String, HashMap<String, String>)>>,
    }

    impl FakeServiceFactory {
        pub fn new() -> Arc<Self> {
            Arc::new(Self {
                next_pid: AtomicU32::new(4100),
                specs: Mutex::new(Vec::new()),
            })
        }

        pub fn last_environment(&self) -> Option<HashMap<String, String>> {
            self.specs.lock().unwrap().last().map(|(_, env)| env.clone())
        }
    }

    impl ServiceProcessFactory for FakeServiceFactory {
        fn launch(
            &self,
            spec: ServiceLaunchSpec,
            _observer: ServiceProcessObserver,
        ) -> Result<Box<dyn ServiceProcessHandle>, String> {
            let pid = self.next_pid.fetch_add(1, Ordering::SeqCst);
            let env = spec
                .environment
                .into_iter()
                .collect::<HashMap<String, String>>();
            self.specs
                .lock()
                .unwrap()
                .push((spec.session_id, env));
            Ok(Box::new(FakeServiceProcess {
                state: Arc::new(Mutex::new(FakeServiceState { exited: false })),
                pid,
            }))
        }
    }

    fn write_package(
        root: &std::path::Path,
        manifest_id: &str,
        kind: &str,
        name: &str,
    ) {
        fs::create_dir_all(root).unwrap();
        let mut manifest = json!({
            "manifestVersion": 1,
            "protocolVersion": "1.1",
            "id": manifest_id,
            "name": name,
            "version": "1.0.0",
            "kind": kind,
            "entry": {
                "executable": "./run.exe",
                "args": ["--fixture"],
                "workingDirectory": "."
            }
        });
        if kind == "task" {
            manifest["inputs"] = json!([
                {"key": "message", "label": "Message", "type": "string"}
            ]);
        }
        fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
        fs::write(root.join("run.exe"), b"").unwrap();
    }

    pub(crate) struct Harness {
        pub _root: TempRoot,
        pub db: Arc<Database>,
        pub clock: Arc<TestClock>,
        pub transport: Arc<ScriptedTransport>,
        pub ai_gateway: AiGateway,
        pub tasks: TaskService,
        pub services: ServiceService,
        pub executor: Arc<ImmediateExecutor>,
        pub factory: Arc<FakeServiceFactory>,
        pub capabilities: CapabilitiesService,
        pub task_registration: String,
        pub service_registration: String,
        pub other_task_registration: String,
        pub caller_id: String,
        pub caller_token: String,
        pub second_caller_id: String,
        pub second_caller_token: String,
    }

    impl Harness {
        pub fn new(label: &str) -> Self {
            let root = TempRoot::new(label);
            let data_dir = root.path.join("data");
            fs::create_dir_all(&data_dir).unwrap();
            let db = Arc::new(Database::open_in_memory().unwrap());
            let clock = Arc::new(TestClock::new());
            let transport = ScriptedTransport::new();
            let ai_gateway = AiGateway::with_options(
                db.clone(),
                clock.clone(),
                transport.clone(),
                Arc::new(XorProtector),
                AiGatewayOptions::default(),
            );
            ai_gateway
                .update_gateway_settings(GatewaySettings {
                    enabled: true,
                    auto_start: false,
                    port: 17890,
                    listen_host: "127.0.0.1".into(),
                })
                .unwrap();

            let executor = ImmediateExecutor::new();
            let factory = FakeServiceFactory::new();
            let key_store = Arc::new(RequestKeyStore::with_protector(
                data_dir.join("request_dedup.key"),
                Arc::new(XorProtector),
            ));
            let tasks = TaskService::with_components(
                db.clone(),
                &data_dir,
                key_store,
                TaskComponents::new()
                    .with_clock(clock.clone())
                    .with_authorizer(Arc::new(GatewayTaskAuthorizer::new(
                        db.clone(),
                        Arc::new(AllowAllAuthorizer),
                    )))
                    .with_executor(executor.clone())
                    .with_ai_gateway(ai_gateway.clone()),
            );
            let services = ServiceService::new(
                db.clone(),
                &data_dir,
                ServiceComponents::new()
                    .with_clock(clock.clone())
                    .with_factory(factory.clone())
                    .with_ai_gateway(ai_gateway.clone()),
            );
            let capabilities = CapabilitiesService::new(
                db.clone(),
                clock.clone(),
                tasks.clone(),
                services.clone(),
                ai_gateway.clone(),
            );

            let registration = RegistrationService::new(&db);
            let task_dir = root.path.join("task-a");
            write_package(&task_dir, "home.test.task-a", "task", "Task A");
            let task_registration = registration
                .register(
                    RegisterRequest::new(&task_dir)
                        .with_trust_confirmed(true)
                        .with_task_policy(TaskPolicy {
                            overlap_policy: OverlapPolicy::Parallel,
                            max_parallel_executions: 4,
                            ..TaskPolicy::default()
                        }),
                )
                .unwrap()
                .id;
            let service_dir = root.path.join("service-a");
            write_package(&service_dir, "home.test.service-a", "service", "Service A");
            let service_registration = registration
                .register(
                    RegisterRequest::new(&service_dir)
                        .with_trust_confirmed(true)
                        .with_service_policy(ServicePolicy::default()),
                )
                .unwrap()
                .id;
            let other_dir = root.path.join("task-b");
            write_package(&other_dir, "home.test.task-b", "task", "Task B");
            let other_task_registration = registration
                .register(
                    RegisterRequest::new(&other_dir)
                        .with_trust_confirmed(true)
                        .with_task_policy(TaskPolicy::default()),
                )
                .unwrap()
                .id;

            // Model route for AI proxy tests.
            let provider = ai_gateway
                .create_ai_provider(crate::application::ai_gateway::AiProviderInput::new(
                    "Primary",
                    "https://primary.example.test/v1",
                ))
                .unwrap();
            ai_gateway
                .create_ai_model_route(ModelRouteInput {
                    alias: "fast".into(),
                    enabled: true,
                    targets: vec![ModelTarget {
                        provider_id: provider.id,
                        model: "gpt-4o-mini".into(),
                    }],
                })
                .unwrap();

            let caller_input = ExternalCallerInput {
                allowed_models: vec!["fast".into()],
                default_model: Some("fast".into()),
                control_rpm_limit: 100,
                ..ExternalCallerInput::new("Bot")
            };
            let created = ai_gateway.create_external_caller(caller_input).unwrap();
            let caller_id = created.caller.id.clone();
            let caller_token = created.token;
            let second_input = ExternalCallerInput {
                allowed_models: vec!["fast".into()],
                default_model: Some("fast".into()),
                control_rpm_limit: 100,
                ..ExternalCallerInput::new("Second Bot")
            };
            let second = ai_gateway.create_external_caller(second_input).unwrap();
            let second_caller_id = second.caller.id.clone();
            let second_caller_token = second.token;

            Self {
                _root: root,
                db,
                clock,
                transport,
                ai_gateway,
                tasks,
                services,
                executor,
                factory,
                capabilities,
                task_registration,
                service_registration,
                other_task_registration,
                caller_id,
                caller_token,
                second_caller_id,
                second_caller_token,
            }
        }

        pub fn grant(
            &self,
            caller_id: &str,
            registration_id: &str,
            read: bool,
            trigger: bool,
            stop: bool,
        ) {
            self.ai_gateway
                .set_caller_script_permission(
                    crate::application::ai_gateway::CallerScriptPermissionInput {
                        principal_type: crate::application::ai_gateway::PrincipalType::ExternalCaller,
                        principal_id: caller_id.to_string(),
                        registration_id: registration_id.to_string(),
                        read,
                        trigger,
                        stop,
                    },
                )
                .unwrap();
        }

        pub fn authenticate(
            &self,
            token: &str,
            entry: GatewayEntryType,
        ) -> Result<CapabilityCaller, CapabilityError> {
            self.capabilities.authenticate(token, entry)
        }

        pub fn submit_task(&self, registration_id: &str, caller: &CapabilityCaller) -> String {
            let receipt = self
                .tasks
                .submit(
                    SubmitRequest::new(
                        registration_id,
                        Principal::new(
                            RequestPrincipalType::ExternalCaller,
                            caller.caller_id.clone(),
                        ),
                    )
                    .with_trigger(TriggerType::Api),
                )
                .unwrap();
            receipt.request_id
        }

        pub fn wait_execution_terminal(&self, request_id: &str) -> String {
            let deadline = Instant::now() + StdDuration::from_secs(5);
            loop {
                if let Some(view) = self.tasks.get_request(request_id).unwrap() {
                    if let Some(execution_id) = view.execution_id {
                        if let Some(snapshot) = self.tasks.get_execution(&execution_id).unwrap() {
                            if matches!(
                                snapshot.status,
                                ExecutionState::Succeeded
                                    | ExecutionState::Failed
                                    | ExecutionState::TimedOut
                                    | ExecutionState::Cancelled
                                    | ExecutionState::Interrupted
                            ) {
                                return execution_id;
                            }
                        }
                    }
                }
                if Instant::now() >= deadline {
                    panic!("timed out waiting for terminal execution");
                }
                std::thread::sleep(StdDuration::from_millis(5));
            }
        }

        pub fn channel_watch() -> (WatchCallback, mpsc::Receiver<WatchFrame>) {
            let (tx, rx) = mpsc::channel();
            let callback: WatchCallback = Arc::new(move |frame| {
                let _ = tx.send(frame);
            });
            (callback, rx)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{Harness, T0};
    use super::*;
    use crate::application::ai_gateway::{GatewayAuditQuery, GatewayEntryType};
    use crate::application::request_watch::{WatchErrorCode, WatchFrame};
    use crate::protocol::event_parser::{EventKind, ProgressEvent};
    use rusqlite::params;
    use serde_json::json;
    use std::time::Duration as StdDuration;

    fn audit_text(h: &Harness) -> String {
        Value::Array(
            h.db.read_json(
                "SELECT created_at, principal_type, principal_id, entry_type, action,
                        target_model, target_registration_id, upstream_provider,
                        upstream_model, duration_ms, input_tokens, output_tokens,
                        status_code, error_code
                 FROM gateway_audit_ledger ORDER BY id",
                &[],
            )
            .unwrap()
            .into_iter()
            .map(Value::Object)
            .collect(),
        )
        .to_string()
    }

    fn wait_until<T>(label: &str, mut condition: impl FnMut() -> Option<T>) -> T {
        let deadline = std::time::Instant::now() + StdDuration::from_secs(5);
        loop {
            if let Some(value) = condition() {
                return value;
            }
            if std::time::Instant::now() >= deadline {
                panic!("timed out waiting for {label}");
            }
            std::thread::sleep(StdDuration::from_millis(5));
        }
    }

    #[test]
    fn capabilities_authenticate_external_callers_and_reject_run_tokens_or_revoked_callers() {
        let h = Harness::new("cap-auth");
        let bad = h
            .capabilities
            .authenticate("not-a-token", GatewayEntryType::HttpApi)
            .unwrap_err();
        assert_eq!(bad.code, CapabilityErrorCode::Unauthorized);
        assert_eq!(bad.status_code(), 401);

        let run_token = h
            .ai_gateway
            .issue_run_token(&h.task_registration, "run-cap")
            .unwrap()
            .token;
        for entry in [GatewayEntryType::HttpApi, GatewayEntryType::Mcp] {
            let error = h.capabilities.authenticate(&run_token, entry).unwrap_err();
            assert_eq!(error.code, CapabilityErrorCode::Forbidden);
            assert_eq!(error.status_code(), 403);
        }

        let caller = h
            .capabilities
            .authenticate(&h.caller_token, GatewayEntryType::HttpApi)
            .unwrap();
        assert_eq!(caller.caller_id, h.caller_id);
        assert_eq!(caller.name, "Bot");
        assert_eq!(caller.entry_type, GatewayEntryType::HttpApi);
        let mcp_caller = h
            .capabilities
            .authenticate(&h.caller_token, GatewayEntryType::Mcp)
            .unwrap();
        assert_eq!(mcp_caller.entry_type, GatewayEntryType::Mcp);

        // Disabled / revoked external caller is rejected immediately.
        h.ai_gateway
            .set_external_caller_enabled(&h.caller_id, false)
            .unwrap();
        let disabled = h
            .capabilities
            .authenticate(&h.caller_token, GatewayEntryType::HttpApi)
            .unwrap_err();
        assert_eq!(disabled.code, CapabilityErrorCode::Unauthorized);
        assert!(h.capabilities.targets(&caller).unwrap_err().code == CapabilityErrorCode::Unauthorized);

        // Failed auth attempts are audited without token material.
        let ledger = audit_text(&h);
        assert!(ledger.contains("authenticate"));
        assert!(!ledger.contains("not-a-token"));
        assert!(!ledger.contains(&run_token));
        assert!(!ledger.contains(&h.caller_token));
    }

    #[test]
    fn task_acl_triggers_reads_stops_ownership_and_audit_are_enforced() {
        let h = Harness::new("cap-task-acl");
        let caller = h
            .capabilities
            .authenticate(&h.caller_token, GatewayEntryType::HttpApi)
            .unwrap();
        let second = h
            .capabilities
            .authenticate(&h.second_caller_token, GatewayEntryType::Mcp)
            .unwrap();

        // Default deny: nothing listed, run/target denied with audit.
        assert!(h.capabilities.targets(&caller).unwrap().is_empty());
        let denied = h
            .capabilities
            .run_task(&caller, &h.task_registration, None, None)
            .unwrap_err();
        assert_eq!(denied.code, CapabilityErrorCode::AclDenied);
        let records = h
            .ai_gateway
            .list_gateway_audit(GatewayAuditQuery {
                principal_id: Some(h.caller_id.clone()),
                ..Default::default()
            })
            .unwrap();
        let rejection = records
            .iter()
            .find(|record| record.action == "task.run")
            .unwrap();
        assert_eq!(rejection.status_code, 403);
        assert_eq!(rejection.error_code.as_deref(), Some("acl_denied"));
        assert_eq!(
            rejection.target_registration_id.as_deref(),
            Some(h.task_registration.as_str())
        );
        assert_eq!(rejection.entry_type, GatewayEntryType::HttpApi);

        // Grant read + trigger only to task A.
        h.grant(&h.caller_id, &h.task_registration, true, true, false);
        let targets = h.capabilities.targets(&caller).unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].registration_id, h.task_registration);
        assert_eq!(targets[0].kind, "task");
        assert!(targets[0].grants.read && targets[0].grants.trigger);
        assert!(!targets[0].grants.stop);

        // Trigger with idempotency key and audited principal/target.
        let mut inputs = Map::new();
        inputs.insert("message".into(), json!("SECRET-TASK-INPUT-MARKER"));
        let receipt = h
            .capabilities
            .run_task(
                &caller,
                &h.task_registration,
                Some(inputs),
                Some("idem-cap-1"),
            )
            .unwrap();
        assert_eq!(receipt.outcome, "started");
        let execution_id = h.wait_execution_terminal(&receipt.request_id);
        assert_eq!(Some(execution_id.clone()), receipt.execution_id);

        let request_rows = h
            .db
            .read_json(
                "SELECT trigger_type, principal_type, principal_id
                 FROM task_requests WHERE id = ?1",
                &[&receipt.request_id],
            )
            .unwrap();
        assert_eq!(request_rows[0]["trigger_type"], "api");
        assert_eq!(request_rows[0]["principal_type"], "external_caller");
        assert_eq!(request_rows[0]["principal_id"], h.caller_id.as_str());

        let request = h
            .capabilities
            .get_request(&caller, &receipt.request_id)
            .unwrap();
        assert_eq!(request["requestId"], receipt.request_id);
        assert_eq!(request["status"], "started");
        assert_eq!(
            h.capabilities
                .get_execution(&caller, &execution_id)
                .unwrap()["executionId"],
            execution_id
        );
        let ledger = audit_text(&h);
        assert!(ledger.contains("\"action\":\"task.run\""));
        assert!(ledger.contains("\"status_code\":202"));
        assert!(ledger.contains(h.caller_id.as_str()));
        assert!(ledger.contains(h.task_registration.as_str()));
        assert!(!ledger.contains("SECRET-TASK-INPUT-MARKER"));
        assert!(!ledger.contains("idem-cap-1"));

        // Second caller has no grant: object existence is hidden (404).
        assert_eq!(
            h.capabilities
                .get_request(&second, &receipt.request_id)
                .unwrap_err()
                .code,
            CapabilityErrorCode::NotFound
        );
        assert_eq!(
            h.capabilities
                .get_execution(&second, &execution_id)
                .unwrap_err()
                .code,
            CapabilityErrorCode::NotFound
        );
        assert_eq!(
            h.capabilities
                .run_task(&second, &h.task_registration, None, None)
                .unwrap_err()
                .code,
            CapabilityErrorCode::AclDenied
        );
        assert_eq!(
            h.capabilities
                .run_task(&caller, &h.other_task_registration, None, None)
                .unwrap_err()
                .code,
            CapabilityErrorCode::AclDenied
        );

        // Trigger-only caller sees only its own requests/executions.
        h.grant(&h.second_caller_id, &h.task_registration, false, true, false);
        assert_eq!(
            h.capabilities
                .get_request(&second, &receipt.request_id)
                .unwrap_err()
                .code,
            CapabilityErrorCode::NotFound
        );
        assert_eq!(
            h.capabilities
                .get_execution(&second, &execution_id)
                .unwrap_err()
                .code,
            CapabilityErrorCode::NotFound
        );
        let own = h
            .capabilities
            .run_task(&second, &h.task_registration, None, None)
            .unwrap();
        let own_execution = h.wait_execution_terminal(&own.request_id);
        assert_eq!(
            h.capabilities
                .get_request(&second, &own.request_id)
                .unwrap()["requestId"],
            own.request_id
        );
        assert_eq!(
            h.capabilities
                .get_execution(&second, &own_execution)
                .unwrap()["executionId"],
            own_execution
        );
        let second_rows = h
            .db
            .read_json(
                "SELECT trigger_type FROM task_requests WHERE id = ?1",
                &[&own.request_id],
            )
            .unwrap();
        assert_eq!(second_rows[0]["trigger_type"], "mcp");

        // Stop/cancel requires an explicit stop grant.
        assert_eq!(
            h.capabilities
                .cancel_request(&second, &own.request_id)
                .unwrap_err()
                .code,
            CapabilityErrorCode::AclDenied
        );
        assert_eq!(
            h.capabilities
                .stop_execution(&second, &own_execution)
                .unwrap_err()
                .code,
            CapabilityErrorCode::AclDenied
        );
        h.grant(&h.second_caller_id, &h.task_registration, false, true, true);
        // Object is terminal now; authorization passed and TaskService returns conflict.
        assert_eq!(
            h.capabilities
                .cancel_request(&second, &own.request_id)
                .unwrap_err()
                .code,
            CapabilityErrorCode::Conflict
        );
        assert_eq!(
            h.capabilities
                .stop_execution(&second, &own_execution)
                .unwrap_err()
                .code,
            CapabilityErrorCode::Conflict
        );

        // Revocation immediately exposes nothing and blocks new triggers.
        h.grant(&h.caller_id, &h.task_registration, false, false, false);
        assert!(h.capabilities.targets(&caller).unwrap().is_empty());
        assert_eq!(
            h.capabilities
                .run_task(&caller, &h.task_registration, None, None)
                .unwrap_err()
                .code,
            CapabilityErrorCode::AclDenied
        );
        assert_eq!(
            h.capabilities
                .get_request(&caller, &receipt.request_id)
                .unwrap_err()
                .code,
            CapabilityErrorCode::NotFound
        );
        assert_eq!(
            h.capabilities
                .get_execution(&caller, &execution_id)
                .unwrap_err()
                .code,
            CapabilityErrorCode::NotFound
        );
        // Invalid idempotency key is rejected as invalid argument.
        h.grant(&h.caller_id, &h.task_registration, true, true, true);
        assert_eq!(
            h.capabilities
                .run_task(&caller, &h.task_registration, None, Some("bad key!"))
                .unwrap_err()
                .code,
            CapabilityErrorCode::InvalidArgument
        );
        let _ = T0;
    }

    #[test]
    fn execution_result_and_artifacts_are_terminal_last_attempt_bounded_and_cursor_bound() {
        let h = Harness::new("cap-results");
        let caller = h
            .capabilities
            .authenticate(&h.caller_token, GatewayEntryType::HttpApi)
            .unwrap();
        h.grant(&h.caller_id, &h.task_registration, true, true, false);
        let receipt = h
            .capabilities
            .run_task(&caller, &h.task_registration, None, None)
            .unwrap();
        let execution_id = h.wait_execution_terminal(&receipt.request_id);
        let snapshot = h.tasks.get_execution(&execution_id).unwrap().unwrap();
        let run_id = snapshot.run_id.clone().unwrap();
        h.db.with_write_txn(|tx| {
            for index in 0..55i64 {
                tx.execute(
                    "INSERT INTO structured_events
                         (execution_id, event_type, payload_json, seq, created_at)
                     VALUES (?1, 'result', ?2, ?3, ?4)",
                    params![
                        execution_id,
                        json!({
                            "title": format!("result-{index}"),
                            "items": [{"label": "count", "value": index}]
                        })
                        .to_string(),
                        index + 1,
                        T0
                    ],
                )?;
            }
            tx.execute(
                "INSERT INTO structured_events
                     (execution_id, event_type, payload_json, seq, created_at)
                 VALUES (?1, 'link', ?2, 56, ?3)",
                params![
                    execution_id,
                    json!({"label": "Report", "url": "https://example.test/report"}).to_string(),
                    T0
                ],
            )?;
            tx.execute(
                "INSERT INTO artifacts
                     (id, execution_id, run_id, kind, path, label, description,
                      available, truncated, created_at)
                 VALUES ('art-1', ?1, ?2, 'file', 'C:\\secret\\report.txt', 'Report',
                         'desc', 1, 0, ?3)",
                params![execution_id, run_id, T0],
            )?;
            Ok(())
        })
        .unwrap();

        let first = h
            .capabilities
            .get_execution_result(&caller, &execution_id, None)
            .unwrap();
        assert_eq!(first["executionId"], execution_id);
        assert_eq!(first["items"].as_array().unwrap().len(), 50);
        assert!(first["nextCursor"].as_str().is_some());
        assert_eq!(first["truncated"], false);
        let result_item = &first["items"][0];
        assert_eq!(result_item["type"], "result");
        assert_eq!(result_item["items"][0]["label"], "count");
        let cursor = first["nextCursor"].as_str().unwrap().to_string();
        let second = h
            .capabilities
            .get_execution_result(&caller, &execution_id, Some(&cursor))
            .unwrap();
        assert_eq!(second["items"].as_array().unwrap().len(), 6);
        assert!(second["nextCursor"].is_null());
        assert_eq!(second["items"][5]["type"], "link");
        assert_eq!(second["items"][5]["url"], "https://example.test/report");

        // Cursor is opaque and bound to caller + execution + surface.
        let second_caller = h
            .capabilities
            .authenticate(&h.second_caller_token, GatewayEntryType::HttpApi)
            .unwrap();
        h.grant(&h.second_caller_id, &h.task_registration, true, false, false);
        assert_eq!(
            h.capabilities
                .get_execution_result(&second_caller, &execution_id, Some(&cursor))
                .unwrap_err()
                .code,
            CapabilityErrorCode::InvalidArgument
        );
        assert_eq!(
            h.capabilities
                .get_execution_result(&caller, &execution_id, Some("not-a-cursor"))
                .unwrap_err()
                .code,
            CapabilityErrorCode::InvalidArgument
        );
        assert_eq!(
            h.capabilities
                .get_execution_result_scoped(
                    &caller,
                    Some(&h.other_task_registration),
                    &execution_id,
                    None
                )
                .unwrap_err()
                .code,
            CapabilityErrorCode::NotFound
        );

        let artifacts = h
            .capabilities
            .get_artifacts(&caller, &execution_id, None)
            .unwrap();
        let items = artifacts["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["artifactId"], "art-1");
        assert_eq!(items[0]["kind"], "file");
        assert_eq!(items[0]["label"], "Report");
        assert_eq!(items[0]["available"], true);
        assert!(items[0].get("path").is_none());
        assert!(!artifacts.to_string().contains("secret"));
    }

    #[test]
    fn service_control_requires_grants_and_reuses_service_service_receipts() {
        let h = Harness::new("cap-service");
        let caller = h
            .capabilities
            .authenticate(&h.caller_token, GatewayEntryType::HttpApi)
            .unwrap();
        let second = h
            .capabilities
            .authenticate(&h.second_caller_token, GatewayEntryType::Mcp)
            .unwrap();
        assert_eq!(
            h.capabilities
                .service_start(&caller, &h.service_registration)
                .unwrap_err()
                .code,
            CapabilityErrorCode::AclDenied
        );
        h.grant(&h.caller_id, &h.service_registration, true, true, false);
        assert_eq!(
            h.capabilities
                .service_restart(&caller, &h.service_registration)
                .unwrap_err()
                .code,
            CapabilityErrorCode::AclDenied
        );
        assert_eq!(
            h.capabilities
                .service_stop(&caller, &h.service_registration)
                .unwrap_err()
                .code,
            CapabilityErrorCode::AclDenied
        );

        let started = h
            .capabilities
            .service_start(&caller, &h.service_registration)
            .unwrap();
        assert_eq!(started.outcome, "started");
        assert!(started.session_id.is_some());
        let again = h
            .capabilities
            .service_start(&caller, &h.service_registration)
            .unwrap();
        assert_eq!(again.outcome, "already_running");
        assert_eq!(again.session_id, started.session_id);
        let status = h
            .capabilities
            .service_status(&caller, &h.service_registration)
            .unwrap();
        assert_eq!(status["registrationId"], h.service_registration);
        assert_eq!(status["kind"], "service");
        assert!(status["state"].is_string());
        assert_eq!(status["sessionId"], started.session_id.clone().unwrap());

        // Trigger-only second caller cannot observe/claim another caller's session.
        h.grant(
            &h.second_caller_id,
            &h.service_registration,
            false,
            true,
            false,
        );
        assert_eq!(
            h.capabilities
                .service_status(&second, &h.service_registration)
                .unwrap_err()
                .code,
            CapabilityErrorCode::NotFound
        );
        assert_eq!(
            h.capabilities
                .service_stop(&second, &h.service_registration)
                .unwrap_err()
                .code,
            CapabilityErrorCode::AclDenied
        );

        // Restart requires trigger+stop and returns the shared receipt.
        h.grant(&h.caller_id, &h.service_registration, true, true, true);
        h.grant(
            &h.second_caller_id,
            &h.service_registration,
            false,
            true,
            true,
        );
        let restarted = h
            .capabilities
            .service_restart(&caller, &h.service_registration)
            .unwrap();
        assert_eq!(restarted.outcome, "restarted");
        assert!(restarted.session_id.is_some());
        let restarted_by_second = h
            .capabilities
            .service_restart(&second, &h.service_registration)
            .unwrap();
        assert_eq!(restarted_by_second.outcome, "restarted");

        h.grant(&h.caller_id, &h.service_registration, true, true, true);
        let stopped = h
            .capabilities
            .service_stop(&caller, &h.service_registration)
            .unwrap();
        assert_eq!(stopped.outcome, "stopped");
    }

    #[test]
    fn watch_subscriptions_are_isolated_by_caller_and_mount_and_clean_on_disconnect() {
        let h = Harness::new("cap-watch");
        let caller_a = h
            .capabilities
            .authenticate(&h.caller_token, GatewayEntryType::HttpApi)
            .unwrap();
        let _caller_b = h
            .capabilities
            .authenticate(&h.second_caller_token, GatewayEntryType::HttpApi)
            .unwrap();
        h.grant(&h.caller_id, &h.task_registration, true, true, false);
        h.grant(&h.second_caller_id, &h.task_registration, true, true, false);

        let (started_rx, release_tx) = h.executor.hold_next();
        let receipt = h
            .capabilities
            .run_task(&caller_a, &h.task_registration, None, None)
            .unwrap();
        let execution_id = receipt.execution_id.clone().unwrap();
        started_rx
            .recv_timeout(StdDuration::from_secs(5))
            .expect("executor started");
        wait_until("execution running", || {
            let snapshot = h.tasks.get_execution(&execution_id).unwrap()?;
            (snapshot.status == ExecutionState::Running).then_some(())
        });

        // Unauthorized caller cannot subscribe.
        let (bad_cb, _bad_rx) = Harness::channel_watch();
        assert!(matches!(
            h.capabilities.watch_execution(
                "missing-caller",
                "mount-bad",
                &execution_id,
                bad_cb
            ),
            Err(CapabilityError {
                code: CapabilityErrorCode::Unauthorized,
                ..
            })
        ));

        // Two callers/mounts subscribe to the same execution independently.
        let (cb_a, rx_a) = Harness::channel_watch();
        let handle_a = h
            .capabilities
            .watch_execution(&h.caller_id, "mount-a", &execution_id, cb_a)
            .unwrap();
        let (cb_b, rx_b) = Harness::channel_watch();
        let handle_b = h
            .capabilities
            .watch_execution(&h.second_caller_id, "mount-b", &execution_id, cb_b)
            .unwrap();
        assert_eq!(h.capabilities.active_watch_subscriptions(), 2);
        assert_eq!(h.capabilities.active_watch_subscriptions_for_mount("mount-a"), 1);
        let first_a = rx_a.recv_timeout(StdDuration::from_secs(2)).unwrap();
        let first_b = rx_b.recv_timeout(StdDuration::from_secs(2)).unwrap();
        assert!(matches!(first_a, WatchFrame::Snapshot { .. }));
        assert!(matches!(first_b, WatchFrame::Snapshot { .. }));

        // Contract progress updates reach both subscriptions.
        assert!(h
            .tasks
            .record_attempt_event(
                &execution_id,
                1,
                &EventKind::Progress(ProgressEvent {
                    current: 1.0,
                    total: 3.0,
                    message: Some("step 1".into()),
                })
            )
            .unwrap());
        let _ = rx_a.recv_timeout(StdDuration::from_secs(2));
        let _ = rx_b.recv_timeout(StdDuration::from_secs(2));

        // Disconnect mount A only: its subscription is released, B keeps working.
        assert_eq!(h.capabilities.release_mount("mount-a"), 1);
        assert_eq!(h.capabilities.active_watch_subscriptions_for_mount("mount-a"), 0);
        assert_eq!(h.capabilities.active_watch_subscriptions_for_mount("mount-b"), 1);
        assert!(h
            .tasks
            .record_attempt_event(
                &execution_id,
                1,
                &EventKind::Progress(ProgressEvent {
                    current: 2.0,
                    total: 3.0,
                    message: Some("step 2".into()),
                })
            )
            .unwrap());
        assert!(rx_a.recv_timeout(StdDuration::from_millis(80)).is_err());
        let _ = rx_b.recv_timeout(StdDuration::from_secs(2));

        // Cancelling mount B sends `cancelled` and releases the subscription.
        assert_eq!(h.capabilities.cancel_mount("mount-b", "disconnected"), 1);
        match rx_b.recv_timeout(StdDuration::from_secs(2)).unwrap() {
            WatchFrame::Error { code, .. } => assert_eq!(code, WatchErrorCode::Cancelled),
            other => panic!("expected cancelled frame, got {other:?}"),
        }
        assert_eq!(h.capabilities.active_watch_subscriptions(), 0);

        // Connection cleanup also aborts every stream bound to the mount.
        let stream_one = h.capabilities.begin_stream("mount-conn");
        let _stream_two = h.capabilities.begin_stream("mount-conn");
        assert_eq!(h.capabilities.active_streams(), 2);
        h.capabilities.end_stream("mount-conn", &stream_one);
        assert_eq!(h.capabilities.active_streams(), 1);
        let (_watches, streams) = h.capabilities.connection_closed("mount-conn");
        assert_eq!(streams, 1);
        assert_eq!(h.capabilities.active_streams(), 0);
        assert!(!h.capabilities.unsubscribe(&handle_a));
        assert!(!h.capabilities.unsubscribe(&handle_b));

        release_tx.send(()).unwrap();
        h.wait_execution_terminal(&receipt.request_id);
        h.capabilities.release_all_mounts();
        assert_eq!(h.capabilities.active_watch_subscriptions(), 0);
    }
}
