//! Capability callers, error codes, ACL matrix and authorization queries.

use super::{row_flag, row_i64, row_text, CapabilitiesService, GatewayCapabilityKind};
use crate::application::ai_gateway::{
    AiGatewayError, AiGatewayErrorCode, GatewayEntryType, GatewayPrincipal, PrincipalType,
};
use crate::application::request_repository::{Principal, PrincipalType as RequestPrincipalType};
use crate::application::request_watch::{
    WatchAccess, WatchAuthorizer, WatchCaller, WatchError, WatchErrorCode,
};
use crate::application::service_service::{ServiceError, ServiceErrorCode};
use crate::application::task_service::{TaskAuthorizer, TaskError, TaskErrorCode};
use crate::infrastructure::db::{Database, DbError, ReadRow};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fmt;
use std::sync::Arc;
use std::time::Instant;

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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityTarget {
    pub registration_id: String,
    pub manifest_id: String,
    pub name: String,
    pub kind: String,
    pub status: String,
    pub grants: CapabilityGrants,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct TaskRunReceipt {
    pub request_id: String,
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ServiceControlReceipt {
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

// ---------------------------------------------------------------------------
// Task admission authorizer (also used by TaskService)
// ---------------------------------------------------------------------------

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
// Watch authorizer
// ---------------------------------------------------------------------------

pub(super) struct CapabilityWatchAuthorizer {
    pub(super) db: Arc<Database>,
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

impl CapabilitiesService {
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

    // -- ACL helpers -------------------------------------------------------

    pub(super) fn ensure_caller_active(
        &self,
        caller: &CapabilityCaller,
    ) -> Result<String, CapabilityError> {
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

    pub(super) fn live_registration(
        &self,
        registration_id: &str,
    ) -> Result<ReadRow, CapabilityError> {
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

    pub(super) fn grants_for(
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

    pub(super) fn require_target_grant(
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
}
