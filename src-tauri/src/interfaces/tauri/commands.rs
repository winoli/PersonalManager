//! Tauri IPC command surface (doc/02 §8.3, §13.1, §17; doc/04 §4).
//!
//! Every command is a thin, typed wrapper over the real application services
//! owned by [`crate::bootstrap::lifecycle::Lifecycle`]: reads go through
//! [`ReadModels`], writes go through `RegistrationService`, `TaskService` and
//! `ServiceService`. No command accepts SQL, shell commands or arbitrary
//! filesystem paths beyond a package directory for precheck/registration.
//!
//! Blocking database/process-actor work always runs on Tauri's blocking pool
//! (`spawn_blocking`) so the webview event loop is never stalled. Errors share
//! one stable JSON shape ([`IpcError`]) with a machine-readable snake_case
//! `code`, a human message, a source `detail`, and `retryable`.

use crate::application::ai_gateway::{
    AiGateway, AiGatewayError, AiGatewayErrorCode, AiProviderInput, AiProviderView,
    CallerScriptPermission, CallerScriptPermissionInput, CreatedExternalCaller,
    ExternalCallerInput, ExternalCallerView, GatewayAuditQuery, GatewayAuditRecord,
    GatewayCapability, GatewaySettings, GatewayStatus, GatewayUsageSummary, ModelRouteInput,
    ModelRouteView, PrincipalType, ProviderTestResult, ProxyResponse, ScriptAiPolicy,
};
use crate::application::capabilities::{
    CapabilityCaller, CapabilityError, CapabilityErrorCode, CapabilityTarget, TaskRunReceipt,
};
use crate::application::config_service::{
    ConfigError, ConfigErrorCode, ConfigImportApplyRequest, ConfigImportPreview, ConfigImportResult,
    ConfigService,
};
use crate::application::history_service::{
    ExecutionHistoryPage, ExecutionHistoryQuery, HistoryError, HistoryErrorCode, HistoryService,
    LogPage, LogPageQuery, LogTailQuery, RequestHistoryItem, RequestHistoryPage,
    RequestHistoryQuery, ServiceSessionDetail, ServiceSessionHistoryPage,
    ServiceSessionHistoryQuery,
};
use crate::application::management_service::{
    ManagementError, ManagementErrorCode, ManagementService, ServicePolicySnapshot,
    TaskPolicySnapshot, TaskScheduleDeleteResult, TaskSchedulePreview, TaskScheduleSnapshot,
};
use crate::application::notification_router::{
    DeliveryQuery, NotificationDeliveryRecord, NotificationRouterError, NotificationRouterErrorCode,
    NotificationRoute, NotificationRouteInput, QuietHours, TestNotificationResult,
};
use crate::infrastructure::channels::{NotificationChannelInput, NotificationChannelView};
use crate::application::read_models::{
    ActivityPage, ActivityQuery, AllowedAction, AppearanceSettings, ArchivedRegistrationDetail,
    DashboardSnapshot, ExecutionCard, ExecutionDetail, NotificationPage, NotificationQuery,
    NotificationReadState, ReadModelError, ReadModelErrorCode, ReadModels, ReadyLinkDto,
    ServiceDetail, ShellNavigationSnapshot, ShellSearchResponse, TaskDetail,
    UpdateAppearanceSettingsRequest,
};
use crate::application::plugin_kv::{
    KvUsage, PluginKvError, PluginKvErrorCode, PluginKvStore,
};
use crate::application::plugins::{
    AuthorizedTarget, BoundServiceAction, PluginActionManager, PluginActionRunView,
    PluginContributionsForTarget, PluginError, PluginErrorCode, PluginHostService,
    PluginPackageDetail, PluginReloadOutcome, PluginReloadRequest, PluginSlotKind,
    PluginThemeCatalog, ServiceBindingView, StartPluginActionRequest,
};
use crate::application::registration_service::{
    RegisterRequest, RegistrationError, RegistrationErrorCode, RegistrationPreview,
    RegistrationRecord, RegistrationService, ServicePolicy, TaskPolicy,
};
use crate::application::request_repository::{Principal, RequestReceipt, RequestView};
use crate::application::service_service::{ServiceError, ServiceErrorCode};
use crate::application::task_service::{
    ExecutionSnapshot, SubmitRequest, TaskError, TaskErrorCode,
};
use crate::bootstrap::lifecycle::Lifecycle;
use crate::interfaces::tauri::media_protocol::{
    MediaProtocol, MediaResolution, MediaResolveError, MediaResolveErrorCode,
};
use crate::domain::schedule::ScheduleSpec;
use crate::domain::service_state::ServiceState;
use crate::infrastructure::db::DbError;
use crate::platform::windows::notifications::{
    NotificationActivation, NotificationEntityType, NotificationEvent, NotificationLevel,
    NotificationSource,
};
use crate::protocol::event_parser::ScriptKind;
use crate::runtime::service_supervisor::{ServiceSnapshot, ServiceTrigger};
use chrono::SecondsFormat;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::fmt;
use std::path::{Path, PathBuf};
use tauri_plugin_opener::OpenerExt;

// ---------------------------------------------------------------------------
// IPC error envelope
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IpcErrorCode {
    Validation,
    NotFound,
    Conflict,
    Forbidden,
    Unavailable,
    IdempotencyUnavailable,
    QuotaExceeded,
    Storage,
    Internal,
}

impl IpcErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Validation => "validation",
            Self::NotFound => "not_found",
            Self::Conflict => "conflict",
            Self::Forbidden => "forbidden",
            Self::Unavailable => "unavailable",
            Self::IdempotencyUnavailable => "idempotency_unavailable",
            Self::QuotaExceeded => "quota_exceeded",
            Self::Storage => "storage",
            Self::Internal => "internal",
        }
    }
}

/// Unified error returned by every Tauri command (doc/02 §8.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpcError {
    pub code: IpcErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Optional structured detail (for example an authorization diff that a
    /// confirmation dialog must display); never contains secrets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Box<Value>>,
}

impl IpcError {
    pub fn new(code: IpcErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            detail: None,
            retryable: false,
            entity_id: None,
            run_id: None,
            data: None,
        }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }

    pub fn with_entity(mut self, entity_id: impl Into<String>) -> Self {
        self.entity_id = Some(entity_id.into());
        self
    }

    pub fn validation(message: impl Into<String>) -> Self {
        Self::new(IpcErrorCode::Validation, message)
    }

    pub fn storage(message: impl Into<String>) -> Self {
        Self::new(IpcErrorCode::Storage, message)
    }

    fn shutting_down() -> Self {
        Self::new(IpcErrorCode::Unavailable, "application is shutting down")
            .with_detail("shutting_down")
    }
}

impl fmt::Display for IpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for IpcError {}

impl From<tauri::Error> for IpcError {
    fn from(error: tauri::Error) -> Self {
        Self::new(IpcErrorCode::Internal, error.to_string()).with_detail("tauri")
    }
}

impl From<ReadModelError> for IpcError {
    fn from(error: ReadModelError) -> Self {
        let (code, detail) = match error.code {
            ReadModelErrorCode::Validation => (IpcErrorCode::Validation, "validation"),
            ReadModelErrorCode::NotFound => (IpcErrorCode::NotFound, "not_found"),
            ReadModelErrorCode::Storage => (IpcErrorCode::Storage, "storage"),
        };
        Self::new(code, error.message).with_detail(detail)
    }
}

impl From<ConfigError> for IpcError {
    fn from(error: ConfigError) -> Self {
        let (code, detail, retryable) = match error.code {
            ConfigErrorCode::Validation => (
                IpcErrorCode::Validation,
                error.detail.unwrap_or_else(|| "validation".to_string()),
                false,
            ),
            ConfigErrorCode::Conflict => (
                IpcErrorCode::Conflict,
                error.detail.unwrap_or_else(|| "conflict".to_string()),
                true,
            ),
            ConfigErrorCode::Storage => (
                IpcErrorCode::Storage,
                error.detail.unwrap_or_else(|| "storage".to_string()),
                false,
            ),
        };
        Self::new(code, error.message)
            .with_detail(detail)
            .retryable(retryable)
    }
}

impl From<AiGatewayError> for IpcError {
    fn from(error: AiGatewayError) -> Self {
        let (code, default_detail) = match error.code {
            AiGatewayErrorCode::Validation => (IpcErrorCode::Validation, "validation"),
            AiGatewayErrorCode::NotFound => (IpcErrorCode::NotFound, "not_found"),
            AiGatewayErrorCode::Conflict => (IpcErrorCode::Conflict, "conflict"),
            AiGatewayErrorCode::Forbidden => (IpcErrorCode::Forbidden, "forbidden"),
            AiGatewayErrorCode::Unauthorized => (IpcErrorCode::Forbidden, "unauthorized"),
            AiGatewayErrorCode::RateLimited => (IpcErrorCode::Conflict, "rate_limited"),
            AiGatewayErrorCode::Storage => (IpcErrorCode::Storage, "storage"),
            AiGatewayErrorCode::CredentialUnavailable => {
                (IpcErrorCode::Unavailable, "credential_unavailable")
            }
            AiGatewayErrorCode::Unavailable => (IpcErrorCode::Unavailable, "unavailable"),
        };
        Self::new(code, error.message)
            .with_detail(error.detail.unwrap_or_else(|| default_detail.to_string()))
            .retryable(
                error.retryable
                    || matches!(
                        code,
                        IpcErrorCode::Conflict | IpcErrorCode::Unavailable
                    ),
            )
    }
}

impl From<NotificationRouterError> for IpcError {
    fn from(error: NotificationRouterError) -> Self {
        let code = match error.code {
            NotificationRouterErrorCode::Validation => IpcErrorCode::Validation,
            NotificationRouterErrorCode::NotFound => IpcErrorCode::NotFound,
            NotificationRouterErrorCode::Conflict => IpcErrorCode::Conflict,
            NotificationRouterErrorCode::Storage => IpcErrorCode::Storage,
            NotificationRouterErrorCode::CredentialUnavailable => IpcErrorCode::Unavailable,
            NotificationRouterErrorCode::Unavailable => IpcErrorCode::Unavailable,
        };
        let detail = error.detail.unwrap_or_else(|| match code {
            IpcErrorCode::Validation => "validation".to_string(),
            IpcErrorCode::NotFound => "not_found".to_string(),
            IpcErrorCode::Conflict => "conflict".to_string(),
            IpcErrorCode::Unavailable => "unavailable".to_string(),
            _ => "storage".to_string(),
        });
        Self::new(code, error.message)
            .with_detail(detail)
            .retryable(error.retryable || code == IpcErrorCode::Conflict)
    }
}

impl From<ManagementError> for IpcError {
    fn from(error: ManagementError) -> Self {
        let code = match error.code {
            ManagementErrorCode::Validation => IpcErrorCode::Validation,
            ManagementErrorCode::Forbidden => IpcErrorCode::Forbidden,
            ManagementErrorCode::Unavailable => IpcErrorCode::Unavailable,
            ManagementErrorCode::NotFound => IpcErrorCode::NotFound,
            ManagementErrorCode::Storage => IpcErrorCode::Storage,
        };
        let detail = match error.detail {
            Some(detail) => detail,
            None => match code {
                IpcErrorCode::Validation => "validation".to_string(),
                IpcErrorCode::Forbidden => "forbidden".to_string(),
                IpcErrorCode::Unavailable => "unavailable".to_string(),
                IpcErrorCode::NotFound => "not_found".to_string(),
                _ => "storage".to_string(),
            },
        };
        Self::new(code, error.message).with_detail(detail)
    }
}

impl From<HistoryError> for IpcError {
    fn from(error: HistoryError) -> Self {
        let code = match error.code {
            HistoryErrorCode::Validation => IpcErrorCode::Validation,
            HistoryErrorCode::NotFound => IpcErrorCode::NotFound,
            HistoryErrorCode::Forbidden => IpcErrorCode::Forbidden,
            HistoryErrorCode::Storage => IpcErrorCode::Storage,
        };
        let detail = error.detail.unwrap_or_else(|| match code {
            IpcErrorCode::Validation => "validation".to_string(),
            IpcErrorCode::NotFound => "not_found".to_string(),
            IpcErrorCode::Forbidden => "forbidden".to_string(),
            _ => "storage".to_string(),
        });
        Self::new(code, error.message).with_detail(detail)
    }
}

impl From<TaskError> for IpcError {
    fn from(error: TaskError) -> Self {
        let (code, retryable) = match error.code {
            TaskErrorCode::InvalidArgument | TaskErrorCode::InvalidInput => {
                (IpcErrorCode::Validation, false)
            }
            TaskErrorCode::Forbidden => (IpcErrorCode::Forbidden, false),
            TaskErrorCode::TargetNotFound | TaskErrorCode::NotFound => {
                (IpcErrorCode::NotFound, false)
            }
            TaskErrorCode::TargetUnavailable => (IpcErrorCode::Unavailable, false),
            TaskErrorCode::Conflict => (IpcErrorCode::Conflict, true),
            TaskErrorCode::IdempotencyUnavailable => (IpcErrorCode::IdempotencyUnavailable, false),
            TaskErrorCode::Storage => (IpcErrorCode::Storage, false),
            TaskErrorCode::Internal => (IpcErrorCode::Internal, false),
        };
        Self::new(code, error.message)
            .with_detail(error.code.as_str())
            .retryable(retryable)
    }
}

impl From<ServiceError> for IpcError {
    fn from(error: ServiceError) -> Self {
        let (code, retryable) = match error.code {
            ServiceErrorCode::InvalidArgument => (IpcErrorCode::Validation, false),
            ServiceErrorCode::TargetNotFound => (IpcErrorCode::NotFound, false),
            ServiceErrorCode::TargetUnavailable => (IpcErrorCode::Unavailable, false),
            ServiceErrorCode::Conflict => (IpcErrorCode::Conflict, true),
            ServiceErrorCode::RestartAcceptedPendingConfirmation => (IpcErrorCode::Conflict, true),
            ServiceErrorCode::Storage => (IpcErrorCode::Storage, false),
            ServiceErrorCode::Internal => (IpcErrorCode::Internal, false),
        };
        Self::new(code, error.message)
            .with_detail(error.code.as_str())
            .retryable(retryable)
    }
}

fn registration_error_code_str(code: RegistrationErrorCode) -> &'static str {
    match code {
        RegistrationErrorCode::InvalidDirectory => "invalid_directory",
        RegistrationErrorCode::InvalidManifest => "invalid_manifest",
        RegistrationErrorCode::IncompatibleProtocol => "incompatible_protocol",
        RegistrationErrorCode::MissingCapability => "missing_capability",
        RegistrationErrorCode::PackagePathInvalid => "package_path_invalid",
        RegistrationErrorCode::TrustRequired => "trust_required",
        RegistrationErrorCode::PathConflict => "path_conflict",
        RegistrationErrorCode::ManifestIdConflict => "manifest_id_conflict",
        RegistrationErrorCode::RegistrationNotFound => "registration_not_found",
        RegistrationErrorCode::RegistrationArchived => "registration_archived",
        RegistrationErrorCode::IdentityChanged => "identity_changed",
        RegistrationErrorCode::ActiveRuns => "active_runs",
        RegistrationErrorCode::AuthorizationConfirmationRequired => {
            "authorization_confirmation_required"
        }
        RegistrationErrorCode::InvalidPolicy => "invalid_policy",
        RegistrationErrorCode::Storage => "storage",
    }
}

fn plugin_error_code_str(code: PluginErrorCode) -> String {
    match code {
        PluginErrorCode::RegistrationNotFound => "registration_not_found".to_string(),
        PluginErrorCode::RegistrationArchived => "registration_archived".to_string(),
        PluginErrorCode::NotPlugin => "not_plugin".to_string(),
        PluginErrorCode::InvalidArgument => "invalid_argument".to_string(),
        PluginErrorCode::InvalidSlot => "invalid_slot".to_string(),
        PluginErrorCode::InvalidWidgetOrder => "invalid_widget_order".to_string(),
        PluginErrorCode::InvalidMediaRoot => "invalid_media_root".to_string(),
        PluginErrorCode::InvalidDevUiUrl => "invalid_dev_ui_url".to_string(),
        PluginErrorCode::InvalidManifest => "invalid_manifest".to_string(),
        PluginErrorCode::InvalidDirectory => "invalid_directory".to_string(),
        PluginErrorCode::IncompatibleProtocol => "incompatible_protocol".to_string(),
        PluginErrorCode::MissingCapability => "missing_capability".to_string(),
        PluginErrorCode::PackagePathInvalid => "package_path_invalid".to_string(),
        PluginErrorCode::TrustRequired => "trust_required".to_string(),
        PluginErrorCode::IdentityChanged => "identity_changed".to_string(),
        PluginErrorCode::ActiveRuns => "active_runs".to_string(),
        PluginErrorCode::AuthorizationConfirmationRequired => {
            "authorization_confirmation_required".to_string()
        }
        PluginErrorCode::PermissionRequired => "permission_required".to_string(),
        PluginErrorCode::PermissionDenied => "acl_denied".to_string(),
        PluginErrorCode::ActionNotFound => "action_not_found".to_string(),
        PluginErrorCode::ActionRunNotFound => "run_not_found".to_string(),
        PluginErrorCode::ConcurrencyLimit => "concurrency_limit".to_string(),
        PluginErrorCode::SharedServiceConfirmationRequired => {
            "shared_service_confirmation_required".to_string()
        }
        PluginErrorCode::ServiceDependencyNotDeclared => {
            "service_dependency_not_declared".to_string()
        }
        PluginErrorCode::ServiceBindingNotFound => "service_binding_not_found".to_string(),
        PluginErrorCode::ServiceVersionIncompatible => "incompatible".to_string(),
        PluginErrorCode::ServiceUnavailable => "service_unavailable".to_string(),
        PluginErrorCode::Conflict => "conflict".to_string(),
        PluginErrorCode::Unavailable => "unavailable".to_string(),
        PluginErrorCode::Storage => "storage".to_string(),
        PluginErrorCode::Kv(code) => format!("{code:?}"),
    }
}

impl From<CapabilityError> for IpcError {
    fn from(error: CapabilityError) -> Self {
        let (code, detail, retryable) = match error.code {
            CapabilityErrorCode::Unauthorized | CapabilityErrorCode::Forbidden => {
                (IpcErrorCode::Forbidden, "forbidden", false)
            }
            CapabilityErrorCode::AclDenied => (IpcErrorCode::Forbidden, "acl_denied", false),
            CapabilityErrorCode::InvalidArgument => {
                (IpcErrorCode::Validation, "invalid_argument", false)
            }
            CapabilityErrorCode::NotFound => (IpcErrorCode::NotFound, "not_found", false),
            CapabilityErrorCode::Conflict => (IpcErrorCode::Conflict, "conflict", false),
            CapabilityErrorCode::NotReady => (IpcErrorCode::Conflict, "not_ready", false),
            CapabilityErrorCode::HistoryGone => (IpcErrorCode::NotFound, "history_gone", false),
            CapabilityErrorCode::RateLimited => {
                (IpcErrorCode::QuotaExceeded, "quota_exceeded", true)
            }
            CapabilityErrorCode::ConcurrencyLimit => {
                (IpcErrorCode::Conflict, "concurrency_limit", false)
            }
            CapabilityErrorCode::Unavailable => (
                IpcErrorCode::Unavailable,
                "gateway_unavailable",
                false,
            ),
            CapabilityErrorCode::Internal => {
                (IpcErrorCode::Internal, "internal_error", false)
            }
        };
        Self::new(code, error.message)
            .with_detail(detail)
            .retryable(retryable)
    }
}

impl From<PluginKvError> for IpcError {
    fn from(error: PluginKvError) -> Self {
        let (code, detail, retryable) = match error.code {
            PluginKvErrorCode::RegistrationNotFound => {
                (IpcErrorCode::NotFound, "registration_not_found", false)
            }
            PluginKvErrorCode::RegistrationArchived => {
                (IpcErrorCode::Conflict, "registration_archived", false)
            }
            PluginKvErrorCode::PermissionDenied => (IpcErrorCode::Forbidden, "forbidden", false),
            PluginKvErrorCode::InvalidKey | PluginKvErrorCode::InvalidValue => {
                (IpcErrorCode::Validation, "invalid_argument", false)
            }
            PluginKvErrorCode::QuotaExceeded | PluginKvErrorCode::MigrationOverflow => {
                (IpcErrorCode::QuotaExceeded, "quota_exceeded", false)
            }
            PluginKvErrorCode::MigrationStepMissing => {
                (IpcErrorCode::Conflict, "migration_step_missing", false)
            }
            PluginKvErrorCode::MigrationConflict => {
                (IpcErrorCode::Conflict, "migration_conflict", false)
            }
            PluginKvErrorCode::DowngradeRequiresClear => {
                (IpcErrorCode::Conflict, "downgrade_requires_clear", false)
            }
            PluginKvErrorCode::Storage => (IpcErrorCode::Storage, "storage", false),
        };
        Self::new(code, error.message)
            .with_detail(detail)
            .retryable(retryable)
    }
}

impl From<MediaResolveError> for IpcError {
    fn from(error: MediaResolveError) -> Self {
        let code = match error.code {
            MediaResolveErrorCode::InvalidArgument => IpcErrorCode::Validation,
            MediaResolveErrorCode::Forbidden => IpcErrorCode::Forbidden,
            MediaResolveErrorCode::NotFound => IpcErrorCode::NotFound,
            MediaResolveErrorCode::Internal => IpcErrorCode::Internal,
        };
        Self::new(code, error.message).with_detail(error.code.as_str())
    }
}

impl From<PluginError> for IpcError {
    fn from(error: PluginError) -> Self {
        let code = match error.code {
            PluginErrorCode::RegistrationNotFound
            | PluginErrorCode::ActionNotFound
            | PluginErrorCode::ActionRunNotFound
            | PluginErrorCode::ServiceBindingNotFound => IpcErrorCode::NotFound,
            PluginErrorCode::PermissionRequired
            | PluginErrorCode::PermissionDenied => IpcErrorCode::Forbidden,
            PluginErrorCode::ActiveRuns
            | PluginErrorCode::AuthorizationConfirmationRequired
            | PluginErrorCode::ConcurrencyLimit
            | PluginErrorCode::SharedServiceConfirmationRequired
            | PluginErrorCode::Conflict
            | PluginErrorCode::ServiceVersionIncompatible
            | PluginErrorCode::RegistrationArchived
            | PluginErrorCode::IdentityChanged => IpcErrorCode::Conflict,
            PluginErrorCode::Unavailable
            | PluginErrorCode::ServiceUnavailable
            | PluginErrorCode::TrustRequired => IpcErrorCode::Unavailable,
            PluginErrorCode::Storage | PluginErrorCode::Kv(_) => IpcErrorCode::Storage,
            PluginErrorCode::InvalidArgument
            | PluginErrorCode::InvalidSlot
            | PluginErrorCode::InvalidWidgetOrder
            | PluginErrorCode::InvalidMediaRoot
            | PluginErrorCode::InvalidDevUiUrl
            | PluginErrorCode::InvalidManifest
            | PluginErrorCode::InvalidDirectory
            | PluginErrorCode::IncompatibleProtocol
            | PluginErrorCode::MissingCapability
            | PluginErrorCode::PackagePathInvalid
            | PluginErrorCode::NotPlugin
            | PluginErrorCode::ServiceDependencyNotDeclared => IpcErrorCode::Validation,
        };
        let mut mapped = Self::new(code, error.message)
            .with_detail(plugin_error_code_str(error.code))
            .retryable(matches!(code, IpcErrorCode::Conflict | IpcErrorCode::Unavailable));
        mapped.data = error.detail.map(Box::new);
        mapped
    }
}

impl From<RegistrationError> for IpcError {
    fn from(error: RegistrationError) -> Self {
        let (code, retryable) = match error.code {
            RegistrationErrorCode::InvalidDirectory
            | RegistrationErrorCode::InvalidManifest
            | RegistrationErrorCode::IncompatibleProtocol
            | RegistrationErrorCode::MissingCapability
            | RegistrationErrorCode::PackagePathInvalid
            | RegistrationErrorCode::TrustRequired
            | RegistrationErrorCode::InvalidPolicy => (IpcErrorCode::Validation, false),
            RegistrationErrorCode::PathConflict
            | RegistrationErrorCode::ManifestIdConflict
            | RegistrationErrorCode::RegistrationArchived
            | RegistrationErrorCode::IdentityChanged
            | RegistrationErrorCode::AuthorizationConfirmationRequired => {
                (IpcErrorCode::Conflict, false)
            }
            RegistrationErrorCode::ActiveRuns => (IpcErrorCode::Conflict, true),
            RegistrationErrorCode::RegistrationNotFound => (IpcErrorCode::NotFound, false),
            RegistrationErrorCode::Storage => (IpcErrorCode::Storage, false),
        };
        let mut mapped = Self::new(code, error.message)
            .with_detail(registration_error_code_str(error.code))
            .retryable(retryable);
        if let Some(conflict) = error.conflicts_with {
            mapped = mapped.with_entity(conflict);
        }
        mapped
    }
}

impl From<DbError> for IpcError {
    fn from(error: DbError) -> Self {
        let detail = match &error {
            DbError::Sqlite(_) => "sqlite",
            DbError::Io(_) => "io",
            DbError::Migration { .. } => "migration",
            DbError::PoisonedLock => "poisoned_lock",
            DbError::Msg(_) => "msg",
        };
        Self::storage(error.to_string()).with_detail(detail)
    }
}

// ---------------------------------------------------------------------------
// Command request / response DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistrationConflict {
    pub registration_id: String,
    pub manifest_id: String,
    pub path: String,
}

impl From<crate::application::registration_service::ConflictInfo> for RegistrationConflict {
    fn from(info: crate::application::registration_service::ConflictInfo) -> Self {
        Self {
            registration_id: info.registration_id,
            manifest_id: info.manifest_id,
            path: info.path,
        }
    }
}

/// Preview returned by `precheckRegistration`. Deliberately excludes the raw
/// manifest snapshot (`manifestJson`) — only validated metadata is exposed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrecheckResult {
    pub canonical_path: String,
    pub manifest_id: String,
    pub name: String,
    pub version: String,
    pub kind: String,
    pub protocol_version: String,
    pub negotiated_core: String,
    pub capabilities: Vec<String>,
    pub missing_optional: Vec<String>,
    pub package_fingerprint: String,
    pub requires_trust_confirmation: bool,
    pub path_conflict: Option<RegistrationConflict>,
    pub manifest_id_conflict: Option<RegistrationConflict>,
}

impl From<RegistrationPreview> for PrecheckResult {
    fn from(preview: RegistrationPreview) -> Self {
        Self {
            canonical_path: preview.canonical_path,
            manifest_id: preview.manifest_id,
            name: preview.name,
            version: preview.version,
            kind: script_kind_str(preview.kind).to_string(),
            protocol_version: preview.protocol_version,
            negotiated_core: preview.negotiated_core,
            capabilities: preview.capabilities,
            missing_optional: preview.missing_optional,
            package_fingerprint: preview.package_fingerprint,
            requires_trust_confirmation: preview.requires_trust_confirmation,
            path_conflict: preview.path_conflict.map(Into::into),
            manifest_id_conflict: preview.manifest_id_conflict.map(Into::into),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterPackageRequest {
    pub directory: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub trust_confirmed: bool,
    #[serde(default)]
    pub task_policy: Option<TaskPolicy>,
    #[serde(default)]
    pub service_policy: Option<ServicePolicy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterPackageResult {
    pub registration_id: String,
    pub manifest_id: String,
    pub name: String,
    pub version: Option<String>,
    pub kind: String,
    pub path: String,
    pub protocol_version: Option<i64>,
    pub trusted: bool,
    pub auto_start: bool,
    pub available: bool,
    pub package_generation: i64,
    pub package_fingerprint: Option<String>,
    pub negotiation_summary: Option<String>,
    pub authorization_revision: i64,
    pub kv_version: i64,
    pub task_definition_id: Option<String>,
    pub service_definition_id: Option<String>,
    pub revision: i64,
}

impl RegisterPackageResult {
    fn from_record(record: RegistrationRecord, revision: i64) -> Self {
        Self {
            registration_id: record.id,
            manifest_id: record.manifest_id,
            name: record.name,
            version: record.version,
            kind: script_kind_str(record.kind).to_string(),
            path: record.path,
            protocol_version: record.protocol_version,
            trusted: record.trusted,
            auto_start: record.auto_start,
            available: record.available,
            package_generation: record.package_generation,
            package_fingerprint: record.package_fingerprint,
            negotiation_summary: record.negotiation_summary,
            authorization_revision: record.authorization_revision,
            kv_version: record.kv_version,
            task_definition_id: record.task_definition_id,
            service_definition_id: record.service_definition_id,
            revision,
        }
    }
}

/// Result of a service start/stop/restart command. The service actor may still
/// be settling (`starting`, `stopping`, or pending confirmation); callers
/// re-read `getServiceDetail` for authoritative state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceActionSnapshot {
    pub revision: i64,
    pub registration_id: String,
    pub state: ServiceState,
    pub session_id: Option<String>,
    pub recovery_chain_id: Option<String>,
    pub restart_attempt: u32,
    pub restart_budget_used: u32,
    pub remaining_restarts: u32,
    pub pid: Option<u32>,
    pub ready_url: Option<String>,
    pub ready_message: Option<String>,
    pub ready_links: Vec<ReadyLinkDto>,
    pub next_restart_at: Option<String>,
    pub stop_requested: bool,
}

impl ServiceActionSnapshot {
    fn from_snapshot(registration_id: &str, snapshot: ServiceSnapshot, revision: i64) -> Self {
        let (ready_url, ready_message, ready_links) = match snapshot.ready {
            Some(ready) => (
                Some(ready.url),
                ready.message,
                ready
                    .links
                    .into_iter()
                    .map(|link| ReadyLinkDto {
                        label: link.label,
                        url: link.url,
                    })
                    .collect(),
            ),
            None => (None, None, Vec::new()),
        };
        Self {
            revision,
            registration_id: registration_id.to_string(),
            state: snapshot.state,
            session_id: snapshot.session_id,
            recovery_chain_id: snapshot.recovery_chain_id,
            restart_attempt: snapshot.restart_attempt,
            restart_budget_used: snapshot.restart_budget_used,
            remaining_restarts: snapshot.remaining_restarts,
            pid: snapshot.pid,
            ready_url,
            ready_message,
            ready_links,
            next_restart_at: snapshot
                .next_restart_at
                .map(|at| at.to_rfc3339_opts(SecondsFormat::Millis, true)),
            stop_requested: snapshot.stop_requested,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveRegistrationResult {
    pub registration_id: String,
    pub clear_kv: bool,
    pub revision: i64,
}

fn script_kind_str(kind: ScriptKind) -> &'static str {
    match kind {
        ScriptKind::Task => "task",
        ScriptKind::Service => "service",
        ScriptKind::Plugin => "plugin",
    }
}

/// `window.pm.notify.send` payload (PMSP §6.2 / doc/03 §27.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginNotificationPayload {
    pub level: String,
    pub title: String,
    pub message: String,
}

fn plugin_bridge_invalid_argument(message: impl Into<String>) -> IpcError {
    IpcError::new(IpcErrorCode::Validation, message).with_detail("invalid_argument")
}

fn validate_notification_title(title: &str) -> Result<(), IpcError> {
    let count = title.chars().count();
    if title.trim().is_empty() || count > 120 {
        return Err(plugin_bridge_invalid_argument(
            "notification title must contain 1..=120 characters",
        ));
    }
    Ok(())
}

fn validate_notification_message(message: &str) -> Result<(), IpcError> {
    let count = message.chars().count();
    if message.trim().is_empty() || count > 1000 {
        return Err(plugin_bridge_invalid_argument(
            "notification message must contain 1..=1000 characters",
        ));
    }
    Ok(())
}

/// `window.pm.ai.*` DTOs (PMSP §6.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginAiModel {
    pub alias: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginAiModels {
    pub default_model: Option<String>,
    pub models: Vec<PluginAiModel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginAiUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginAiChatResponse {
    pub id: String,
    pub model: String,
    pub content: String,
    pub finish_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<PluginAiUsage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginAiStreamChunk {
    pub delta: String,
    #[serde(default)]
    pub finish_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginAiStreamResult {
    pub chunks: Vec<PluginAiStreamChunk>,
    pub response: PluginAiChatResponse,
}

struct ValidatedPluginAiChat {
    model: Option<String>,
    messages: Vec<Value>,
    temperature: Option<Value>,
    max_tokens: Option<u64>,
}

fn validate_plugin_ai_chat_request(request: Value) -> Result<ValidatedPluginAiChat, IpcError> {
    let Some(object) = request.as_object() else {
        return Err(plugin_bridge_invalid_argument(
            "AI chat request must be a JSON object",
        ));
    };
    if let Some(extra) = object
        .keys()
        .find(|key| !matches!(key.as_str(), "model" | "messages" | "temperature" | "max_tokens"))
    {
        return Err(plugin_bridge_invalid_argument(format!(
            "unexpected AI chat request field `{extra}`"
        )));
    }
    let model = match object.get("model") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) if !raw.trim().is_empty() => Some(raw.trim().to_string()),
        Some(_) => {
            return Err(plugin_bridge_invalid_argument(
                "model must be a non-empty string",
            ))
        }
    };
    let Some(Value::Array(items)) = object.get("messages") else {
        return Err(plugin_bridge_invalid_argument(
            "messages must be a non-empty array",
        ));
    };
    if items.is_empty() {
        return Err(plugin_bridge_invalid_argument(
            "messages must be a non-empty array",
        ));
    }
    let mut messages = Vec::with_capacity(items.len());
    for item in items {
        let Some(message) = item.as_object() else {
            return Err(plugin_bridge_invalid_argument(
                "each message must be an object with role and content",
            ));
        };
        if let Some(extra) = message
            .keys()
            .find(|key| !matches!(key.as_str(), "role" | "content"))
        {
            return Err(plugin_bridge_invalid_argument(format!(
                "unexpected message field `{extra}`"
            )));
        }
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .filter(|role| matches!(*role, "system" | "user" | "assistant"));
        let Some(role) = role else {
            return Err(plugin_bridge_invalid_argument(
                "message role must be system, user or assistant",
            ));
        };
        let Some(content) = message.get("content").and_then(Value::as_str) else {
            return Err(plugin_bridge_invalid_argument(
                "message content must be a string",
            ));
        };
        messages.push(json!({"role": role, "content": content}));
    }
    let temperature = match object.get("temperature") {
        None | Some(Value::Null) => None,
        Some(Value::Number(number)) if number.as_f64().is_some() => {
            Some(Value::Number(number.clone()))
        }
        Some(_) => {
            return Err(plugin_bridge_invalid_argument(
                "temperature must be a number",
            ))
        }
    };
    let max_tokens = match object.get("max_tokens") {
        None | Some(Value::Null) => None,
        Some(Value::Number(number)) => match number.as_u64() {
            Some(value) if value >= 1 => Some(value),
            _ => {
                return Err(plugin_bridge_invalid_argument(
                    "max_tokens must be a positive integer",
                ))
            }
        },
        Some(_) => {
            return Err(plugin_bridge_invalid_argument(
                "max_tokens must be a positive integer",
            ))
        }
    };
    Ok(ValidatedPluginAiChat {
        model,
        messages,
        temperature,
        max_tokens,
    })
}

fn build_plugin_gateway_request(
    validated: ValidatedPluginAiChat,
    model: &str,
    stream: bool,
) -> Value {
    let mut object = Map::new();
    object.insert("model".to_string(), json!(model));
    object.insert("messages".to_string(), Value::Array(validated.messages));
    if let Some(temperature) = validated.temperature {
        object.insert("temperature".to_string(), temperature);
    }
    if let Some(max_tokens) = validated.max_tokens {
        object.insert("max_tokens".to_string(), json!(max_tokens));
    }
    if stream {
        object.insert("stream".to_string(), json!(true));
    }
    Value::Object(object)
}

fn plugin_ai_usage_from_value(value: &Value) -> Option<PluginAiUsage> {
    let usage = value.get("usage")?;
    if !usage.is_object() {
        return None;
    }
    let prompt = usage
        .get("prompt_tokens")
        .or_else(|| usage.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let completion = usage
        .get("completion_tokens")
        .or_else(|| usage.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total = usage
        .get("total_tokens")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| prompt.saturating_add(completion));
    Some(PluginAiUsage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: total,
    })
}

fn plugin_ai_usage_from_response(response: &ProxyResponse) -> Option<PluginAiUsage> {
    if response.input_tokens.is_none() && response.output_tokens.is_none() {
        return None;
    }
    let prompt = response.input_tokens.unwrap_or(0);
    let completion = response.output_tokens.unwrap_or(0);
    Some(PluginAiUsage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: prompt.saturating_add(completion),
    })
}

struct ParsedPluginAiStream {
    chunks: Vec<PluginAiStreamChunk>,
    content: String,
    finish_reason: Option<String>,
    usage: Option<PluginAiUsage>,
    id: Option<String>,
}

fn parse_plugin_ai_stream(body: &str) -> ParsedPluginAiStream {
    let mut parsed = ParsedPluginAiStream {
        chunks: Vec::new(),
        content: String::new(),
        finish_reason: None,
        usage: None,
        id: None,
    };
    for line in body.lines() {
        let line = line.trim();
        let Some(payload) = line.strip_prefix("data:") else {
            continue;
        };
        let payload = payload.trim();
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(payload) else {
            continue;
        };
        if parsed.id.is_none() {
            parsed.id = value
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
        if let Some(usage) = plugin_ai_usage_from_value(&value) {
            parsed.usage = Some(usage);
        }
        let Some(choice) = value
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
        else {
            continue;
        };
        let text = choice
            .get("delta")
            .and_then(|delta| delta.get("content"))
            .and_then(Value::as_str)
            .or_else(|| {
                choice
                    .get("message")
                    .and_then(|message| message.get("content"))
                    .and_then(Value::as_str)
            });
        let finish = choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(text) = text {
            if !text.is_empty() {
                parsed.content.push_str(text);
                parsed.chunks.push(PluginAiStreamChunk {
                    delta: text.to_string(),
                    finish_reason: finish.clone(),
                });
            }
        }
        if let Some(reason) = finish {
            parsed.finish_reason = Some(reason.clone());
            let already_marked = parsed
                .chunks
                .last()
                .is_some_and(|chunk| chunk.finish_reason.as_deref() == Some(reason.as_str()));
            if !already_marked {
                parsed.chunks.push(PluginAiStreamChunk {
                    delta: String::new(),
                    finish_reason: Some(reason),
                });
            }
        }
    }
    parsed
}

fn plugin_ai_proxy_error(response: &ProxyResponse) -> IpcError {
    let body = response.json_body();
    let error = body.as_ref().and_then(|value| value.get("error"));
    let code = response
        .error_code
        .clone()
        .or_else(|| {
            error
                .and_then(|value| value.get("code"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    let message = error
        .and_then(|value| value.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("AI gateway request failed")
        .to_string();
    let (ipc_code, detail) = match code.as_str() {
        "invalid_request" | "max_tokens_exceeded" | "upstream_rejected" => {
            (IpcErrorCode::Validation, "invalid_argument")
        }
        "model_forbidden" | "policy_disabled" | "token_scope_forbidden" => {
            (IpcErrorCode::Forbidden, "forbidden")
        }
        "model_not_found" => (IpcErrorCode::NotFound, "not_found"),
        "rpm_limit" | "daily_request_limit" | "daily_token_limit" => {
            (IpcErrorCode::QuotaExceeded, "quota_exceeded")
        }
        "concurrency_limit" => (IpcErrorCode::Conflict, "concurrency_limit"),
        "upstream_unavailable" => (IpcErrorCode::Unavailable, "gateway_unavailable"),
        "storage" => (IpcErrorCode::Storage, "storage"),
        _ => match response.status_code {
            400 => (IpcErrorCode::Validation, "invalid_argument"),
            401 | 403 => (IpcErrorCode::Forbidden, "forbidden"),
            404 => (IpcErrorCode::NotFound, "not_found"),
            429 => (IpcErrorCode::QuotaExceeded, "quota_exceeded"),
            502 | 503 => (IpcErrorCode::Unavailable, "gateway_unavailable"),
            _ => (IpcErrorCode::Internal, "internal_error"),
        },
    };
    IpcError::new(ipc_code, message).with_detail(detail)
}

/// `window.pm.capabilities.serviceDependency` DTO (PMSP §6.2 / §29).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginServiceDependency {
    pub manifest_id: String,
    pub state: String,
    pub registration_id: Option<String>,
    pub version: Option<String>,
    pub session_id: Option<String>,
    pub url: Option<String>,
}

const MAX_EXTERNAL_URL_CHARS: usize = 2048;

fn validate_external_open_url(raw: &str) -> Result<String, IpcError> {
    if raw.is_empty()
        || raw.chars().count() > MAX_EXTERNAL_URL_CHARS
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(plugin_bridge_invalid_argument(
            "external URL must be a single http/https URL up to 2048 characters",
        ));
    }
    let parsed = url::Url::parse(raw)
        .map_err(|_| plugin_bridge_invalid_argument("external URL is not a valid absolute URL"))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(plugin_bridge_invalid_argument(
            "openExternalUrl only allows http:// and https:// URLs",
        ));
    }
    Ok(parsed.to_string())
}

// ---------------------------------------------------------------------------
// Shared application state
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct AppState {
    lifecycle: Lifecycle,
    read_models: ReadModels,
    history: HistoryService,
    plugin_actions: std::sync::Arc<PluginActionManager>,
    media_protocol: std::sync::Arc<MediaProtocol>,
}

impl AppState {
    #[allow(dead_code)]
    pub fn new(lifecycle: Lifecycle, data_dir: PathBuf) -> Self {
        let read_models = ReadModels::new(lifecycle.database());
        let history = HistoryService::new(lifecycle.database(), data_dir);
        let plugin_actions = lifecycle.plugin_actions();
        let media_protocol = lifecycle.media_protocol();
        Self {
            lifecycle,
            read_models,
            history,
            plugin_actions,
            media_protocol,
        }
    }

    pub fn lifecycle(&self) -> &Lifecycle {
        &self.lifecycle
    }

    #[allow(dead_code)]
    pub fn media_protocol(&self) -> std::sync::Arc<MediaProtocol> {
        self.media_protocol.clone()
    }

    // -- Reads --------------------------------------------------------------

    pub fn get_shell_navigation(&self) -> Result<ShellNavigationSnapshot, IpcError> {
        use crate::application::read_models::{GatewayNavStatus, GatewayNavSummary};

        let status = self.get_gateway_status()?;
        let nav_status = if status.listening {
            GatewayNavStatus::Ready
        } else if status.bind_error.is_some() {
            GatewayNavStatus::Error
        } else {
            GatewayNavStatus::Idle
        };
        let gateway_nav = GatewayNavSummary {
            status: nav_status,
            active_alerts: status.circuit_principals.len() as u32,
        };
        self.read_models
            .shell_navigation_with_gateway(gateway_nav)
            .map_err(Into::into)
    }

    pub fn get_dashboard(&self) -> Result<DashboardSnapshot, IpcError> {
        self.read_models.dashboard().map_err(Into::into)
    }

    pub fn get_activity_page(&self, query: ActivityQuery) -> Result<ActivityPage, IpcError> {
        self.read_models
            .activity_page(&query)
            .map_err(Into::into)
    }

    pub fn get_archived_registration_detail(
        &self,
        registration_id: &str,
        activity_cursor: Option<i64>,
        activity_limit: Option<u32>,
    ) -> Result<ArchivedRegistrationDetail, IpcError> {
        self.read_models
            .archived_registration_detail(registration_id, activity_cursor, activity_limit)
            .map_err(Into::into)
    }

    pub fn get_task_detail(&self, registration_id: &str) -> Result<TaskDetail, IpcError> {
        let mut detail = self.read_models.task_detail(registration_id)?;
        let tasks = self.lifecycle.task_service();
        for card in &mut detail.active_executions {
            if let Some(snapshot) = tasks.get_execution(&card.execution_id)? {
                apply_execution_snapshot(card, &snapshot);
            }
        }
        detail.next_retry_at = detail
            .active_executions
            .iter()
            .filter_map(|card| card.next_retry_at.clone())
            .min();
        if self.lifecycle.is_shutting_down() {
            deny_allowed_action(
                &mut detail.allowed_actions,
                "run",
                "application is shutting down",
            );
        }
        Ok(detail)
    }

    pub fn get_service_detail(&self, registration_id: &str) -> Result<ServiceDetail, IpcError> {
        let mut detail = self.read_models.service_detail(registration_id)?;
        if self.lifecycle.is_shutting_down() {
            for action in ["start", "restart"] {
                deny_allowed_action(
                    &mut detail.allowed_actions,
                    action,
                    "application is shutting down",
                );
            }
        }
        Ok(detail)
    }

    pub fn get_execution_detail(&self, execution_id: &str) -> Result<ExecutionDetail, IpcError> {
        let mut detail = self.read_models.execution_detail(execution_id)?;
        if let Some(snapshot) = self.lifecycle.task_service().get_execution(execution_id)? {
            apply_execution_snapshot(&mut detail.execution, &snapshot);
        }
        Ok(detail)
    }

    pub fn get_appearance_settings(&self) -> Result<AppearanceSettings, IpcError> {
        self.read_models.appearance_settings().map_err(Into::into)
    }

    pub fn search_shell(
        &self,
        query: &str,
        limit: Option<u32>,
    ) -> Result<ShellSearchResponse, IpcError> {
        self.read_models
            .search_shell(query, limit)
            .map_err(Into::into)
    }

    pub fn get_notifications(
        &self,
        query: NotificationQuery,
    ) -> Result<NotificationPage, IpcError> {
        self.read_models
            .notification_page(&query)
            .map_err(Into::into)
    }

    // -- Notification channels / routes / quiet hours ---------------------

    pub fn list_notification_channels(
        &self,
    ) -> Result<Vec<NotificationChannelView>, IpcError> {
        self.lifecycle
            .notification_router()
            .list_channels()
            .map_err(Into::into)
    }

    pub fn create_notification_channel(
        &self,
        input: NotificationChannelInput,
    ) -> Result<NotificationChannelView, IpcError> {
        self.lifecycle
            .notification_router()
            .create_channel(input)
            .map_err(Into::into)
    }

    pub fn update_notification_channel(
        &self,
        channel_id: &str,
        input: NotificationChannelInput,
    ) -> Result<NotificationChannelView, IpcError> {
        self.lifecycle
            .notification_router()
            .update_channel(channel_id, input)
            .map_err(Into::into)
    }

    pub fn delete_notification_channel(&self, channel_id: &str) -> Result<(), IpcError> {
        self.lifecycle
            .notification_router()
            .delete_channel(channel_id)
            .map_err(Into::into)
    }

    pub fn test_notification_channel(
        &self,
        channel_id: &str,
    ) -> Result<TestNotificationResult, IpcError> {
        self.lifecycle
            .notification_router()
            .test_send(channel_id)
            .map_err(Into::into)
    }

    pub fn list_notification_routes(&self) -> Result<Vec<NotificationRoute>, IpcError> {
        self.lifecycle
            .notification_router()
            .list_routes()
            .map_err(Into::into)
    }

    pub fn create_notification_route(
        &self,
        input: NotificationRouteInput,
    ) -> Result<NotificationRoute, IpcError> {
        self.lifecycle
            .notification_router()
            .create_route(input)
            .map_err(Into::into)
    }

    pub fn update_notification_route(
        &self,
        route_id: &str,
        input: NotificationRouteInput,
    ) -> Result<NotificationRoute, IpcError> {
        self.lifecycle
            .notification_router()
            .update_route(route_id, input)
            .map_err(Into::into)
    }

    pub fn delete_notification_route(&self, route_id: &str) -> Result<(), IpcError> {
        self.lifecycle
            .notification_router()
            .delete_route(route_id)
            .map_err(Into::into)
    }

    pub fn get_notification_deliveries(
        &self,
        query: DeliveryQuery,
    ) -> Result<Vec<NotificationDeliveryRecord>, IpcError> {
        self.lifecycle
            .notification_router()
            .list_deliveries(query)
            .map_err(Into::into)
    }

    pub fn get_quiet_hours(&self) -> Result<QuietHours, IpcError> {
        self.lifecycle
            .notification_router()
            .get_quiet_hours()
            .map_err(Into::into)
    }

    pub fn update_quiet_hours(&self, quiet_hours: QuietHours) -> Result<QuietHours, IpcError> {
        self.lifecycle
            .notification_router()
            .set_quiet_hours(quiet_hours)
            .map_err(Into::into)
    }

    // -- AI gateway configuration / governance ----------------------------

    pub fn ai_gateway(&self) -> crate::application::ai_gateway::AiGateway {
        self.lifecycle.ai_gateway()
    }

    pub fn get_gateway_settings(&self) -> Result<GatewaySettings, IpcError> {
        self.ai_gateway().get_gateway_settings().map_err(Into::into)
    }

    pub fn update_gateway_settings(
        &self,
        settings: GatewaySettings,
    ) -> Result<GatewaySettings, IpcError> {
        let saved = self
            .ai_gateway()
            .update_gateway_settings(settings)
            .map_err(IpcError::from)?;
        self.sync_gateway_listener(&saved)?;
        Ok(saved)
    }

    pub fn start_gateway(&self) -> Result<GatewayStatus, IpcError> {
        let mut settings = self.ai_gateway().get_gateway_settings()?;
        self.lifecycle
            .gateway_http()
            .start(settings.port)
            .map_err(|message| {
                IpcError::new(IpcErrorCode::Unavailable, message)
                    .with_detail("gateway_bind_failed")
                    .retryable(true)
            })?;
        if !settings.enabled {
            settings.enabled = true;
            self.ai_gateway()
                .update_gateway_settings(settings)
                .map_err(IpcError::from)?;
        }
        self.get_gateway_status()
    }

    pub fn stop_gateway(&self) -> Result<GatewayStatus, IpcError> {
        self.lifecycle.gateway_http().stop();
        let settings = self.ai_gateway().get_gateway_settings()?;
        if settings.enabled {
            self.ai_gateway()
                .update_gateway_settings(GatewaySettings {
                    enabled: false,
                    ..settings
                })
                .map_err(IpcError::from)?;
        }
        self.get_gateway_status()
    }

    fn sync_gateway_listener(&self, settings: &GatewaySettings) -> Result<(), IpcError> {
        if settings.enabled {
            self.lifecycle
                .gateway_http()
                .start(settings.port)
                .map_err(|message| {
                    IpcError::new(IpcErrorCode::Unavailable, message)
                        .with_detail("gateway_bind_failed")
                        .retryable(true)
                })?;
        } else {
            self.lifecycle.gateway_http().stop();
        }
        Ok(())
    }

    pub fn get_gateway_status(&self) -> Result<GatewayStatus, IpcError> {
        let mut status = self.ai_gateway().get_gateway_status()?;
        let server = self.lifecycle.gateway_http();
        status.listening = server.is_listening();
        status.bind_error = server.last_bind_error();
        if let Some(addr) = server.local_addr() {
            status.listen_address = addr.to_string();
        }
        Ok(status)
    }

    pub fn get_gateway_usage_summary(&self) -> Result<GatewayUsageSummary, IpcError> {
        self.ai_gateway().usage_summary().map_err(Into::into)
    }

    pub fn list_ai_providers(&self) -> Result<Vec<AiProviderView>, IpcError> {
        self.ai_gateway().list_ai_providers().map_err(Into::into)
    }

    pub fn get_ai_provider(&self, provider_id: &str) -> Result<AiProviderView, IpcError> {
        self.ai_gateway()
            .get_ai_provider(provider_id)
            .map_err(Into::into)
    }

    pub fn create_ai_provider(&self, input: AiProviderInput) -> Result<AiProviderView, IpcError> {
        self.ai_gateway().create_ai_provider(input).map_err(Into::into)
    }

    pub fn update_ai_provider(
        &self,
        provider_id: &str,
        input: AiProviderInput,
    ) -> Result<AiProviderView, IpcError> {
        self.ai_gateway()
            .update_ai_provider(provider_id, input)
            .map_err(Into::into)
    }

    pub fn delete_ai_provider(&self, provider_id: &str) -> Result<(), IpcError> {
        self.ai_gateway()
            .delete_ai_provider(provider_id)
            .map_err(Into::into)
    }

    pub fn test_ai_provider(&self, provider_id: &str) -> Result<ProviderTestResult, IpcError> {
        self.ai_gateway()
            .test_ai_provider(provider_id)
            .map_err(Into::into)
    }

    pub fn list_ai_model_routes(&self) -> Result<Vec<ModelRouteView>, IpcError> {
        self.ai_gateway().list_ai_model_routes().map_err(Into::into)
    }

    pub fn get_ai_model_route(&self, route_id: &str) -> Result<ModelRouteView, IpcError> {
        self.ai_gateway()
            .get_ai_model_route(route_id)
            .map_err(Into::into)
    }

    pub fn create_ai_model_route(
        &self,
        input: ModelRouteInput,
    ) -> Result<ModelRouteView, IpcError> {
        self.ai_gateway()
            .create_ai_model_route(input)
            .map_err(Into::into)
    }

    pub fn update_ai_model_route(
        &self,
        route_id: &str,
        input: ModelRouteInput,
    ) -> Result<ModelRouteView, IpcError> {
        self.ai_gateway()
            .update_ai_model_route(route_id, input)
            .map_err(Into::into)
    }

    pub fn delete_ai_model_route(&self, route_id: &str) -> Result<(), IpcError> {
        self.ai_gateway()
            .delete_ai_model_route(route_id)
            .map_err(Into::into)
    }

    pub fn get_script_ai_policy(
        &self,
        registration_id: &str,
    ) -> Result<Option<ScriptAiPolicy>, IpcError> {
        self.ai_gateway()
            .get_script_ai_policy(registration_id)
            .map_err(Into::into)
    }

    pub fn save_script_ai_policy(
        &self,
        policy: ScriptAiPolicy,
    ) -> Result<ScriptAiPolicy, IpcError> {
        self.ai_gateway()
            .save_script_ai_policy(policy)
            .map_err(Into::into)
    }

    pub fn delete_script_ai_policy(&self, registration_id: &str) -> Result<(), IpcError> {
        self.ai_gateway()
            .delete_script_ai_policy(registration_id)
            .map_err(Into::into)
    }

    pub fn list_external_callers(&self) -> Result<Vec<ExternalCallerView>, IpcError> {
        self.ai_gateway().list_external_callers().map_err(Into::into)
    }

    pub fn get_external_caller(&self, caller_id: &str) -> Result<ExternalCallerView, IpcError> {
        self.ai_gateway()
            .get_external_caller(caller_id)
            .map_err(Into::into)
    }

    pub fn create_external_caller(
        &self,
        input: ExternalCallerInput,
    ) -> Result<CreatedExternalCaller, IpcError> {
        self.ai_gateway()
            .create_external_caller(input)
            .map_err(Into::into)
    }

    pub fn update_external_caller(
        &self,
        caller_id: &str,
        input: ExternalCallerInput,
    ) -> Result<ExternalCallerView, IpcError> {
        self.ai_gateway()
            .update_external_caller(caller_id, input)
            .map_err(Into::into)
    }

    pub fn delete_external_caller(&self, caller_id: &str) -> Result<(), IpcError> {
        self.ai_gateway()
            .delete_external_caller(caller_id)
            .map_err(Into::into)
    }

    pub fn set_external_caller_enabled(
        &self,
        caller_id: &str,
        enabled: bool,
    ) -> Result<ExternalCallerView, IpcError> {
        self.ai_gateway()
            .set_external_caller_enabled(caller_id, enabled)
            .map_err(Into::into)
    }

    pub fn rotate_external_caller_token(
        &self,
        caller_id: &str,
    ) -> Result<CreatedExternalCaller, IpcError> {
        self.ai_gateway()
            .rotate_external_caller_token(caller_id)
            .map_err(Into::into)
    }

    pub fn revoke_external_caller_token(
        &self,
        caller_id: &str,
    ) -> Result<ExternalCallerView, IpcError> {
        self.ai_gateway()
            .revoke_external_caller_token(caller_id)
            .map_err(Into::into)
    }

    pub fn list_caller_script_permissions(
        &self,
        principal_type: PrincipalType,
        principal_id: &str,
    ) -> Result<Vec<CallerScriptPermission>, IpcError> {
        self.ai_gateway()
            .list_caller_script_permissions(principal_type, principal_id)
            .map_err(Into::into)
    }

    pub fn set_caller_script_permission(
        &self,
        input: CallerScriptPermissionInput,
    ) -> Result<CallerScriptPermission, IpcError> {
        self.ai_gateway()
            .set_caller_script_permission(input)
            .map_err(Into::into)
    }

    pub fn delete_caller_script_permission(
        &self,
        principal_type: PrincipalType,
        principal_id: &str,
        registration_id: &str,
    ) -> Result<(), IpcError> {
        self.ai_gateway()
            .delete_caller_script_permission(principal_type, principal_id, registration_id)
            .map_err(Into::into)
    }

    pub fn get_gateway_audit(
        &self,
        query: GatewayAuditQuery,
    ) -> Result<Vec<GatewayAuditRecord>, IpcError> {
        self.ai_gateway()
            .list_gateway_audit(query)
            .map_err(Into::into)
    }

    pub fn export_config(&self) -> Result<Value, IpcError> {
        let db = self.lifecycle.database();
        ConfigService::new(db.as_ref())
            .export_config()
            .map_err(Into::into)
    }

    pub fn preview_config_import(&self, content: &str) -> Result<ConfigImportPreview, IpcError> {
        let db = self.lifecycle.database();
        ConfigService::new(db.as_ref())
            .preview_import(content)
            .map_err(Into::into)
    }

    pub fn apply_config_import(
        &self,
        request: ConfigImportApplyRequest,
    ) -> Result<ConfigImportResult, IpcError> {
        let db = self.lifecycle.database();
        ConfigService::new(db.as_ref())
            .apply_import(&request)
            .map_err(Into::into)
    }

    // -- Schedule / policy management --------------------------------------

    pub fn preview_task_schedule(
        &self,
        spec: &ScheduleSpec,
        count: Option<u32>,
    ) -> Result<TaskSchedulePreview, IpcError> {
        let db = self.lifecycle.database();
        let scheduler = self.lifecycle.scheduler();
        ManagementService::new(db.as_ref(), &scheduler, self.lifecycle.is_shutting_down())
            .preview_schedule(spec, count)
            .map_err(Into::into)
    }

    pub fn get_task_schedule(
        &self,
        registration_id: &str,
    ) -> Result<Option<TaskScheduleSnapshot>, IpcError> {
        let db = self.lifecycle.database();
        let scheduler = self.lifecycle.scheduler();
        ManagementService::new(db.as_ref(), &scheduler, self.lifecycle.is_shutting_down())
            .get_schedule(registration_id)
            .map_err(Into::into)
    }

    pub fn save_task_schedule(
        &self,
        registration_id: &str,
        spec: &ScheduleSpec,
        enabled: Option<bool>,
        scheduled_inputs: Option<serde_json::Value>,
    ) -> Result<TaskScheduleSnapshot, IpcError> {
        let db = self.lifecycle.database();
        let scheduler = self.lifecycle.scheduler();
        ManagementService::new(db.as_ref(), &scheduler, self.lifecycle.is_shutting_down())
            .save_schedule_with_inputs(registration_id, spec, enabled, scheduled_inputs)
            .map_err(Into::into)
    }

    pub fn set_task_schedule_enabled(
        &self,
        registration_id: &str,
        enabled: bool,
    ) -> Result<TaskScheduleSnapshot, IpcError> {
        let db = self.lifecycle.database();
        let scheduler = self.lifecycle.scheduler();
        ManagementService::new(db.as_ref(), &scheduler, self.lifecycle.is_shutting_down())
            .set_schedule_enabled(registration_id, enabled)
            .map_err(Into::into)
    }

    pub fn delete_task_schedule(
        &self,
        registration_id: &str,
    ) -> Result<TaskScheduleDeleteResult, IpcError> {
        let db = self.lifecycle.database();
        let scheduler = self.lifecycle.scheduler();
        ManagementService::new(db.as_ref(), &scheduler, self.lifecycle.is_shutting_down())
            .delete_schedule(registration_id)
            .map_err(Into::into)
    }

    pub fn update_task_policy(
        &self,
        registration_id: &str,
        policy: &TaskPolicy,
    ) -> Result<TaskPolicySnapshot, IpcError> {
        let db = self.lifecycle.database();
        let scheduler = self.lifecycle.scheduler();
        ManagementService::new(db.as_ref(), &scheduler, self.lifecycle.is_shutting_down())
            .update_task_policy(registration_id, policy)
            .map_err(Into::into)
    }

    pub fn update_service_policy(
        &self,
        registration_id: &str,
        policy: &ServicePolicy,
    ) -> Result<ServicePolicySnapshot, IpcError> {
        let db = self.lifecycle.database();
        let scheduler = self.lifecycle.scheduler();
        ManagementService::new(db.as_ref(), &scheduler, self.lifecycle.is_shutting_down())
            .update_service_policy(registration_id, policy)
            .map_err(Into::into)
    }

    // -- Writes -------------------------------------------------------------

    pub fn update_appearance_settings(
        &self,
        request: UpdateAppearanceSettingsRequest,
    ) -> Result<AppearanceSettings, IpcError> {
        self.read_models
            .update_appearance_settings(&request)
            .map_err(Into::into)
    }

    pub fn mark_notifications_read(
        &self,
        through_activity_id: Option<i64>,
    ) -> Result<NotificationReadState, IpcError> {
        self.read_models
            .mark_notifications_read(through_activity_id)
            .map_err(Into::into)
    }

    pub fn mark_notification_ids_read(
        &self,
        ids: &[i64],
    ) -> Result<NotificationReadState, IpcError> {
        self.read_models
            .mark_notification_ids_read(ids)
            .map_err(Into::into)
    }

    pub fn precheck_registration(&self, directory: &str) -> Result<PrecheckResult, IpcError> {
        let db = self.lifecycle.database();
        let preview = RegistrationService::new(&db)
            .precheck(Path::new(directory))
            .map_err(IpcError::from)?;
        Ok(preview.into())
    }

    pub fn register_package(
        &self,
        request: RegisterPackageRequest,
    ) -> Result<RegisterPackageResult, IpcError> {
        let db = self.lifecycle.database();
        let register = RegisterRequest {
            directory: PathBuf::from(&request.directory),
            display_name: request.display_name,
            trust_confirmed: request.trust_confirmed,
            task_policy: request.task_policy,
            service_policy: request.service_policy,
        };
        let record = RegistrationService::new(&db)
            .register(register)
            .map_err(IpcError::from)?;
        let revision = db.current_revision().map_err(IpcError::from)?;
        Ok(RegisterPackageResult::from_record(record, revision))
    }

    // -- Plugin hosting -----------------------------------------------------

    pub fn get_plugin_package_detail(
        &self,
        registration_id: &str,
    ) -> Result<PluginPackageDetail, IpcError> {
        let db = self.lifecycle.database();
        PluginHostService::new(&db)
            .package_detail(registration_id)
            .map_err(Into::into)
    }

    pub fn resolve_plugin_media(
        &self,
        registration_id: &str,
        local_path: &str,
    ) -> Result<MediaResolution, IpcError> {
        self.media_protocol
            .resolve_media(registration_id, local_path)
            .map_err(Into::into)
    }

    pub fn resolve_plugin_media_artifact(
        &self,
        registration_id: &str,
        execution_id: &str,
        artifact_id: &str,
    ) -> Result<MediaResolution, IpcError> {
        self.media_protocol
            .resolve_artifact(registration_id, execution_id, artifact_id)
            .map_err(Into::into)
    }

    pub fn set_plugin_slot_enabled(
        &self,
        registration_id: &str,
        slot: PluginSlotKind,
        slot_id: &str,
        enabled: bool,
    ) -> Result<PluginPackageDetail, IpcError> {
        let db = self.lifecycle.database();
        PluginHostService::new(&db)
            .set_slot_enabled(registration_id, slot, slot_id, enabled)
            .map_err(Into::into)
    }

    pub fn set_plugin_widget_order(
        &self,
        registration_id: &str,
        order: Vec<String>,
    ) -> Result<PluginPackageDetail, IpcError> {
        let db = self.lifecycle.database();
        PluginHostService::new(&db)
            .set_widget_order(registration_id, &order)
            .map_err(Into::into)
    }

    pub fn set_plugin_permissions(
        &self,
        registration_id: &str,
        permissions: Vec<String>,
        confirmed: bool,
    ) -> Result<PluginPackageDetail, IpcError> {
        let db = self.lifecycle.database();
        let detail = PluginHostService::new(&db)
            .set_permissions(registration_id, &permissions, confirmed)
            .map_err(IpcError::from)?;
        if !detail.permissions.iter().any(|permission| permission == "actions") {
            self.plugin_actions.cancel_all_for_registration(registration_id);
        }
        // Permission changes revoke every in-memory media token issued for
        // this registration (doc/02 §4, doc/03 §27).
        self.media_protocol.revoke_registration(registration_id);
        Ok(detail)
    }

    pub fn set_plugin_authorized_targets(
        &self,
        registration_id: &str,
        targets: Vec<AuthorizedTarget>,
    ) -> Result<PluginPackageDetail, IpcError> {
        let db = self.lifecycle.database();
        PluginHostService::new(&db)
            .set_authorized_targets(registration_id, &targets)
            .map_err(Into::into)
    }

    pub fn set_plugin_media_roots(
        &self,
        registration_id: &str,
        roots: Vec<String>,
    ) -> Result<PluginPackageDetail, IpcError> {
        let db = self.lifecycle.database();
        let detail = PluginHostService::new(&db)
            .set_allowed_media_roots(registration_id, &roots)
            .map_err(IpcError::from)?;
        self.media_protocol.revoke_registration(registration_id);
        Ok(detail)
    }

    pub fn set_plugin_dev_ui_url(
        &self,
        registration_id: &str,
        dev_ui_url: Option<String>,
    ) -> Result<PluginPackageDetail, IpcError> {
        let db = self.lifecycle.database();
        let gateway_port = self
            .ai_gateway()
            .get_gateway_settings()
            .map(|settings| settings.port)
            .unwrap_or(crate::application::plugins::DEFAULT_HOST_GATEWAY_PORT);
        PluginHostService::new(&db)
            .set_dev_ui_url(registration_id, dev_ui_url.as_deref(), gateway_port)
            .map_err(Into::into)
    }

    pub fn set_plugin_action_concurrency(
        &self,
        registration_id: &str,
        limit: Option<u8>,
    ) -> Result<PluginPackageDetail, IpcError> {
        let db = self.lifecycle.database();
        PluginHostService::new(&db)
            .set_action_concurrency_limit(registration_id, limit)
            .map_err(Into::into)
    }

    pub fn reload_plugin(
        &self,
        request: PluginReloadRequest,
    ) -> Result<PluginReloadOutcome, IpcError> {
        let db = self.lifecycle.database();
        let outcome = PluginHostService::new(&db)
            .reload_plugin(&request)
            .map_err(IpcError::from)?;
        self.media_protocol
            .revoke_registration(&request.registration_id);
        Ok(outcome)
    }

    pub fn list_plugin_action_runs(
        &self,
        registration_id: &str,
        limit: Option<u32>,
    ) -> Result<Vec<PluginActionRunView>, IpcError> {
        self.plugin_actions
            .list_runs(registration_id, limit)
            .map_err(Into::into)
    }

    pub fn start_plugin_action(
        &self,
        request: StartPluginActionRequest,
    ) -> Result<PluginActionRunView, IpcError> {
        if self.lifecycle.is_shutting_down() {
            return Err(IpcError::shutting_down());
        }
        self.plugin_actions.start(request).map_err(Into::into)
    }

    pub fn cancel_plugin_action(&self, run_id: &str) -> Result<PluginActionRunView, IpcError> {
        self.plugin_actions.cancel(run_id).map_err(Into::into)
    }

    pub fn get_plugin_kv_usage(&self, registration_id: &str) -> Result<KvUsage, IpcError> {
        let db = self.lifecycle.database();
        Ok(PluginHostService::new(&db)
            .package_detail(registration_id)
            .map_err(IpcError::from)?
            .kv_usage)
    }

    pub fn clear_plugin_kv(&self, registration_id: &str) -> Result<usize, IpcError> {
        let db = self.lifecycle.database();
        let removed = PluginKvStore::new(&db)
            .clear(registration_id)
            .map_err(PluginError::from)
            .map_err(IpcError::from)?;
        Ok(removed)
    }

    // -- window.pm host bridge (PMSP §6.2 / doc/03 §27.3) -------------------

    pub fn get_plugin_kv(
        &self,
        registration_id: &str,
        key: &str,
    ) -> Result<Option<Value>, IpcError> {
        let db = self.lifecycle.database();
        PluginKvStore::new(&db)
            .get(registration_id, key)
            .map_err(IpcError::from)
    }

    pub fn set_plugin_kv(
        &self,
        registration_id: &str,
        key: &str,
        value: Value,
    ) -> Result<(), IpcError> {
        let db = self.lifecycle.database();
        PluginKvStore::new(&db)
            .set(registration_id, key, &value)
            .map(|_| ())
            .map_err(IpcError::from)
    }

    pub fn delete_plugin_kv(&self, registration_id: &str, key: &str) -> Result<(), IpcError> {
        let db = self.lifecycle.database();
        PluginKvStore::new(&db)
            .delete(registration_id, key)
            .map_err(IpcError::from)
    }

    pub fn list_plugin_kv_keys(&self, registration_id: &str) -> Result<Vec<String>, IpcError> {
        let db = self.lifecycle.database();
        PluginKvStore::new(&db)
            .list_keys(registration_id)
            .map_err(IpcError::from)
    }

    pub fn send_plugin_notification(
        &self,
        registration_id: &str,
        payload: PluginNotificationPayload,
    ) -> Result<(), IpcError> {
        let db = self.lifecycle.database();
        let detail = PluginHostService::new(&db)
            .package_detail(registration_id)
            .map_err(IpcError::from)?;
        if detail.kind != "plugin" || !detail.trusted || !detail.available {
            return Err(IpcError::new(
                IpcErrorCode::Forbidden,
                "registration is not an available plugin",
            )
            .with_detail("forbidden"));
        }
        if !detail
            .permissions
            .iter()
            .any(|permission| permission == "notify")
        {
            return Err(IpcError::new(
                IpcErrorCode::Forbidden,
                "notify permission is required",
            )
            .with_detail("forbidden"));
        }
        let level = match payload.level.as_str() {
            "info" => NotificationLevel::Info,
            "warning" => NotificationLevel::Warning,
            "error" => NotificationLevel::Error,
            _ => {
                return Err(plugin_bridge_invalid_argument(
                    "notification level must be one of info, warning, error",
                ))
            }
        };
        validate_notification_title(&payload.title)?;
        validate_notification_message(&payload.message)?;
        let event = NotificationEvent {
            source: NotificationSource::Registration(registration_id.to_string()),
            level,
            title: payload.title,
            message: payload.message,
            activation: NotificationActivation::new(
                NotificationEntityType::Activity,
                registration_id,
                None,
            ),
        };
        self.lifecycle
            .publish_notification(event)
            .map_err(|error| {
                IpcError::new(IpcErrorCode::Storage, error.to_string())
                    .with_detail("notification_publish_failed")
            })?;
        Ok(())
    }

    pub fn validate_plugin_open_url(
        &self,
        registration_id: &str,
        url: &str,
    ) -> Result<String, IpcError> {
        let db = self.lifecycle.database();
        let detail = PluginHostService::new(&db)
            .package_detail(registration_id)
            .map_err(IpcError::from)?;
        if detail.kind != "plugin" || !detail.trusted || !detail.available {
            return Err(IpcError::new(
                IpcErrorCode::Forbidden,
                "registration is not an available plugin",
            )
            .with_detail("forbidden"));
        }
        if !detail
            .permissions
            .iter()
            .any(|permission| permission == "host.open")
        {
            return Err(IpcError::new(
                IpcErrorCode::Forbidden,
                "host.open permission is required",
            )
            .with_detail("forbidden"));
        }
        validate_external_open_url(url)
    }

    pub fn validate_plugin_reveal_path(
        &self,
        registration_id: &str,
        local_path: &str,
    ) -> Result<PathBuf, IpcError> {
        self.media_protocol
            .validate_reveal_path(registration_id, local_path)
            .map_err(Into::into)
    }

    // -- window.pm AI gateway (PMSP §6.2 / doc/03 §27.3) -------------------

    fn require_plugin_ai_access(&self, registration_id: &str) -> Result<(), IpcError> {
        let db = self.lifecycle.database();
        let detail = PluginHostService::new(&db)
            .package_detail(registration_id)
            .map_err(IpcError::from)?;
        if !detail.trusted
            || !detail.available
            || !detail
                .permissions
                .iter()
                .any(|permission| permission == "ai.gateway")
        {
            return Err(IpcError::new(
                IpcErrorCode::Forbidden,
                "ai.gateway permission is required",
            )
            .with_detail("forbidden"));
        }
        Ok(())
    }

    fn require_gateway_enabled(&self) -> Result<(), IpcError> {
        let settings = self
            .ai_gateway()
            .get_gateway_settings()
            .map_err(IpcError::from)?;
        if !settings.enabled {
            return Err(IpcError::new(
                IpcErrorCode::Unavailable,
                "AI gateway is not enabled",
            )
            .with_detail("gateway_unavailable"));
        }
        Ok(())
    }

    fn resolve_plugin_chat_model(
        gateway: &AiGateway,
        registration_id: &str,
        requested: Option<String>,
    ) -> Result<String, IpcError> {
        if let Some(model) = requested {
            return Ok(model);
        }
        let policy = gateway
            .get_script_ai_policy(registration_id)
            .map_err(IpcError::from)?;
        match policy {
            Some(policy) if policy.enabled => policy.default_model.ok_or_else(|| {
                plugin_bridge_invalid_argument("defaultModel is null; request.model is required")
            }),
            Some(_) => Err(IpcError::new(
                IpcErrorCode::Forbidden,
                "script AI policy is disabled",
            )
            .with_detail("forbidden")),
            None => Err(IpcError::new(
                IpcErrorCode::Forbidden,
                "script AI policy is not configured",
            )
            .with_detail("forbidden")),
        }
    }

    fn complete_plugin_chat(
        response: ProxyResponse,
        alias: &str,
        stream: bool,
    ) -> Result<PluginAiStreamResult, IpcError> {
        if response.status_code != 200 {
            return Err(plugin_ai_proxy_error(&response));
        }
        if stream {
            let parsed = parse_plugin_ai_stream(&response.body);
            let usage = parsed
                .usage
                .or_else(|| plugin_ai_usage_from_response(&response));
            let id = parsed.id.unwrap_or_else(|| {
                format!("chatcmpl-{}", response.audit_id.unwrap_or_default())
            });
            let chat = PluginAiChatResponse {
                id,
                model: alias.to_string(),
                content: parsed.content,
                finish_reason: parsed.finish_reason,
                usage,
            };
            return Ok(PluginAiStreamResult {
                chunks: parsed.chunks,
                response: chat,
            });
        }
        let body: Value = serde_json::from_str(&response.body).map_err(|_| {
            IpcError::new(
                IpcErrorCode::Internal,
                "AI gateway response is not valid JSON",
            )
            .with_detail("internal_error")
        })?;
        let id = body
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| {
                format!("chatcmpl-{}", response.audit_id.unwrap_or_default())
            });
        let choice = body
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first());
        let content = choice
            .and_then(|choice| choice.get("message"))
            .and_then(|message| message.get("content"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let finish_reason = choice
            .and_then(|choice| choice.get("finish_reason"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let usage = plugin_ai_usage_from_value(&body)
            .or_else(|| plugin_ai_usage_from_response(&response));
        Ok(PluginAiStreamResult {
            chunks: Vec::new(),
            response: PluginAiChatResponse {
                id,
                model: alias.to_string(),
                content,
                finish_reason,
                usage,
            },
        })
    }

    pub fn plugin_ai_models(&self, registration_id: &str) -> Result<PluginAiModels, IpcError> {
        self.require_plugin_ai_access(registration_id)?;
        self.require_gateway_enabled()?;
        let gateway = self.ai_gateway();
        let policy = gateway
            .get_script_ai_policy(registration_id)
            .map_err(IpcError::from)?
            .ok_or_else(|| {
                IpcError::new(
                    IpcErrorCode::Forbidden,
                    "script AI policy is not configured",
                )
                .with_detail("forbidden")
            })?;
        if !policy.enabled {
            return Err(IpcError::new(
                IpcErrorCode::Forbidden,
                "script AI policy is disabled",
            )
            .with_detail("forbidden"));
        }
        let routes = gateway.list_ai_model_routes().map_err(IpcError::from)?;
        let enabled: Vec<&str> = routes
            .iter()
            .filter(|route| route.enabled)
            .map(|route| route.alias.as_str())
            .collect();
        let models = policy
            .allowed_models
            .iter()
            .filter(|alias| enabled.iter().any(|candidate| candidate == &alias.as_str()))
            .map(|alias| PluginAiModel {
                alias: alias.clone(),
                label: None,
            })
            .collect();
        Ok(PluginAiModels {
            default_model: policy.default_model,
            models,
        })
    }

    pub fn plugin_ai_chat(
        &self,
        registration_id: &str,
        request: Value,
    ) -> Result<PluginAiChatResponse, IpcError> {
        self.require_plugin_ai_access(registration_id)?;
        self.require_gateway_enabled()?;
        let validated = validate_plugin_ai_chat_request(request)?;
        let gateway = self.ai_gateway();
        let alias = Self::resolve_plugin_chat_model(&gateway, registration_id, validated.model.clone())?;
        let gateway_request = build_plugin_gateway_request(validated, &alias, false);
        let response = gateway.proxy_chat_completion_for_plugin(registration_id, gateway_request);
        Ok(Self::complete_plugin_chat(response, &alias, false)?.response)
    }

    pub fn plugin_ai_chat_stream(
        &self,
        registration_id: &str,
        request: Value,
    ) -> Result<PluginAiStreamResult, IpcError> {
        self.require_plugin_ai_access(registration_id)?;
        self.require_gateway_enabled()?;
        let validated = validate_plugin_ai_chat_request(request)?;
        let gateway = self.ai_gateway();
        let alias = Self::resolve_plugin_chat_model(&gateway, registration_id, validated.model.clone())?;
        let gateway_request = build_plugin_gateway_request(validated, &alias, true);
        let response = gateway.proxy_chat_completion_for_plugin(registration_id, gateway_request);
        Self::complete_plugin_chat(response, &alias, true)
    }

    pub fn abort_plugin_ai_stream(
        &self,
        registration_id: &str,
        stream_id: &str,
    ) -> Result<(), IpcError> {
        self.require_plugin_ai_access(registration_id)?;
        if stream_id.trim().is_empty() {
            return Err(plugin_bridge_invalid_argument(
                "streamId must be a non-empty string",
            ));
        }
        Ok(())
    }

    // -- window.pm capabilities facade (PMSP §6.2 / doc/03 §28–§30) --------

    fn plugin_capability_caller(&self, registration_id: &str) -> Result<CapabilityCaller, IpcError> {
        self.lifecycle
            .capabilities()
            .plugin_caller(registration_id)
            .map_err(IpcError::from)
    }

    pub fn list_plugin_capability_targets(
        &self,
        registration_id: &str,
    ) -> Result<Vec<CapabilityTarget>, IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .targets(&caller)
            .map_err(IpcError::from)
    }

    pub fn get_plugin_capability_task_status(
        &self,
        registration_id: &str,
        target_registration_id: &str,
    ) -> Result<CapabilityTarget, IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .task_status(&caller, target_registration_id)
            .map_err(IpcError::from)
    }

    pub fn run_plugin_capability_task(
        &self,
        registration_id: &str,
        target_registration_id: &str,
        inputs: Option<Map<String, Value>>,
        idempotency_key: Option<&str>,
    ) -> Result<TaskRunReceipt, IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .run_task(&caller, target_registration_id, inputs, idempotency_key)
            .map_err(IpcError::from)
    }

    pub fn get_plugin_capability_request(
        &self,
        registration_id: &str,
        request_id: &str,
    ) -> Result<Value, IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .get_request(&caller, request_id)
            .map_err(IpcError::from)
    }

    pub fn cancel_plugin_capability_request(
        &self,
        registration_id: &str,
        request_id: &str,
    ) -> Result<Value, IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .cancel_request(&caller, request_id)
            .map_err(IpcError::from)
    }

    pub fn get_plugin_capability_execution(
        &self,
        registration_id: &str,
        execution_id: &str,
    ) -> Result<Value, IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .get_execution(&caller, execution_id)
            .map_err(IpcError::from)
    }

    pub fn get_plugin_capability_execution_result(
        &self,
        registration_id: &str,
        execution_id: &str,
        cursor: Option<&str>,
    ) -> Result<Value, IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .get_execution_result(&caller, execution_id, cursor)
            .map_err(IpcError::from)
    }

    pub fn get_plugin_capability_artifacts(
        &self,
        registration_id: &str,
        execution_id: &str,
        cursor: Option<&str>,
    ) -> Result<Value, IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .get_artifacts(&caller, execution_id, cursor)
            .map_err(IpcError::from)
    }

    pub fn stop_plugin_capability_execution(
        &self,
        registration_id: &str,
        execution_id: &str,
    ) -> Result<(), IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .stop_execution(&caller, execution_id)
            .map_err(IpcError::from)?;
        Ok(())
    }

    pub fn get_plugin_capability_service_status(
        &self,
        registration_id: &str,
        target_registration_id: &str,
    ) -> Result<Value, IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .service_status(&caller, target_registration_id)
            .map_err(IpcError::from)
    }

    pub fn get_plugin_capability_service_dependency(
        &self,
        registration_id: &str,
        manifest_id: &str,
    ) -> Result<PluginServiceDependency, IpcError> {
        let capabilities = self.lifecycle.capabilities();
        let caller = capabilities
            .plugin_caller(registration_id)
            .map_err(IpcError::from)?;
        if manifest_id.trim().is_empty() {
            return Err(plugin_bridge_invalid_argument(
                "manifestId must be a non-empty string",
            ));
        }
        let db = self.lifecycle.database();
        let services = self.lifecycle.service_service();
        let view = PluginHostService::new(&db)
            .service_dependency_view(registration_id, manifest_id, Some(&services))
            .map_err(|error| {
                if error.code == PluginErrorCode::ServiceDependencyNotDeclared {
                    plugin_bridge_invalid_argument(
                        "service dependency is not declared by this plugin",
                    )
                } else {
                    IpcError::from(error)
                }
            })?;
        let can_read = match &view.service_registration_id {
            Some(service_registration_id) => capabilities
                .ai_gateway()
                .has_script_permission(
                    PrincipalType::Plugin,
                    &caller.caller_id,
                    service_registration_id,
                    GatewayCapability::Read,
                )
                .map_err(IpcError::from)?,
            None => false,
        };
        if !can_read || view.service_registration_id.is_none() {
            return Ok(PluginServiceDependency {
                manifest_id: manifest_id.to_string(),
                state: "unbound".to_string(),
                registration_id: None,
                version: None,
                session_id: None,
                url: None,
            });
        }
        let state = match serde_json::to_value(view.state) {
            Ok(Value::String(state)) => state,
            _ => "unbound".to_string(),
        };
        Ok(PluginServiceDependency {
            manifest_id: view.service_manifest_id,
            state,
            registration_id: view.service_registration_id,
            version: view.service_version,
            session_id: view.session_id,
            url: view.url,
        })
    }

    pub fn start_plugin_capability_service(
        &self,
        registration_id: &str,
        target_registration_id: &str,
    ) -> Result<(), IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .service_start(&caller, target_registration_id)
            .map_err(IpcError::from)?;
        Ok(())
    }

    pub fn restart_plugin_capability_service(
        &self,
        registration_id: &str,
        target_registration_id: &str,
    ) -> Result<(), IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .service_restart(&caller, target_registration_id)
            .map_err(IpcError::from)?;
        Ok(())
    }

    pub fn stop_plugin_capability_service(
        &self,
        registration_id: &str,
        target_registration_id: &str,
    ) -> Result<(), IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .service_stop(&caller, target_registration_id)
            .map_err(IpcError::from)?;
        Ok(())
    }

    pub fn get_plugin_theme_catalog(&self) -> Result<PluginThemeCatalog, IpcError> {
        let db = self.lifecycle.database();
        PluginHostService::new(&db)
            .theme_catalog()
            .map_err(Into::into)
    }

    pub fn get_plugin_contributions(
        &self,
        registration_id: &str,
    ) -> Result<PluginContributionsForTarget, IpcError> {
        let db = self.lifecycle.database();
        PluginHostService::new(&db)
            .contributions_for_target(registration_id)
            .map_err(Into::into)
    }

    pub fn list_plugin_service_dependencies(
        &self,
        registration_id: &str,
    ) -> Result<Vec<ServiceBindingView>, IpcError> {
        let db = self.lifecycle.database();
        let services = self.lifecycle.service_service();
        PluginHostService::new(&db)
            .list_service_dependencies(registration_id, Some(&services))
            .map_err(Into::into)
    }

    pub fn bind_plugin_service(
        &self,
        registration_id: &str,
        service_registration_id: &str,
    ) -> Result<ServiceBindingView, IpcError> {
        let db = self.lifecycle.database();
        PluginHostService::new(&db)
            .bind_service(registration_id, service_registration_id)
            .map_err(Into::into)
    }

    pub fn unbind_plugin_service(
        &self,
        registration_id: &str,
        service_registration_id: &str,
    ) -> Result<(), IpcError> {
        let db = self.lifecycle.database();
        PluginHostService::new(&db)
            .unbind_service(registration_id, service_registration_id)
            .map_err(Into::into)
    }

    pub fn control_plugin_service(
        &self,
        registration_id: &str,
        service_registration_id: &str,
        action: BoundServiceAction,
        confirmed: bool,
    ) -> Result<ServiceActionSnapshot, IpcError> {
        let db = self.lifecycle.database();
        let services = self.lifecycle.service_service();
        let snapshot = PluginHostService::new(&db)
            .control_bound_service(
                &services,
                registration_id,
                service_registration_id,
                action,
                confirmed,
            )
            .map_err(IpcError::from)?;
        let revision = db.current_revision().map_err(IpcError::from)?;
        Ok(ServiceActionSnapshot::from_snapshot(
            service_registration_id,
            snapshot,
            revision,
        ))
    }

    pub fn archive_registration(
        &self,
        registration_id: &str,
        clear_kv: bool,
    ) -> Result<ArchiveRegistrationResult, IpcError> {
        let db = self.lifecycle.database();
        RegistrationService::new(&db)
            .archive_with_options(registration_id, clear_kv)
            .map_err(IpcError::from)?;
        self.media_protocol.revoke_registration(registration_id);
        let revision = db.current_revision().map_err(IpcError::from)?;
        Ok(ArchiveRegistrationResult {
            registration_id: registration_id.to_string(),
            clear_kv,
            revision,
        })
    }

    pub fn run_task(
        &self,
        registration_id: &str,
        inputs: Option<Value>,
        idempotency_key: Option<String>,
    ) -> Result<RequestReceipt, IpcError> {
        if self.lifecycle.is_shutting_down() {
            return Err(IpcError::shutting_down());
        }
        let inputs: Map<String, Value> = match inputs {
            Some(Value::Object(map)) => map,
            Some(_) => {
                return Err(IpcError::validation("inputs must be a JSON object")
                    .with_detail("invalid_inputs"))
            }
            None => Map::new(),
        };
        let mut request = SubmitRequest::new(registration_id, Principal::user("local-user"))
            .with_inputs(inputs);
        if let Some(key) = idempotency_key {
            request = request.with_idempotency_key(key);
        }
        self.lifecycle.submit_task(request).map_err(IpcError::from)
    }

    pub fn stop_execution(&self, execution_id: &str) -> Result<ExecutionSnapshot, IpcError> {
        self.lifecycle
            .task_service()
            .stop_execution(execution_id)
            .map_err(IpcError::from)
    }

    pub fn stop_task_executions(
        &self,
        registration_id: &str,
    ) -> Result<Vec<ExecutionSnapshot>, IpcError> {
        self.lifecycle
            .task_service()
            .stop_all_for_registration(registration_id)
            .map_err(IpcError::from)
    }

    pub fn cancel_queued_request(&self, request_id: &str) -> Result<RequestView, IpcError> {
        self.lifecycle
            .task_service()
            .cancel_request(request_id)
            .map_err(IpcError::from)
    }

    pub fn start_service(&self, registration_id: &str) -> Result<ServiceActionSnapshot, IpcError> {
        if self.lifecycle.is_shutting_down() {
            return Err(IpcError::shutting_down());
        }
        let snapshot = self
            .lifecycle
            .start_service(registration_id, ServiceTrigger::Manual)
            .map_err(IpcError::from)?;
        let revision = self
            .lifecycle
            .database()
            .current_revision()
            .map_err(IpcError::from)?;
        Ok(ServiceActionSnapshot::from_snapshot(
            registration_id,
            snapshot,
            revision,
        ))
    }

    pub fn stop_service(&self, registration_id: &str) -> Result<ServiceActionSnapshot, IpcError> {
        let snapshot = self
            .lifecycle
            .service_service()
            .stop(registration_id)
            .map_err(IpcError::from)?;
        let revision = self
            .lifecycle
            .database()
            .current_revision()
            .map_err(IpcError::from)?;
        Ok(ServiceActionSnapshot::from_snapshot(
            registration_id,
            snapshot,
            revision,
        ))
    }

    pub fn restart_service(
        &self,
        registration_id: &str,
    ) -> Result<ServiceActionSnapshot, IpcError> {
        if self.lifecycle.is_shutting_down() {
            return Err(IpcError::shutting_down());
        }
        let snapshot = self
            .lifecycle
            .service_service()
            .restart(registration_id)
            .map_err(IpcError::from)?;
        let revision = self
            .lifecycle
            .database()
            .current_revision()
            .map_err(IpcError::from)?;
        Ok(ServiceActionSnapshot::from_snapshot(
            registration_id,
            snapshot,
            revision,
        ))
    }

    // -- History & managed logs ---------------------------------------------

    pub fn get_task_request_history(
        &self,
        registration_id: &str,
        query: RequestHistoryQuery,
    ) -> Result<RequestHistoryPage, IpcError> {
        self.history
            .request_history(registration_id, &query)
            .map_err(Into::into)
    }

    pub fn get_request_detail(&self, request_id: &str) -> Result<RequestHistoryItem, IpcError> {
        self.history.request_detail(request_id).map_err(Into::into)
    }

    pub fn get_execution_history(
        &self,
        registration_id: &str,
        query: ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage, IpcError> {
        self.history
            .execution_history(registration_id, &query)
            .map_err(Into::into)
    }

    pub fn get_service_session_history(
        &self,
        registration_id: &str,
        query: ServiceSessionHistoryQuery,
    ) -> Result<ServiceSessionHistoryPage, IpcError> {
        self.history
            .service_session_history(registration_id, &query)
            .map_err(Into::into)
    }

    pub fn get_service_session_detail(
        &self,
        session_id: &str,
    ) -> Result<ServiceSessionDetail, IpcError> {
        self.history
            .service_session_detail(session_id)
            .map_err(Into::into)
    }

    pub fn get_run_log_page(
        &self,
        run_id: &str,
        query: LogPageQuery,
    ) -> Result<LogPage, IpcError> {
        self.history
            .run_log_page(run_id, &query)
            .map_err(Into::into)
    }

    pub fn tail_run_log(&self, run_id: &str, query: LogTailQuery) -> Result<LogPage, IpcError> {
        self.history
            .tail_run_log(run_id, &query)
            .map_err(Into::into)
    }

    pub fn get_service_log_page(
        &self,
        session_id: &str,
        query: LogPageQuery,
    ) -> Result<LogPage, IpcError> {
        self.history
            .service_log_page(session_id, &query)
            .map_err(Into::into)
    }

    pub fn tail_service_log(
        &self,
        session_id: &str,
        query: LogTailQuery,
    ) -> Result<LogPage, IpcError> {
        self.history
            .tail_service_log(session_id, &query)
            .map_err(Into::into)
    }
}

fn deny_allowed_action(actions: &mut [AllowedAction], action: &str, reason: &str) {
    if let Some(entry) = actions
        .iter_mut()
        .find(|entry| entry.action == action && entry.allowed)
    {
        entry.allowed = false;
        entry.reason = Some(reason.to_string());
    }
}

fn apply_execution_snapshot(card: &mut ExecutionCard, snapshot: &ExecutionSnapshot) {
    card.status = snapshot.status;
    card.attempt = snapshot.attempt;
    card.run_id = snapshot.run_id.clone();
    card.started_at = snapshot.started_at.clone();
    card.finished_at = snapshot.finished_at.clone();
    card.next_retry_at = snapshot.next_retry_at.clone();
    card.exit_code = snapshot.exit_code;
    card.stage = snapshot.stage.clone();
    card.progress = snapshot.progress.clone();
    card.failure_reason = snapshot.failure_reason();
}

// ---------------------------------------------------------------------------
// Async Tauri command wrappers
// ---------------------------------------------------------------------------

async fn run_blocking<T, F>(
    state: tauri::State<'_, AppState>,
    task: F,
) -> Result<T, IpcError>
where
    T: Send + 'static,
    F: FnOnce(&AppState) -> Result<T, IpcError> + Send + 'static,
{
    let app = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || task(&app))
        .await
        .map_err(IpcError::from)?
}

#[tauri::command]
pub async fn get_shell_navigation(
    state: tauri::State<'_, AppState>,
) -> Result<ShellNavigationSnapshot, IpcError> {
    run_blocking(state, |app| app.get_shell_navigation()).await
}

#[tauri::command]
pub async fn get_dashboard(
    state: tauri::State<'_, AppState>,
) -> Result<DashboardSnapshot, IpcError> {
    run_blocking(state, |app| app.get_dashboard()).await
}

#[tauri::command]
pub async fn get_activity_page(
    state: tauri::State<'_, AppState>,
    query: ActivityQuery,
) -> Result<ActivityPage, IpcError> {
    run_blocking(state, move |app| app.get_activity_page(query)).await
}

#[tauri::command]
pub async fn get_archived_registration_detail(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    activity_cursor: Option<i64>,
    activity_limit: Option<u32>,
) -> Result<ArchivedRegistrationDetail, IpcError> {
    run_blocking(state, move |app| {
        app.get_archived_registration_detail(&registration_id, activity_cursor, activity_limit)
    })
    .await
}

#[tauri::command]
pub async fn get_task_detail(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<TaskDetail, IpcError> {
    run_blocking(state, move |app| {
        app.get_task_detail(&registration_id)
    })
    .await
}

#[tauri::command]
pub async fn get_service_detail(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<ServiceDetail, IpcError> {
    run_blocking(state, move |app| {
        app.get_service_detail(&registration_id)
    })
    .await
}

#[tauri::command]
pub async fn get_execution_detail(
    state: tauri::State<'_, AppState>,
    execution_id: String,
) -> Result<ExecutionDetail, IpcError> {
    run_blocking(state, move |app| {
        app.get_execution_detail(&execution_id)
    })
    .await
}

#[tauri::command]
pub async fn get_appearance_settings(
    state: tauri::State<'_, AppState>,
) -> Result<AppearanceSettings, IpcError> {
    run_blocking(state, |app| app.get_appearance_settings()).await
}

#[tauri::command]
pub async fn search_shell(
    state: tauri::State<'_, AppState>,
    query: String,
    limit: Option<u32>,
) -> Result<ShellSearchResponse, IpcError> {
    run_blocking(state, move |app| app.search_shell(&query, limit)).await
}

#[tauri::command]
pub async fn get_notifications(
    state: tauri::State<'_, AppState>,
    query: Option<NotificationQuery>,
) -> Result<NotificationPage, IpcError> {
    run_blocking(state, move |app| app.get_notifications(query.unwrap_or_default())).await
}

// -- Notification channels / routes / quiet hours -------------------------

#[tauri::command]
pub async fn list_notification_channels(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<NotificationChannelView>, IpcError> {
    run_blocking(state, |app| app.list_notification_channels()).await
}

#[tauri::command]
pub async fn create_notification_channel(
    state: tauri::State<'_, AppState>,
    input: NotificationChannelInput,
) -> Result<NotificationChannelView, IpcError> {
    run_blocking(state, move |app| app.create_notification_channel(input)).await
}

#[tauri::command]
pub async fn update_notification_channel(
    state: tauri::State<'_, AppState>,
    channel_id: String,
    input: NotificationChannelInput,
) -> Result<NotificationChannelView, IpcError> {
    run_blocking(state, move |app| {
        app.update_notification_channel(&channel_id, input)
    })
    .await
}

#[tauri::command]
pub async fn delete_notification_channel(
    state: tauri::State<'_, AppState>,
    channel_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| {
        app.delete_notification_channel(&channel_id)
    })
    .await
}

#[tauri::command]
pub async fn test_notification_channel(
    state: tauri::State<'_, AppState>,
    channel_id: String,
) -> Result<TestNotificationResult, IpcError> {
    run_blocking(state, move |app| {
        app.test_notification_channel(&channel_id)
    })
    .await
}

#[tauri::command]
pub async fn list_notification_routes(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<NotificationRoute>, IpcError> {
    run_blocking(state, |app| app.list_notification_routes()).await
}

#[tauri::command]
pub async fn create_notification_route(
    state: tauri::State<'_, AppState>,
    input: NotificationRouteInput,
) -> Result<NotificationRoute, IpcError> {
    run_blocking(state, move |app| app.create_notification_route(input)).await
}

#[tauri::command]
pub async fn update_notification_route(
    state: tauri::State<'_, AppState>,
    route_id: String,
    input: NotificationRouteInput,
) -> Result<NotificationRoute, IpcError> {
    run_blocking(state, move |app| {
        app.update_notification_route(&route_id, input)
    })
    .await
}

#[tauri::command]
pub async fn delete_notification_route(
    state: tauri::State<'_, AppState>,
    route_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| app.delete_notification_route(&route_id)).await
}

#[tauri::command]
pub async fn get_notification_deliveries(
    state: tauri::State<'_, AppState>,
    query: Option<DeliveryQuery>,
) -> Result<Vec<NotificationDeliveryRecord>, IpcError> {
    run_blocking(state, move |app| {
        app.get_notification_deliveries(query.unwrap_or_default())
    })
    .await
}

#[tauri::command]
pub async fn get_quiet_hours(
    state: tauri::State<'_, AppState>,
) -> Result<QuietHours, IpcError> {
    run_blocking(state, |app| app.get_quiet_hours()).await
}

#[tauri::command]
pub async fn update_quiet_hours(
    state: tauri::State<'_, AppState>,
    quiet_hours: QuietHours,
) -> Result<QuietHours, IpcError> {
    run_blocking(state, move |app| app.update_quiet_hours(quiet_hours)).await
}

// -- AI gateway configuration / governance --------------------------------

#[tauri::command]
pub async fn get_gateway_settings(
    state: tauri::State<'_, AppState>,
) -> Result<GatewaySettings, IpcError> {
    run_blocking(state, |app| app.get_gateway_settings()).await
}

#[tauri::command]
pub async fn update_gateway_settings(
    state: tauri::State<'_, AppState>,
    settings: GatewaySettings,
) -> Result<GatewaySettings, IpcError> {
    run_blocking(state, move |app| app.update_gateway_settings(settings)).await
}

#[tauri::command]
pub async fn get_gateway_status(state: tauri::State<'_, AppState>) -> Result<GatewayStatus, IpcError> {
    run_blocking(state, |app| app.get_gateway_status()).await
}

#[tauri::command]
pub async fn get_gateway_usage_summary(
    state: tauri::State<'_, AppState>,
) -> Result<GatewayUsageSummary, IpcError> {
    run_blocking(state, |app| app.get_gateway_usage_summary()).await
}

#[tauri::command]
pub async fn start_gateway(state: tauri::State<'_, AppState>) -> Result<GatewayStatus, IpcError> {
    run_blocking(state, |app| app.start_gateway()).await
}

#[tauri::command]
pub async fn stop_gateway(state: tauri::State<'_, AppState>) -> Result<GatewayStatus, IpcError> {
    run_blocking(state, |app| app.stop_gateway()).await
}

#[tauri::command]
pub async fn list_ai_providers(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<AiProviderView>, IpcError> {
    run_blocking(state, |app| app.list_ai_providers()).await
}

#[tauri::command]
pub async fn get_ai_provider(
    state: tauri::State<'_, AppState>,
    provider_id: String,
) -> Result<AiProviderView, IpcError> {
    run_blocking(state, move |app| app.get_ai_provider(&provider_id)).await
}

#[tauri::command]
pub async fn create_ai_provider(
    state: tauri::State<'_, AppState>,
    input: AiProviderInput,
) -> Result<AiProviderView, IpcError> {
    run_blocking(state, move |app| app.create_ai_provider(input)).await
}

#[tauri::command]
pub async fn update_ai_provider(
    state: tauri::State<'_, AppState>,
    provider_id: String,
    input: AiProviderInput,
) -> Result<AiProviderView, IpcError> {
    run_blocking(state, move |app| app.update_ai_provider(&provider_id, input)).await
}

#[tauri::command]
pub async fn delete_ai_provider(
    state: tauri::State<'_, AppState>,
    provider_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| app.delete_ai_provider(&provider_id)).await
}

#[tauri::command]
pub async fn test_ai_provider(
    state: tauri::State<'_, AppState>,
    provider_id: String,
) -> Result<ProviderTestResult, IpcError> {
    run_blocking(state, move |app| app.test_ai_provider(&provider_id)).await
}

#[tauri::command]
pub async fn list_ai_model_routes(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<ModelRouteView>, IpcError> {
    run_blocking(state, |app| app.list_ai_model_routes()).await
}

#[tauri::command]
pub async fn get_ai_model_route(
    state: tauri::State<'_, AppState>,
    route_id: String,
) -> Result<ModelRouteView, IpcError> {
    run_blocking(state, move |app| app.get_ai_model_route(&route_id)).await
}

#[tauri::command]
pub async fn create_ai_model_route(
    state: tauri::State<'_, AppState>,
    input: ModelRouteInput,
) -> Result<ModelRouteView, IpcError> {
    run_blocking(state, move |app| app.create_ai_model_route(input)).await
}

#[tauri::command]
pub async fn update_ai_model_route(
    state: tauri::State<'_, AppState>,
    route_id: String,
    input: ModelRouteInput,
) -> Result<ModelRouteView, IpcError> {
    run_blocking(state, move |app| app.update_ai_model_route(&route_id, input)).await
}

#[tauri::command]
pub async fn delete_ai_model_route(
    state: tauri::State<'_, AppState>,
    route_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| app.delete_ai_model_route(&route_id)).await
}

#[tauri::command]
pub async fn get_script_ai_policy(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<Option<ScriptAiPolicy>, IpcError> {
    run_blocking(state, move |app| app.get_script_ai_policy(&registration_id)).await
}

#[tauri::command]
pub async fn save_script_ai_policy(
    state: tauri::State<'_, AppState>,
    policy: ScriptAiPolicy,
) -> Result<ScriptAiPolicy, IpcError> {
    run_blocking(state, move |app| app.save_script_ai_policy(policy)).await
}

#[tauri::command]
pub async fn delete_script_ai_policy(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| app.delete_script_ai_policy(&registration_id)).await
}

#[tauri::command]
pub async fn list_external_callers(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<ExternalCallerView>, IpcError> {
    run_blocking(state, |app| app.list_external_callers()).await
}

#[tauri::command]
pub async fn get_external_caller(
    state: tauri::State<'_, AppState>,
    caller_id: String,
) -> Result<ExternalCallerView, IpcError> {
    run_blocking(state, move |app| app.get_external_caller(&caller_id)).await
}

#[tauri::command]
pub async fn create_external_caller(
    state: tauri::State<'_, AppState>,
    input: ExternalCallerInput,
) -> Result<CreatedExternalCaller, IpcError> {
    run_blocking(state, move |app| app.create_external_caller(input)).await
}

#[tauri::command]
pub async fn update_external_caller(
    state: tauri::State<'_, AppState>,
    caller_id: String,
    input: ExternalCallerInput,
) -> Result<ExternalCallerView, IpcError> {
    run_blocking(state, move |app| app.update_external_caller(&caller_id, input)).await
}

#[tauri::command]
pub async fn delete_external_caller(
    state: tauri::State<'_, AppState>,
    caller_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| app.delete_external_caller(&caller_id)).await
}

#[tauri::command]
pub async fn set_external_caller_enabled(
    state: tauri::State<'_, AppState>,
    caller_id: String,
    enabled: bool,
) -> Result<ExternalCallerView, IpcError> {
    run_blocking(state, move |app| {
        app.set_external_caller_enabled(&caller_id, enabled)
    })
    .await
}

#[tauri::command]
pub async fn rotate_external_caller_token(
    state: tauri::State<'_, AppState>,
    caller_id: String,
) -> Result<CreatedExternalCaller, IpcError> {
    run_blocking(state, move |app| app.rotate_external_caller_token(&caller_id)).await
}

#[tauri::command]
pub async fn revoke_external_caller_token(
    state: tauri::State<'_, AppState>,
    caller_id: String,
) -> Result<ExternalCallerView, IpcError> {
    run_blocking(state, move |app| app.revoke_external_caller_token(&caller_id)).await
}

#[tauri::command]
pub async fn list_caller_script_permissions(
    state: tauri::State<'_, AppState>,
    principal_type: PrincipalType,
    principal_id: String,
) -> Result<Vec<CallerScriptPermission>, IpcError> {
    run_blocking(state, move |app| {
        app.list_caller_script_permissions(principal_type, &principal_id)
    })
    .await
}

#[tauri::command]
pub async fn set_caller_script_permission(
    state: tauri::State<'_, AppState>,
    input: CallerScriptPermissionInput,
) -> Result<CallerScriptPermission, IpcError> {
    run_blocking(state, move |app| app.set_caller_script_permission(input)).await
}

#[tauri::command]
pub async fn delete_caller_script_permission(
    state: tauri::State<'_, AppState>,
    principal_type: PrincipalType,
    principal_id: String,
    registration_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| {
        app.delete_caller_script_permission(principal_type, &principal_id, &registration_id)
    })
    .await
}

#[tauri::command]
pub async fn get_gateway_audit(
    state: tauri::State<'_, AppState>,
    query: Option<GatewayAuditQuery>,
) -> Result<Vec<GatewayAuditRecord>, IpcError> {
    run_blocking(state, move |app| {
        app.get_gateway_audit(query.unwrap_or_default())
    })
    .await
}

#[tauri::command]
pub async fn export_config(state: tauri::State<'_, AppState>) -> Result<Value, IpcError> {
    run_blocking(state, |app| app.export_config()).await
}

#[tauri::command]
pub async fn preview_config_import(
    state: tauri::State<'_, AppState>,
    content: String,
) -> Result<ConfigImportPreview, IpcError> {
    run_blocking(state, move |app| app.preview_config_import(&content)).await
}

#[tauri::command]
pub async fn apply_config_import(
    state: tauri::State<'_, AppState>,
    request: ConfigImportApplyRequest,
) -> Result<ConfigImportResult, IpcError> {
    run_blocking(state, move |app| app.apply_config_import(request)).await
}

#[tauri::command]
pub async fn preview_task_schedule(
    state: tauri::State<'_, AppState>,
    spec: ScheduleSpec,
    count: Option<u32>,
) -> Result<TaskSchedulePreview, IpcError> {
    run_blocking(state, move |app| app.preview_task_schedule(&spec, count)).await
}

#[tauri::command]
pub async fn get_task_schedule(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<Option<TaskScheduleSnapshot>, IpcError> {
    run_blocking(state, move |app| app.get_task_schedule(&registration_id)).await
}

#[tauri::command]
pub async fn save_task_schedule(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    spec: ScheduleSpec,
    enabled: Option<bool>,
    scheduled_inputs: Option<serde_json::Value>,
) -> Result<TaskScheduleSnapshot, IpcError> {
    run_blocking(state, move |app| {
        app.save_task_schedule(&registration_id, &spec, enabled, scheduled_inputs)
    })
    .await
}

#[tauri::command]
pub async fn set_task_schedule_enabled(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    enabled: bool,
) -> Result<TaskScheduleSnapshot, IpcError> {
    run_blocking(state, move |app| {
        app.set_task_schedule_enabled(&registration_id, enabled)
    })
    .await
}

#[tauri::command]
pub async fn delete_task_schedule(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<TaskScheduleDeleteResult, IpcError> {
    run_blocking(state, move |app| app.delete_task_schedule(&registration_id)).await
}

#[tauri::command]
pub async fn update_task_policy(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    policy: TaskPolicy,
) -> Result<TaskPolicySnapshot, IpcError> {
    run_blocking(state, move |app| {
        app.update_task_policy(&registration_id, &policy)
    })
    .await
}

#[tauri::command]
pub async fn update_service_policy(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    policy: ServicePolicy,
) -> Result<ServicePolicySnapshot, IpcError> {
    run_blocking(state, move |app| {
        app.update_service_policy(&registration_id, &policy)
    })
    .await
}

#[tauri::command]
pub async fn update_appearance_settings(
    state: tauri::State<'_, AppState>,
    request: UpdateAppearanceSettingsRequest,
) -> Result<AppearanceSettings, IpcError> {
    run_blocking(state, move |app| app.update_appearance_settings(request)).await
}

#[tauri::command]
pub async fn mark_notifications_read(
    state: tauri::State<'_, AppState>,
    through_activity_id: Option<i64>,
) -> Result<NotificationReadState, IpcError> {
    run_blocking(state, move |app| {
        app.mark_notifications_read(through_activity_id)
    })
    .await
}

#[tauri::command]
pub async fn mark_notification_ids_read(
    state: tauri::State<'_, AppState>,
    ids: Vec<i64>,
) -> Result<NotificationReadState, IpcError> {
    run_blocking(state, move |app| app.mark_notification_ids_read(&ids)).await
}

#[tauri::command]
pub async fn precheck_registration(
    state: tauri::State<'_, AppState>,
    directory: String,
) -> Result<PrecheckResult, IpcError> {
    run_blocking(state, move |app| app.precheck_registration(&directory)).await
}

#[tauri::command]
pub async fn register_package(
    state: tauri::State<'_, AppState>,
    request: RegisterPackageRequest,
) -> Result<RegisterPackageResult, IpcError> {
    run_blocking(state, move |app| app.register_package(request)).await
}

#[tauri::command]
pub async fn get_plugin_package_detail(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<PluginPackageDetail, IpcError> {
    run_blocking(state, move |app| {
        app.get_plugin_package_detail(&registration_id)
    })
    .await
}

#[tauri::command]
pub async fn resolve_plugin_media(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    local_path: String,
) -> Result<MediaResolution, IpcError> {
    run_blocking(state, move |app| {
        app.resolve_plugin_media(&registration_id, &local_path)
    })
    .await
}

#[tauri::command]
pub async fn resolve_plugin_media_artifact(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    execution_id: String,
    artifact_id: String,
) -> Result<MediaResolution, IpcError> {
    run_blocking(state, move |app| {
        app.resolve_plugin_media_artifact(&registration_id, &execution_id, &artifact_id)
    })
    .await
}

#[tauri::command]
pub async fn set_plugin_slot_enabled(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    slot: PluginSlotKind,
    slot_id: String,
    enabled: bool,
) -> Result<PluginPackageDetail, IpcError> {
    run_blocking(state, move |app| {
        app.set_plugin_slot_enabled(&registration_id, slot, &slot_id, enabled)
    })
    .await
}

#[tauri::command]
pub async fn set_plugin_widget_order(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    order: Vec<String>,
) -> Result<PluginPackageDetail, IpcError> {
    run_blocking(state, move |app| {
        app.set_plugin_widget_order(&registration_id, order)
    })
    .await
}

#[tauri::command]
pub async fn set_plugin_permissions(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    permissions: Vec<String>,
    confirmed: bool,
) -> Result<PluginPackageDetail, IpcError> {
    run_blocking(state, move |app| {
        app.set_plugin_permissions(&registration_id, permissions, confirmed)
    })
    .await
}

#[tauri::command]
pub async fn set_plugin_authorized_targets(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    targets: Vec<AuthorizedTarget>,
) -> Result<PluginPackageDetail, IpcError> {
    run_blocking(state, move |app| {
        app.set_plugin_authorized_targets(&registration_id, targets)
    })
    .await
}

#[tauri::command]
pub async fn set_plugin_media_roots(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    roots: Vec<String>,
) -> Result<PluginPackageDetail, IpcError> {
    run_blocking(state, move |app| {
        app.set_plugin_media_roots(&registration_id, roots)
    })
    .await
}

#[tauri::command]
pub async fn set_plugin_dev_ui_url(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    dev_ui_url: Option<String>,
) -> Result<PluginPackageDetail, IpcError> {
    run_blocking(state, move |app| {
        app.set_plugin_dev_ui_url(&registration_id, dev_ui_url)
    })
    .await
}

#[tauri::command]
pub async fn set_plugin_action_concurrency(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    limit: Option<u8>,
) -> Result<PluginPackageDetail, IpcError> {
    run_blocking(state, move |app| {
        app.set_plugin_action_concurrency(&registration_id, limit)
    })
    .await
}

#[tauri::command]
pub async fn reload_plugin(
    state: tauri::State<'_, AppState>,
    request: PluginReloadRequest,
) -> Result<PluginReloadOutcome, IpcError> {
    run_blocking(state, move |app| app.reload_plugin(request)).await
}

#[tauri::command]
pub async fn list_plugin_action_runs(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    limit: Option<u32>,
) -> Result<Vec<PluginActionRunView>, IpcError> {
    run_blocking(state, move |app| {
        app.list_plugin_action_runs(&registration_id, limit)
    })
    .await
}

#[tauri::command]
pub async fn start_plugin_action(
    state: tauri::State<'_, AppState>,
    request: StartPluginActionRequest,
) -> Result<PluginActionRunView, IpcError> {
    run_blocking(state, move |app| app.start_plugin_action(request)).await
}

#[tauri::command]
pub async fn cancel_plugin_action(
    state: tauri::State<'_, AppState>,
    run_id: String,
) -> Result<PluginActionRunView, IpcError> {
    run_blocking(state, move |app| app.cancel_plugin_action(&run_id)).await
}

#[tauri::command]
pub async fn get_plugin_kv_usage(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<KvUsage, IpcError> {
    run_blocking(state, move |app| {
        app.get_plugin_kv_usage(&registration_id)
    })
    .await
}

#[tauri::command]
pub async fn clear_plugin_kv(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<usize, IpcError> {
    run_blocking(state, move |app| app.clear_plugin_kv(&registration_id)).await
}

#[tauri::command]
pub async fn get_plugin_kv(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    key: String,
) -> Result<Option<Value>, IpcError> {
    run_blocking(state, move |app| {
        app.get_plugin_kv(&registration_id, &key)
    })
    .await
}

#[tauri::command]
pub async fn set_plugin_kv(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    key: String,
    value: Value,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| {
        app.set_plugin_kv(&registration_id, &key, value)
    })
    .await
}

#[tauri::command]
pub async fn delete_plugin_kv(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    key: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| {
        app.delete_plugin_kv(&registration_id, &key)
    })
    .await
}

#[tauri::command]
pub async fn list_plugin_kv_keys(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<Vec<String>, IpcError> {
    run_blocking(state, move |app| {
        app.list_plugin_kv_keys(&registration_id)
    })
    .await
}

#[tauri::command]
pub async fn send_plugin_notification(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    payload: PluginNotificationPayload,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| {
        app.send_plugin_notification(&registration_id, payload)
    })
    .await
}

#[tauri::command]
pub async fn open_plugin_external_url(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    registration_id: String,
    url: String,
) -> Result<(), IpcError> {
    let validated = run_blocking(state, move |state| {
        state.validate_plugin_open_url(&registration_id, &url)
    })
    .await?;
    app.opener()
        .open_url(validated, None::<&str>)
        .map_err(|error| {
            IpcError::new(IpcErrorCode::Internal, error.to_string()).with_detail("open_failed")
        })
}

#[tauri::command]
pub async fn reveal_plugin_path(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    registration_id: String,
    local_path: String,
) -> Result<(), IpcError> {
    let validated = run_blocking(state, move |state| {
        state.validate_plugin_reveal_path(&registration_id, &local_path)
    })
    .await?;
    app.opener()
        .reveal_item_in_dir(&validated)
        .map_err(|error| {
            IpcError::new(IpcErrorCode::Internal, error.to_string()).with_detail("reveal_failed")
        })
}

#[tauri::command]
pub async fn plugin_ai_models(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<PluginAiModels, IpcError> {
    run_blocking(state, move |app| app.plugin_ai_models(&registration_id)).await
}

#[tauri::command]
pub async fn plugin_ai_chat(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    request: Value,
) -> Result<PluginAiChatResponse, IpcError> {
    run_blocking(state, move |app| {
        app.plugin_ai_chat(&registration_id, request)
    })
    .await
}

#[tauri::command]
pub async fn plugin_ai_chat_stream(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    request: Value,
) -> Result<PluginAiStreamResult, IpcError> {
    run_blocking(state, move |app| {
        app.plugin_ai_chat_stream(&registration_id, request)
    })
    .await
}

#[tauri::command]
pub async fn abort_plugin_ai_stream(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    stream_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| {
        app.abort_plugin_ai_stream(&registration_id, &stream_id)
    })
    .await
}

#[tauri::command]
pub async fn list_plugin_capability_targets(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<Vec<CapabilityTarget>, IpcError> {
    run_blocking(state, move |app| {
        app.list_plugin_capability_targets(&registration_id)
    })
    .await
}

#[tauri::command]
pub async fn get_plugin_capability_task_status(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    target_registration_id: String,
) -> Result<CapabilityTarget, IpcError> {
    run_blocking(state, move |app| {
        app.get_plugin_capability_task_status(&registration_id, &target_registration_id)
    })
    .await
}

#[tauri::command]
pub async fn run_plugin_capability_task(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    target_registration_id: String,
    inputs: Option<Map<String, Value>>,
    idempotency_key: Option<String>,
) -> Result<TaskRunReceipt, IpcError> {
    run_blocking(state, move |app| {
        app.run_plugin_capability_task(
            &registration_id,
            &target_registration_id,
            inputs,
            idempotency_key.as_deref(),
        )
    })
    .await
}

#[tauri::command]
pub async fn get_plugin_capability_request(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    request_id: String,
) -> Result<Value, IpcError> {
    run_blocking(state, move |app| {
        app.get_plugin_capability_request(&registration_id, &request_id)
    })
    .await
}

#[tauri::command]
pub async fn cancel_plugin_capability_request(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    request_id: String,
) -> Result<Value, IpcError> {
    run_blocking(state, move |app| {
        app.cancel_plugin_capability_request(&registration_id, &request_id)
    })
    .await
}

#[tauri::command]
pub async fn get_plugin_capability_execution(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    execution_id: String,
) -> Result<Value, IpcError> {
    run_blocking(state, move |app| {
        app.get_plugin_capability_execution(&registration_id, &execution_id)
    })
    .await
}

#[tauri::command]
pub async fn get_plugin_capability_execution_result(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    execution_id: String,
    cursor: Option<String>,
) -> Result<Value, IpcError> {
    run_blocking(state, move |app| {
        app.get_plugin_capability_execution_result(
            &registration_id,
            &execution_id,
            cursor.as_deref(),
        )
    })
    .await
}

#[tauri::command]
pub async fn get_plugin_capability_artifacts(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    execution_id: String,
    cursor: Option<String>,
) -> Result<Value, IpcError> {
    run_blocking(state, move |app| {
        app.get_plugin_capability_artifacts(&registration_id, &execution_id, cursor.as_deref())
    })
    .await
}

#[tauri::command]
pub async fn stop_plugin_capability_execution(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    execution_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| {
        app.stop_plugin_capability_execution(&registration_id, &execution_id)
    })
    .await
}

#[tauri::command]
pub async fn get_plugin_capability_service_status(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    target_registration_id: String,
) -> Result<Value, IpcError> {
    run_blocking(state, move |app| {
        app.get_plugin_capability_service_status(&registration_id, &target_registration_id)
    })
    .await
}

#[tauri::command]
pub async fn get_plugin_capability_service_dependency(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    manifest_id: String,
) -> Result<PluginServiceDependency, IpcError> {
    run_blocking(state, move |app| {
        app.get_plugin_capability_service_dependency(&registration_id, &manifest_id)
    })
    .await
}

#[tauri::command]
pub async fn start_plugin_capability_service(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    target_registration_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| {
        app.start_plugin_capability_service(&registration_id, &target_registration_id)
    })
    .await
}

#[tauri::command]
pub async fn restart_plugin_capability_service(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    target_registration_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| {
        app.restart_plugin_capability_service(&registration_id, &target_registration_id)
    })
    .await
}

#[tauri::command]
pub async fn stop_plugin_capability_service(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    target_registration_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| {
        app.stop_plugin_capability_service(&registration_id, &target_registration_id)
    })
    .await
}

#[tauri::command]
pub async fn get_plugin_theme_catalog(
    state: tauri::State<'_, AppState>,
) -> Result<PluginThemeCatalog, IpcError> {
    run_blocking(state, move |app| app.get_plugin_theme_catalog()).await
}

#[tauri::command]
pub async fn get_plugin_contributions(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<PluginContributionsForTarget, IpcError> {
    run_blocking(state, move |app| {
        app.get_plugin_contributions(&registration_id)
    })
    .await
}

#[tauri::command]
pub async fn list_plugin_service_dependencies(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<Vec<ServiceBindingView>, IpcError> {
    run_blocking(state, move |app| {
        app.list_plugin_service_dependencies(&registration_id)
    })
    .await
}

#[tauri::command]
pub async fn bind_plugin_service(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    service_registration_id: String,
) -> Result<ServiceBindingView, IpcError> {
    run_blocking(state, move |app| {
        app.bind_plugin_service(&registration_id, &service_registration_id)
    })
    .await
}

#[tauri::command]
pub async fn unbind_plugin_service(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    service_registration_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| {
        app.unbind_plugin_service(&registration_id, &service_registration_id)
    })
    .await
}

#[tauri::command]
pub async fn control_plugin_service(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    service_registration_id: String,
    action: BoundServiceAction,
    confirmed: bool,
) -> Result<ServiceActionSnapshot, IpcError> {
    run_blocking(state, move |app| {
        app.control_plugin_service(
            &registration_id,
            &service_registration_id,
            action,
            confirmed,
        )
    })
    .await
}

#[tauri::command]
pub async fn archive_registration(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    clear_kv: Option<bool>,
) -> Result<ArchiveRegistrationResult, IpcError> {
    run_blocking(state, move |app| {
        app.archive_registration(&registration_id, clear_kv.unwrap_or(false))
    })
    .await
}

#[tauri::command]
pub async fn run_task(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    inputs: Option<Value>,
    idempotency_key: Option<String>,
) -> Result<RequestReceipt, IpcError> {
    run_blocking(state, move |app| {
        app.run_task(&registration_id, inputs, idempotency_key)
    })
    .await
}

#[tauri::command]
pub async fn stop_execution(
    state: tauri::State<'_, AppState>,
    execution_id: String,
) -> Result<ExecutionSnapshot, IpcError> {
    run_blocking(state, move |app| app.stop_execution(&execution_id)).await
}

#[tauri::command]
pub async fn stop_task_executions(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<Vec<ExecutionSnapshot>, IpcError> {
    run_blocking(state, move |app| {
        app.stop_task_executions(&registration_id)
    })
    .await
}

#[tauri::command]
pub async fn cancel_queued_request(
    state: tauri::State<'_, AppState>,
    request_id: String,
) -> Result<RequestView, IpcError> {
    run_blocking(state, move |app| app.cancel_queued_request(&request_id)).await
}

#[tauri::command]
pub async fn start_service(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<ServiceActionSnapshot, IpcError> {
    run_blocking(state, move |app| app.start_service(&registration_id)).await
}

#[tauri::command]
pub async fn stop_service(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<ServiceActionSnapshot, IpcError> {
    run_blocking(state, move |app| app.stop_service(&registration_id)).await
}

#[tauri::command]
pub async fn restart_service(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<ServiceActionSnapshot, IpcError> {
    run_blocking(state, move |app| app.restart_service(&registration_id)).await
}

#[tauri::command]
pub async fn get_task_request_history(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    query: Option<RequestHistoryQuery>,
) -> Result<RequestHistoryPage, IpcError> {
    let query = query.unwrap_or_default();
    run_blocking(state, move |app| {
        app.get_task_request_history(&registration_id, query)
    })
    .await
}

#[tauri::command]
pub async fn get_request_detail(
    state: tauri::State<'_, AppState>,
    request_id: String,
) -> Result<RequestHistoryItem, IpcError> {
    run_blocking(state, move |app| app.get_request_detail(&request_id)).await
}

#[tauri::command]
pub async fn get_execution_history(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    query: Option<ExecutionHistoryQuery>,
) -> Result<ExecutionHistoryPage, IpcError> {
    let query = query.unwrap_or_default();
    run_blocking(state, move |app| {
        app.get_execution_history(&registration_id, query)
    })
    .await
}

#[tauri::command]
pub async fn get_service_session_history(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    query: Option<ServiceSessionHistoryQuery>,
) -> Result<ServiceSessionHistoryPage, IpcError> {
    let query = query.unwrap_or_default();
    run_blocking(state, move |app| {
        app.get_service_session_history(&registration_id, query)
    })
    .await
}

#[tauri::command]
pub async fn get_service_session_detail(
    state: tauri::State<'_, AppState>,
    session_id: String,
) -> Result<ServiceSessionDetail, IpcError> {
    run_blocking(state, move |app| app.get_service_session_detail(&session_id)).await
}

#[tauri::command]
pub async fn get_run_log_page(
    state: tauri::State<'_, AppState>,
    run_id: String,
    query: Option<LogPageQuery>,
) -> Result<LogPage, IpcError> {
    let query = query.unwrap_or_default();
    run_blocking(state, move |app| app.get_run_log_page(&run_id, query)).await
}

#[tauri::command]
pub async fn tail_run_log(
    state: tauri::State<'_, AppState>,
    run_id: String,
    query: Option<LogTailQuery>,
) -> Result<LogPage, IpcError> {
    let query = query.unwrap_or_default();
    run_blocking(state, move |app| app.tail_run_log(&run_id, query)).await
}

#[tauri::command]
pub async fn get_service_log_page(
    state: tauri::State<'_, AppState>,
    session_id: String,
    query: Option<LogPageQuery>,
) -> Result<LogPage, IpcError> {
    let query = query.unwrap_or_default();
    run_blocking(state, move |app| {
        app.get_service_log_page(&session_id, query)
    })
    .await
}

#[tauri::command]
pub async fn tail_service_log(
    state: tauri::State<'_, AppState>,
    session_id: String,
    query: Option<LogTailQuery>,
) -> Result<LogPage, IpcError> {
    let query = query.unwrap_or_default();
    run_blocking(state, move |app| app.tail_service_log(&session_id, query)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::config_service::{ConfigImportAction, ConfigImportDecision};
    use crate::application::read_models::SummaryKind;
    use crate::domain::schedule::ScheduleSpec;
    use crate::application::task_service::{
        AttemptJob, Clock, ExecutorError, ExecutorOutcome, RunControl, ScriptExecutor,
    };
    use crate::application::ai_gateway::{
        AiGatewayError, AiGatewayErrorCode, AiProviderInput, CallerScriptPermissionInput,
        ExternalCallerInput, GatewayAuditQuery, GatewayEntryType, GatewaySettings, ModelRouteInput,
        ModelTarget, PrincipalType, ScriptAiPolicy,
    };
    use crate::application::history_service::{LogPageDirection, LoggingState, LogStream};
    use crate::application::notification_router::{
        DeliveryQuery, DeliveryStatus, NotificationRouteInput, QuietHours, RouteSourceScope,
    };
    use crate::bootstrap::lifecycle::{LifecycleComponents, LifecycleConfig, StartupOutcome};
    use crate::domain::request_state::{RequestOutcome, RequestStatus};
    use crate::domain::types::{ExecutionState, OverlapPolicy};
    use crate::infrastructure::channels::{
        ChannelCredentials, ChannelType, HttpRequest, HttpResponse, HttpTransport,
        NotificationChannelInput, TransportError,
    };
    use crate::platform::windows::notifications::{
        NotificationActivation, NotificationEvent, NotificationLevel,
        NotificationSource,
    };
    use crate::runtime::log_writer::DEFAULT_RUN_LOG_MAX_BYTES;
    use crate::platform::windows::credentials::{
        CredentialError, RequestKeyStore, SecretProtector,
    };
    use crate::platform::windows::notifications::{
        DesktopNotification, DesktopNotificationSink,
    };
    use crate::platform::windows::SingleInstance;
    use crate::protocol::event_parser::{EventKind, ServiceLink, ServiceReadyEvent};
    use crate::runtime::process_supervisor::{CancelReason, StopMode};
    use crate::runtime::service_supervisor::{
        ServiceLaunchSpec, ServiceProcessFactory, ServiceProcessHandle, ServiceProcessObserver,
        ServiceProcessOutcome,
    };
    use chrono::{DateTime, Utc};
    use rusqlite::params;
    use serde_json::json;
    use std::collections::HashMap;
    use std::fs;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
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
    }

    impl Clock for TestClock {
        fn now(&self) -> DateTime<Utc> {
            *self.now.lock().unwrap()
        }
    }

    struct PlainProtector;

    impl SecretProtector for PlainProtector {
        fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            Ok(plaintext.to_vec())
        }

        fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            Ok(ciphertext.to_vec())
        }
    }

    struct ChannelProtector;

    impl SecretProtector for ChannelProtector {
        fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            let mut out = b"PMENC:".to_vec();
            out.extend(plaintext.iter().map(|byte| byte ^ 0x3C));
            Ok(out)
        }

        fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            if !ciphertext.starts_with(b"PMENC:") {
                return Err(CredentialError::Unprotect("bad test envelope".into()));
            }
            Ok(ciphertext[6..]
                .iter()
                .map(|byte| byte ^ 0x3C)
                .collect())
        }
    }

    #[derive(Default)]
    struct ScriptedHttpTransport {
        responses: Mutex<Vec<Result<HttpResponse, TransportError>>>,
        calls: Mutex<Vec<HttpRequest>>,
    }

    impl ScriptedHttpTransport {
        fn new() -> Arc<Self> {
            Arc::new(Self::default())
        }

        fn push(&self, response: Result<HttpResponse, TransportError>) {
            self.responses.lock().unwrap().push(response);
        }

        fn calls(&self) -> Vec<HttpRequest> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl HttpTransport for ScriptedHttpTransport {
        fn send(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
            self.calls.lock().unwrap().push(request.clone());
            let mut responses = self.responses.lock().unwrap();
            if responses.is_empty() {
                Ok(HttpResponse {
                    status: 200,
                    body: "{\"ok\":true}".to_string(),
                })
            } else {
                responses.remove(0)
            }
        }
    }

    struct TempRoot {
        path: PathBuf,
    }

    impl TempRoot {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!("pm-commands-{label}-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn data_dir(&self) -> PathBuf {
            self.path.join("data")
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    struct TempPackage {
        root: PathBuf,
    }

    impl TempPackage {
        fn task(label: &str) -> Self {
            Self::with_manifest(
                label,
                json!({
                    "manifestVersion": 1,
                    "protocolVersion": "1.0",
                    "id": format!("pm.test.commands.{label}"),
                    "name": "Commands Task",
                    "version": "1.0.0",
                    "kind": "task",
                    "entry": {
                        "executable": "./run.exe",
                        "args": ["--fixture"],
                        "workingDirectory": "."
                    }
                }),
            )
        }

        fn service(label: &str) -> Self {
            Self::with_manifest(
                label,
                json!({
                    "manifestVersion": 1,
                    "protocolVersion": "1.0",
                    "id": format!("pm.test.commands.{label}"),
                    "name": "Commands Service",
                    "version": "1.0.0",
                    "kind": "service",
                    "entry": {
                        "executable": "./run.exe",
                        "args": ["--fixture"],
                        "workingDirectory": "."
                    }
                }),
            )
        }

        fn with_manifest(label: &str, manifest: Value) -> Self {
            let root = std::env::temp_dir().join(format!(
                "pm-commands-pkg-{label}-{}",
                Uuid::new_v4()
            ));
            fs::create_dir_all(&root).unwrap();
            fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
            fs::write(root.join("run.exe"), b"").unwrap();
            Self { root }
        }
    }

    impl Drop for TempPackage {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[derive(Default)]
    struct InstanceBus {
        claimed: AtomicBool,
    }

    struct FakeSingleInstance {
        bus: Arc<InstanceBus>,
    }

    impl SingleInstance for FakeSingleInstance {
        fn try_acquire_primary(&self) -> Result<bool, String> {
            Ok(!self.bus.claimed.swap(true, Ordering::SeqCst))
        }

        fn forward_activation(
            &self,
            _activation: &crate::platform::windows::notifications::NotificationActivation,
        ) -> Result<(), String> {
            Ok(())
        }

        fn take_forwarded_activations(&self) -> Vec<String> {
            Vec::new()
        }
    }

    struct FakeSink;

    impl DesktopNotificationSink for FakeSink {
        fn show(&self, _notification: &DesktopNotification) -> Result<(), String> {
            Ok(())
        }
    }

    enum TaskBehavior {
        WaitCancel { started: std::sync::mpsc::Sender<()> },
    }

    struct ScriptedExecutor {
        behaviors: Mutex<HashMap<String, TaskBehavior>>,
        last_environment: Mutex<Option<HashMap<String, String>>>,
    }

    impl ScriptedExecutor {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                behaviors: Mutex::new(HashMap::new()),
                last_environment: Mutex::new(None),
            })
        }

        fn last_environment(&self) -> Option<HashMap<String, String>> {
            self.last_environment.lock().unwrap().clone()
        }

        fn set_behavior(&self, task_id: &str, behavior: TaskBehavior) {
            self.behaviors
                .lock()
                .unwrap()
                .insert(task_id.to_string(), behavior);
        }
    }

    impl ScriptExecutor for ScriptedExecutor {
        fn execute(
            &self,
            job: AttemptJob,
            control: Arc<RunControl>,
            on_started: &(dyn Fn() + Send + Sync),
        ) -> Result<ExecutorOutcome, ExecutorError> {
            *self.last_environment.lock().unwrap() = Some(
                job.environment
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect(),
            );
            let behavior = self.behaviors.lock().unwrap().remove(&job.task_id);
            on_started();
            match behavior {
                Some(TaskBehavior::WaitCancel { started }) => {
                    let _ = started.send(());
                    loop {
                        if control.cancel_reason().is_some() {
                            return Ok(ExecutorOutcome::Exited { exit_code: 0 });
                        }
                        std::thread::sleep(StdDuration::from_millis(5));
                    }
                }
                None => Ok(ExecutorOutcome::Exited { exit_code: 0 }),
            }
        }
    }

    #[derive(Clone)]
    struct FakeServiceProcessShared {
        observer: ServiceProcessObserver,
        state: Arc<Mutex<FakeProcessState>>,
        environment: HashMap<String, String>,
    }

    struct FakeProcessState {
        exited: bool,
        exit_code: i64,
        forced: bool,
    }

    impl FakeServiceProcessShared {
        fn emit_ready(&self, url: &str) {
            (self.observer)(EventKind::ServiceReady(ServiceReadyEvent {
                url: url.to_string(),
                message: Some("ready".to_string()),
                links: vec![ServiceLink {
                    label: "Open".to_string(),
                    url: url.to_string(),
                }],
            }));
        }
    }

    struct FakeServiceProcess {
        shared: FakeServiceProcessShared,
    }

    impl ServiceProcessHandle for FakeServiceProcess {
        fn pid(&self) -> u32 {
            7000
        }

        fn wait_for_exit(&mut self, _timeout: StdDuration) -> Result<Option<i64>, String> {
            let state = self.shared.state.lock().unwrap();
            Ok(state.exited.then_some(state.exit_code))
        }

        fn request_cancel(&mut self, _reason: CancelReason) -> Result<(), String> {
            let mut state = self.shared.state.lock().unwrap();
            if !state.exited {
                state.exited = true;
                state.exit_code = 0;
            }
            Ok(())
        }

        fn finish(&mut self) -> Result<ServiceProcessOutcome, String> {
            let mut state = self.shared.state.lock().unwrap();
            if !state.exited {
                state.exited = true;
                state.exit_code = 0;
                state.forced = true;
            }
            Ok(ServiceProcessOutcome {
                exit_code: state.exit_code,
                stop_mode: Some(if state.forced {
                    StopMode::Terminated
                } else {
                    StopMode::Graceful
                }),
                logging_degraded: false,
                log_truncated: false,
            })
        }

        fn force_terminate(&mut self) -> Result<ServiceProcessOutcome, String> {
            let mut state = self.shared.state.lock().unwrap();
            state.exited = true;
            state.exit_code = 0xC000_013A;
            state.forced = true;
            Ok(ServiceProcessOutcome {
                exit_code: state.exit_code,
                stop_mode: Some(StopMode::Terminated),
                logging_degraded: false,
                log_truncated: false,
            })
        }
    }

    struct FakeServiceFactory {
        next_pid: AtomicU32,
        processes: Mutex<Vec<FakeServiceProcessShared>>,
    }

    impl FakeServiceFactory {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                next_pid: AtomicU32::new(7000),
                processes: Mutex::new(Vec::new()),
            })
        }

        fn latest(&self) -> FakeServiceProcessShared {
            self.processes
                .lock()
                .unwrap()
                .last()
                .cloned()
                .expect("fake service process")
        }

        fn latest_environment(&self) -> Option<HashMap<String, String>> {
            self.processes
                .lock()
                .unwrap()
                .last()
                .map(|shared| shared.environment.clone())
        }
    }

    impl ServiceProcessFactory for FakeServiceFactory {
        fn launch(
            &self,
            spec: ServiceLaunchSpec,
            observer: ServiceProcessObserver,
        ) -> Result<Box<dyn ServiceProcessHandle>, String> {
            let _ = self.next_pid.fetch_add(1, Ordering::SeqCst);
            let shared = FakeServiceProcessShared {
                observer,
                environment: spec.environment.into_iter().collect(),
                state: Arc::new(Mutex::new(FakeProcessState {
                    exited: false,
                    exit_code: 0,
                    forced: false,
                })),
            };
            self.processes.lock().unwrap().push(shared.clone());
            Ok(Box::new(FakeServiceProcess { shared }))
        }
    }

    struct TestEnv {
        app: AppState,
        lifecycle: Lifecycle,
        factory: Arc<FakeServiceFactory>,
        executor: Arc<ScriptedExecutor>,
        transport: Arc<ScriptedHttpTransport>,
        _root: TempRoot,
    }

    impl TestEnv {
        fn new(label: &str) -> Self {
            let root = TempRoot::new(label);
            let data_dir = root.data_dir();
            fs::create_dir_all(&data_dir).unwrap();
            let clock = Arc::new(TestClock::new(t0()));
            let sink = Arc::new(FakeSink);
            let executor = ScriptedExecutor::new();
            let factory = FakeServiceFactory::new();
            let transport = ScriptedHttpTransport::new();
            let components = LifecycleComponents::production(&data_dir)
                .with_clock(clock.clone())
                .with_single_instance(Arc::new(FakeSingleInstance {
                    bus: Arc::new(InstanceBus::default()),
                }))
                .with_notification_sink(sink)
                .with_task_executor(executor.clone())
                .with_service_factory(factory.clone())
                .with_http_transport(transport.clone())
                .with_secret_protector(Arc::new(ChannelProtector))
                .with_key_store(Arc::new(RequestKeyStore::with_protector(
                    data_dir.join("request_dedup.key"),
                    Arc::new(PlainProtector),
                )));
            let config = LifecycleConfig::new(&data_dir)
                .with_scheduler_auto_tick(false)
                .with_activation_auto_poll(false);
            let lifecycle = match Lifecycle::start(config, components, None).unwrap() {
                StartupOutcome::Started(lifecycle) => lifecycle,
                other => panic!("expected started lifecycle, got {other:?}"),
            };
            let app = AppState::new(lifecycle.clone(), data_dir.clone());
            Self {
                app,
                lifecycle,
                factory,
                executor,
                transport,
                _root: root,
            }
        }

        fn register_task(&self, package: &TempPackage, overlap: OverlapPolicy) -> (String, String) {
            let result = self
                .app
                .register_package(RegisterPackageRequest {
                    directory: package.root.to_string_lossy().into_owned(),
                    display_name: Some("Commands Task".to_string()),
                    trust_confirmed: true,
                    task_policy: Some(TaskPolicy {
                        overlap_policy: overlap,
                        max_parallel_executions: 1,
                        ..TaskPolicy::default()
                    }),
                    service_policy: None,
                })
                .unwrap();
            result.task_definition_id.clone().map_or_else(
                || panic!("missing task definition id"),
                |task_id| (result.registration_id, task_id),
            )
        }

        fn register_service(&self, package: &TempPackage, policy: ServicePolicy) -> String {
            self.app
                .register_package(RegisterPackageRequest {
                    directory: package.root.to_string_lossy().into_owned(),
                    display_name: Some("Commands Service".to_string()),
                    trust_confirmed: true,
                    task_policy: None,
                    service_policy: Some(policy),
                })
                .unwrap()
                .registration_id
        }
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            let _ = self.lifecycle.shutdown();
        }
    }

    fn wait_until<T>(label: &str, mut condition: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + StdDuration::from_secs(5);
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

    fn free_loopback_port() -> u16 {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.local_addr().unwrap().port()
    }

    fn action<'a>(actions: &'a [AllowedAction], name: &str) -> &'a AllowedAction {
        actions
            .iter()
            .find(|entry| entry.action == name)
            .unwrap_or_else(|| panic!("missing allowed action `{name}`"))
    }

    // -- Error mapping ------------------------------------------------------

    #[test]
    fn ipc_error_mapping_is_stable_and_preserves_source_detail() {
        let validation: IpcError = TaskError::invalid_input("bad inputs").into();
        assert_eq!(validation.code, IpcErrorCode::Validation);
        assert_eq!(validation.detail.as_deref(), Some("invalid_input"));
        assert!(!validation.retryable);

        let task_conflict: IpcError =
            TaskError::conflict("request already queued in another slot").into();
        assert_eq!(task_conflict.code, IpcErrorCode::Conflict);
        assert!(task_conflict.retryable);

        let pending: IpcError = ServiceError::new(
            ServiceErrorCode::RestartAcceptedPendingConfirmation,
            "restart accepted; pending confirmation",
        )
        .into();
        assert_eq!(pending.code, IpcErrorCode::Conflict);
        assert!(pending.retryable);
        assert_eq!(
            pending.detail.as_deref(),
            Some("restart_accepted_pending_confirmation")
        );

        let service_conflict: IpcError = ServiceError::conflict("already running").into();
        assert_eq!(service_conflict.code, IpcErrorCode::Conflict);
        assert!(service_conflict.retryable);

        let trust: IpcError = RegistrationError {
            code: RegistrationErrorCode::TrustRequired,
            message: "trust must be confirmed".to_string(),
            conflicts_with: None,
            missing: Vec::new(),
        }
        .into();
        assert_eq!(trust.code, IpcErrorCode::Validation);
        assert_eq!(trust.detail.as_deref(), Some("trust_required"));
        assert!(!trust.retryable);

        let active: IpcError = RegistrationError {
            code: RegistrationErrorCode::ActiveRuns,
            message: "active runs prevent archive".to_string(),
            conflicts_with: None,
            missing: Vec::new(),
        }
        .into();
        assert_eq!(active.code, IpcErrorCode::Conflict);
        assert!(active.retryable);
        assert_eq!(active.detail.as_deref(), Some("active_runs"));

        let conflict: IpcError = RegistrationError {
            code: RegistrationErrorCode::PathConflict,
            message: "already registered".to_string(),
            conflicts_with: Some("reg-1".to_string()),
            missing: Vec::new(),
        }
        .into();
        assert_eq!(conflict.code, IpcErrorCode::Conflict);
        assert!(!conflict.retryable);
        assert_eq!(conflict.entity_id.as_deref(), Some("reg-1"));

        let not_found: IpcError = ReadModelError::not_found("missing").into();
        assert_eq!(not_found.code, IpcErrorCode::NotFound);
        assert_eq!(not_found.detail.as_deref(), Some("not_found"));

        let storage: IpcError = DbError::Msg("disk full".to_string()).into();
        assert_eq!(storage.code, IpcErrorCode::Storage);
        assert_eq!(storage.detail.as_deref(), Some("msg"));
        assert_eq!(storage.message, "disk full");
    }

    // -- Appearance / notifications ----------------------------------------

    #[test]
    fn appearance_and_notification_commands_validate_and_round_trip() {
        let env = TestEnv::new("appearance");

        let defaults = env.app.get_appearance_settings().unwrap();
        assert_eq!(defaults.theme, "system");
        assert_eq!(defaults.preferred_light_theme, "notion-linear");
        assert_eq!(defaults.preferred_dark_theme, "cyberpunk-2077");
        assert_eq!(defaults.density, "comfortable");

        let initial_revision = defaults.revision;
        let updated = env
            .app
            .update_appearance_settings(UpdateAppearanceSettingsRequest {
                theme: Some("cyberpunk-2077".to_string()),
                preferred_light_theme: Some("notion-linear".to_string()),
                preferred_dark_theme: Some("notion-linear".to_string()),
                density: Some("compact".to_string()),
            })
            .unwrap();
        assert_eq!(updated.theme, "cyberpunk-2077");
        assert_eq!(updated.preferred_dark_theme, "notion-linear");
        assert_eq!(updated.density, "compact");
        assert!(updated.revision > initial_revision);

        let error = env
            .app
            .update_appearance_settings(UpdateAppearanceSettingsRequest {
                theme: Some("plugin:evil:theme".to_string()),
                density: Some("ultra".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(error.code, IpcErrorCode::Validation);
        assert_eq!(error.detail.as_deref(), Some("validation"));

        let after = env.app.get_appearance_settings().unwrap();
        assert_eq!(after, updated, "invalid batch must not be partially written");

        let read_state = env.app.mark_notifications_read(Some(0)).unwrap();
        assert_eq!(read_state.read_through_id, 0);
        assert_eq!(read_state.unread_notification_count, 0);
        assert_eq!(read_state.latest_notification_id, None);
    }

    // -- Search / notification commands -----------------------------------

    #[test]
    fn search_and_notification_commands_use_real_queries_and_persist_reads() {
        let env = TestEnv::new("search-notify");
        let db = env.app.lifecycle().database();
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO registered_scripts
                    (id, path, manifest_id, name, version, kind, manifest_json,
                     trusted, available, created_at, updated_at)
                 VALUES ('reg-task', 'C:\\Scripts\\reg-task', 'demo.backup', 'Daily Backup',
                         '1.0.0', 'task', NULL, 1, 1,
                         '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')",
                [],
            )?;
            tx.execute(
                "INSERT INTO activities (entity_type, entity_id, kind, message, payload_json, created_at)
                 VALUES ('notify', 'reg-task', 'notification', 'Backup failed', ?1,
                         '2026-01-01T00:00:00.000Z')",
                [json!({
                    "level": "error",
                    "title": "Backup failed",
                    "message": "exit code 1",
                    "entityType": "task",
                    "entityId": "reg-task"
                })
                .to_string()],
            )?;
            Ok(())
        })
        .unwrap();

        let search = env.app.search_shell("backup", Some(10)).unwrap();
        assert_eq!(search.query, "backup");
        assert!(!search.truncated);
        assert!(search
            .results
            .iter()
            .any(|item| item.category == "registration" && item.path == "/tasks/reg-task"));
        let activity = search
            .results
            .iter()
            .find(|item| item.category == "activity")
            .unwrap();
        assert_eq!(activity.path, "/tasks/reg-task");

        let page = env
            .app
            .get_notifications(NotificationQuery {
                limit: Some(1),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.unread_count, 1);
        let notification_id = page.items[0].id;
        assert_eq!(page.items[0].title, "Backup failed");
        assert_eq!(page.items[0].body.as_deref(), Some("exit code 1"));
        assert_eq!(page.items[0].target_path.as_deref(), Some("/tasks/reg-task"));

        let state = env
            .app
            .mark_notification_ids_read(&[notification_id])
            .unwrap();
        assert_eq!(state.unread_notification_count, 0);
        assert_eq!(state.read_through_id, 0);
        let after = env.app.get_notifications(NotificationQuery::default()).unwrap();
        assert_eq!(after.unread_count, 0);
        assert!(after.items[0].read);
        assert_eq!(
            env.app
                .get_shell_navigation()
                .unwrap()
                .unread_notification_count,
            0
        );

        let missing = env
            .app
            .mark_notification_ids_read(&[9_999_999])
            .unwrap_err();
        assert_eq!(missing.code, IpcErrorCode::NotFound);
        assert_eq!(missing.detail.as_deref(), Some("not_found"));
        let invalid = env.app.mark_notification_ids_read(&[-1]).unwrap_err();
        assert_eq!(invalid.code, IpcErrorCode::Validation);
        assert_eq!(invalid.detail.as_deref(), Some("validation"));
        let page_error = env
            .app
            .get_notifications(NotificationQuery {
                before_id: Some(-1),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(page_error.code, IpcErrorCode::Validation);
    }

    // -- Config export / import -------------------------------------------

    #[test]
    fn config_commands_export_preview_apply_and_map_errors() {
        let env = TestEnv::new("config-commands");
        let exported = env.app.export_config().unwrap();
        assert_eq!(exported["formatVersion"], 3);
        assert!(exported["settings"].is_object());
        assert!(exported["registrations"].is_array());
        assert!(exported["settings"]["quietHours"].is_object());
        assert!(exported["settings"]["gateway"].is_object());
        assert!(exported["settings"]["notificationChannels"].is_array());
        assert!(exported["settings"]["notificationRoutes"].is_array());
        assert!(exported["settings"]["aiProviders"].is_array());
        assert!(exported["settings"]["modelRoutes"].is_array());
        assert!(exported["settings"]["externalCallers"].is_array());

        let pkg = TempPackage::task("cfg");
        let content = json!({
            "formatVersion": 3,
            "exportedAt": "2026-12-24T08:00:00Z",
            "settings": {
                "theme": "notion-linear",
                "density": "compact",
                "quietHours": {
                    "enabled": true,
                    "start": "22:00",
                    "end": "07:00",
                    "allowError": true
                },
                "gateway": {
                    "port": 17891,
                    "autoStart": false,
                    "listenHost": "127.0.0.1"
                }
            },
            "registrations": [{
                "manifestId": "pm.test.commands.cfg",
                "directory": pkg.root.to_string_lossy(),
                "displayName": "Imported Commands Task",
                "kind": "task",
                "taskPolicy": { "maxRetries": 2 }
            }]
        })
        .to_string();
        let preview = env.app.preview_config_import(&content).unwrap();
        assert_eq!(preview.format_version, 3);
        assert!(preview.can_apply);
        assert!(preview.unsupported_modules.is_empty());
        assert!(preview
            .settings_diff
            .iter()
            .any(|change| change.field == "quietHours"));
        assert!(preview
            .settings_diff
            .iter()
            .any(|change| change.field == "gateway"));
        let result = env
            .app
            .apply_config_import(ConfigImportApplyRequest {
                content: content.clone(),
                preview_token: preview.preview_token.clone(),
                apply_settings: true,
                decisions: vec![ConfigImportDecision {
                    index: 0,
                    action: ConfigImportAction::Add,
                    directory: None,
                    trust_confirmed: true,
                    auto_start_confirmed: false,
                }],
            })
            .unwrap();
        assert!(result.applied_settings);
        assert_eq!(result.registrations[0].action, ConfigImportAction::Add);
        assert!(result.registrations[0].registration_id.is_some());
        let settings = env.app.get_appearance_settings().unwrap();
        assert_eq!(settings.theme, "notion-linear");
        assert_eq!(settings.density, "compact");
        let quiet = env.app.get_quiet_hours().unwrap();
        assert!(quiet.enabled);
        assert_eq!(quiet.start, "22:00");
        assert_eq!(quiet.end, "07:00");
        let gateway = env.app.get_gateway_settings().unwrap();
        assert_eq!(gateway.port, 17891);
        assert!(!gateway.auto_start);

        let invalid = env.app.preview_config_import("{not json").unwrap_err();
        assert_eq!(invalid.code, IpcErrorCode::Validation);
        assert_eq!(invalid.detail.as_deref(), Some("invalid_json"));
        assert!(!invalid.retryable);

        // Package changed after preview -> conflict mapping with retryable.
        let second = TempPackage::task("cfg2");
        let content2 = json!({
            "formatVersion": 3,
            "exportedAt": "2026-12-24T08:00:00Z",
            "settings": {},
            "registrations": [{
                "manifestId": "pm.test.commands.cfg2",
                "directory": second.root.to_string_lossy(),
                "displayName": "Second",
                "kind": "task"
            }]
        })
        .to_string();
        let preview2 = env.app.preview_config_import(&content2).unwrap();
        fs::write(
            second.root.join("manifest.json"),
            json!({
                "manifestVersion": 1,
                "protocolVersion": "1.0",
                "id": "pm.test.commands.cfg2",
                "name": "Changed After Preview",
                "version": "1.0.0",
                "kind": "task",
                "entry": { "executable": "./run.exe", "args": ["--fixture"], "workingDirectory": "." }
            })
            .to_string(),
        )
        .unwrap();
        let stale = env
            .app
            .apply_config_import(ConfigImportApplyRequest {
                content: content2,
                preview_token: preview2.preview_token,
                apply_settings: false,
                decisions: vec![ConfigImportDecision {
                    index: 0,
                    action: ConfigImportAction::Add,
                    directory: None,
                    trust_confirmed: true,
                    auto_start_confirmed: false,
                }],
            })
            .unwrap_err();
        assert_eq!(stale.code, IpcErrorCode::Conflict);
        assert_eq!(stale.detail.as_deref(), Some("preview_stale"));
        assert!(stale.retryable);
    }

    // -- Schedule and policy commands -------------------------------------

    #[test]
    fn schedule_and_policy_commands_persist_readback_and_gate_shutdown() {
        let env = TestEnv::new("schedule-policy");
        let task_pkg = TempPackage::task("sched-pol");
        let (task_reg, _) = env.register_task(&task_pkg, OverlapPolicy::Skip);
        let service_pkg = TempPackage::service("sched-svc");
        let service_reg = env.register_service(&service_pkg, ServicePolicy::default());
        let spec = ScheduleSpec::Daily {
            local_time: chrono::NaiveTime::from_hms_opt(6, 30, 0).unwrap(),
            time_zone: "UTC".to_string(),
        };

        let preview = env.app.preview_task_schedule(&spec, Some(5)).unwrap();
        assert_eq!(preview.occurrences.len(), 5);
        assert_eq!(preview.occurrences[0], "2026-01-01T06:30:00.000Z");
        assert_eq!(preview.occurrences[1], "2026-01-02T06:30:00.000Z");

        let saved = env
            .app
            .save_task_schedule(&task_reg, &spec, Some(true), None)
            .unwrap();
        assert!(saved.enabled);
        assert!(!saved.schedule_id.is_empty());
        assert_eq!(
            saved.next_occurrence_utc.as_deref(),
            Some("2026-01-01T06:30:00.000Z")
        );
        let got = env.app.get_task_schedule(&task_reg).unwrap().unwrap();
        assert_eq!(got.schedule_id, saved.schedule_id);
        let detail = env.app.get_task_detail(&task_reg).unwrap();
        assert_eq!(detail.schedule.spec, Some(spec.clone()));
        assert_eq!(
            detail.schedule.next_occurrence_utc.as_deref(),
            Some("2026-01-01T06:30:00.000Z")
        );

        let disabled = env.app.set_task_schedule_enabled(&task_reg, false).unwrap();
        assert!(!disabled.enabled);
        assert_eq!(disabled.next_occurrence_utc, None);
        let enabled = env.app.set_task_schedule_enabled(&task_reg, true).unwrap();
        assert!(enabled.enabled);
        assert!(enabled.next_occurrence_utc.is_some());

        let task_policy = TaskPolicy {
            timeout_seconds: Some(120),
            max_retries: 2,
            retry_interval_seconds: 5,
            stop_grace_seconds: 20,
            overlap_policy: OverlapPolicy::QueueOne,
            max_parallel_executions: 2,
        };
        let task_policy_snapshot = env
            .app
            .update_task_policy(&task_reg, &task_policy)
            .unwrap();
        assert_eq!(task_policy_snapshot.policy.max_retries, 2);
        assert_eq!(task_policy_snapshot.policy.max_parallel_executions, 2);
        let detail = env.app.get_task_detail(&task_reg).unwrap();
        assert_eq!(detail.policy.timeout_seconds, Some(120));
        assert_eq!(detail.policy.overlap_policy, OverlapPolicy::QueueOne);
        assert_eq!(detail.policy.stop_grace_seconds, 20);

        let service_policy = ServicePolicy {
            auto_start: true,
            ready_timeout_seconds: 30,
            max_restarts: 2,
            restart_backoff_seconds: vec![1, 2],
            auto_restart_enabled: true,
            stable_reset_seconds: 120,
            stop_grace_seconds: 5,
        };
        let service_policy_snapshot = env
            .app
            .update_service_policy(&service_reg, &service_policy)
            .unwrap();
        assert!(service_policy_snapshot.policy.auto_start);
        let service_detail = env.app.get_service_detail(&service_reg).unwrap();
        assert!(service_detail.policy.auto_start);
        assert_eq!(service_detail.policy.ready_timeout_seconds, 30);
        assert_eq!(service_detail.policy.max_restarts, 2);
        assert!(service_detail.policy.auto_restart_enabled);
        assert_eq!(service_detail.policy.restart_backoff_seconds, vec![1, 2]);

        // Policy/schedule writes never launch scripts or services.
        let db = env.app.lifecycle().database();
        assert_eq!(
            db.read_json("SELECT COUNT(*) AS n FROM service_sessions", &[]).unwrap()[0]["n"],
            0
        );
        assert_eq!(
            db.read_json("SELECT COUNT(*) AS n FROM task_requests", &[]).unwrap()[0]["n"],
            0
        );
        let activity = env
            .app
            .get_activity_page(ActivityQuery {
                limit: Some(50),
                ..Default::default()
            })
            .unwrap();
        for kind in [
            "schedule_created",
            "schedule_disabled",
            "schedule_enabled",
            "task_policy_updated",
            "service_policy_updated",
        ] {
            assert!(
                activity.items.iter().any(|item| item.kind == kind),
                "missing activity {kind}"
            );
        }

        // Error mapping.
        let invalid_spec = ScheduleSpec::Interval {
            anchor_at: "2026-01-01T00:00:00Z".parse().unwrap(),
            period_secs: 30,
        };
        let error = env.app.preview_task_schedule(&invalid_spec, None).unwrap_err();
        assert_eq!(error.code, IpcErrorCode::Validation);
        assert_eq!(error.detail.as_deref(), Some("invalid_schedule"));
        let error = env
            .app
            .update_task_policy(
                &task_reg,
                &TaskPolicy {
                    max_parallel_executions: 17,
                    ..TaskPolicy::default()
                },
            )
            .unwrap_err();
        assert_eq!(error.code, IpcErrorCode::Validation);
        assert_eq!(error.detail.as_deref(), Some("invalid_task_policy"));
        let error = env
            .app
            .update_service_policy(
                &task_reg,
                &ServicePolicy::default(),
            )
            .unwrap_err();
        assert_eq!(error.code, IpcErrorCode::NotFound);
        let error = env
            .app
            .update_task_policy(
                &service_reg,
                &TaskPolicy::default(),
            )
            .unwrap_err();
        assert_eq!(error.code, IpcErrorCode::NotFound);

        let deleted = env.app.delete_task_schedule(&task_reg).unwrap();
        assert!(deleted.deleted);
        assert!(env.app.get_task_schedule(&task_reg).unwrap().is_none());

        env.lifecycle.shutdown().unwrap();
        let preview = env.app.preview_task_schedule(&spec, Some(5)).unwrap();
        assert_eq!(preview.occurrences.len(), 5);
        for error in [
            env.app.save_task_schedule(&task_reg, &spec, Some(true), None).unwrap_err(),
            env.app.set_task_schedule_enabled(&task_reg, true).unwrap_err(),
            env.app.delete_task_schedule(&task_reg).unwrap_err(),
            env.app.update_task_policy(&task_reg, &TaskPolicy::default()).unwrap_err(),
            env.app.update_service_policy(&service_reg, &ServicePolicy::default()).unwrap_err(),
        ] {
            assert_eq!(error.code, IpcErrorCode::Unavailable);
            assert_eq!(error.detail.as_deref(), Some("shutting_down"));
        }
    }

    // -- Registration precheck / trust -------------------------------------

    #[test]
    fn precheck_and_register_require_trust_and_preserve_conflict_details() {
        let env = TestEnv::new("registration");
        let pkg = TempPackage::task("precheck");

        let precheck = env
            .app
            .precheck_registration(&pkg.root.to_string_lossy())
            .unwrap();
        assert_eq!(precheck.kind, "task");
        assert_eq!(precheck.name, "Commands Task");
        assert_eq!(precheck.version, "1.0.0");
        assert!(precheck.requires_trust_confirmation);
        assert!(precheck.path_conflict.is_none());
        assert!(precheck.manifest_id_conflict.is_none());
        // Raw manifest snapshot / executable details are not exposed.
        let json = serde_json::to_value(&precheck).unwrap();
        assert!(json.get("manifestJson").is_none());

        let request: RegisterPackageRequest = serde_json::from_value(json!({
            "directory": pkg.root.to_string_lossy(),
            "displayName": "Custom Task Name",
            "trustConfirmed": false,
            "taskPolicy": { "maxRetries": 2 }
        }))
        .unwrap();
        assert_eq!(request.task_policy.as_ref().unwrap().max_retries, 2);
        assert_eq!(
            request.task_policy.as_ref().unwrap().retry_interval_seconds,
            30,
            "partial taskPolicy must fall back to documented defaults"
        );

        let denied = env.app.register_package(request).unwrap_err();
        assert_eq!(denied.code, IpcErrorCode::Validation);
        assert_eq!(denied.detail.as_deref(), Some("trust_required"));

        let registered = env
            .app
            .register_package(RegisterPackageRequest {
                directory: pkg.root.to_string_lossy().into_owned(),
                display_name: Some("Custom Task Name".to_string()),
                trust_confirmed: true,
                task_policy: Some(TaskPolicy {
                    max_retries: 2,
                    overlap_policy: OverlapPolicy::QueueOne,
                    ..TaskPolicy::default()
                }),
                service_policy: None,
            })
            .unwrap();
        assert_eq!(registered.name, "Custom Task Name");
        assert_eq!(registered.kind, "task");
        assert!(registered.trusted && registered.available);
        assert!(registered.task_definition_id.is_some());
        assert!(registered.service_definition_id.is_none());

        let duplicate = env
            .app
            .register_package(RegisterPackageRequest {
                directory: pkg.root.to_string_lossy().into_owned(),
                display_name: None,
                trust_confirmed: true,
                task_policy: None,
                service_policy: None,
            })
            .unwrap_err();
        assert_eq!(duplicate.code, IpcErrorCode::Conflict);
        assert_eq!(duplicate.detail.as_deref(), Some("path_conflict"));
        assert_eq!(
            duplicate.entity_id.as_deref(),
            Some(registered.registration_id.as_str())
        );
        assert!(!duplicate.retryable);
    }

    // -- Task vertical slice ------------------------------------------------

    #[test]
    fn task_commands_cover_run_queue_cancel_stop_and_details() {
        let env = TestEnv::new("task");
        let pkg = TempPackage::task("queue");
        let (registration_id, task_definition_id) =
            env.register_task(&pkg, OverlapPolicy::QueueOne);
        env.executor.set_behavior(
            &task_definition_id,
            TaskBehavior::WaitCancel {
                started: std::sync::mpsc::channel().0,
            },
        );

        let receipt = env
            .app
            .run_task(
                &registration_id,
                Some(json!({})),
                Some("key-1".to_string()),
            )
            .unwrap();
        assert_eq!(receipt.outcome, crate::domain::request_state::RequestOutcome::Started);
        let execution_id = receipt.execution_id.clone().expect("execution id");
        wait_until("execution becomes active", || {
            let detail = env.app.get_task_detail(&registration_id).ok()?;
            detail
                .active_executions
                .iter()
                .any(|card| card.execution_id == execution_id)
                .then_some(())
        });

        // Navigation/dashboard surface the active task.
        let nav = env.app.get_shell_navigation().unwrap();
        assert_eq!(nav.items.len(), 1);
        assert_eq!(nav.items[0].id, registration_id);
        assert_eq!(nav.items[0].kind, "task");
        assert_eq!(nav.items[0].summary_kind, SummaryKind::Running);
        assert_eq!(nav.items[0].active_count, 1);
        assert!(!nav.items[0].queued);

        // Invalid inputs are rejected before hitting the service.
        let bad_inputs = env
            .app
            .run_task(&registration_id, Some(json!(["not-an-object"])), None)
            .unwrap_err();
        assert_eq!(bad_inputs.code, IpcErrorCode::Validation);
        assert_eq!(bad_inputs.detail.as_deref(), Some("invalid_inputs"));

        // Second submit takes the single queue slot.
        let queued = env
            .app
            .run_task(&registration_id, None, Some("key-2".to_string()))
            .unwrap();
        assert_eq!(queued.outcome, crate::domain::request_state::RequestOutcome::Queued);
        let queued_request_id = queued.request_id.clone();

        let detail = env.app.get_task_detail(&registration_id).unwrap();
        assert_eq!(detail.registration_id, registration_id);
        assert_eq!(detail.task_definition_id, task_definition_id);
        assert_eq!(detail.name, "Commands Task");
        assert_eq!(detail.active_executions.len(), 1);
        assert_eq!(detail.active_executions[0].execution_id, execution_id);
        assert!(detail.active_executions[0].stage.is_none());
        assert_eq!(detail.queued_one.as_ref().unwrap().request_id, queued_request_id);
        assert!(detail.allowed_actions.iter().any(|a| a.action == "run" && a.allowed));
        assert!(action(&detail.allowed_actions, "stopExecution").allowed);
        assert!(!action(&detail.allowed_actions, "stopAll").allowed);
        assert!(action(&detail.allowed_actions, "cancelQueued").allowed);

        // Execution detail is enriched from TaskService and lists attempts/artifacts honestly.
        let execution_detail = env.app.get_execution_detail(&execution_id).unwrap();
        assert_eq!(execution_detail.registration_id, registration_id);
        assert_eq!(
            execution_detail.execution.execution_id,
            execution_id
        );
        assert_eq!(execution_detail.execution.stage, None);
        assert_eq!(execution_detail.attempts.len(), 1);
        assert!(execution_detail.artifacts.is_empty());
        assert!(execution_detail.ui_blocks.is_empty());
        assert!(execution_detail.protocol_warnings.is_empty());

        // Cancel the queued request; allowed actions update accordingly.
        let cancelled = env.app.cancel_queued_request(&queued_request_id).unwrap();
        assert_eq!(
            cancelled.status,
            crate::domain::request_state::RequestStatus::Cancelled
        );
        let detail = env.app.get_task_detail(&registration_id).unwrap();
        assert!(detail.queued_one.is_none());
        assert!(!action(&detail.allowed_actions, "cancelQueued").allowed);

        // Stop the running execution and wait for terminal state.
        let stopping = env.app.stop_execution(&execution_id).unwrap();
        assert_eq!(stopping.execution_id, execution_id);
        wait_until("execution cancelled", || {
            let execution = env
                .app
                .get_execution_detail(&execution_id)
                .ok()?
                .execution;
            (execution.status == crate::domain::types::ExecutionState::Cancelled).then_some(())
        });
        let detail = env.app.get_task_detail(&registration_id).unwrap();
        assert!(detail.active_executions.is_empty());
        assert!(!action(&detail.allowed_actions, "stopExecution").allowed);

        // Unknown / non-task ids use the unified NotFound shape.
        let missing = env.app.get_task_detail("missing-id").unwrap_err();
        assert_eq!(missing.code, IpcErrorCode::NotFound);
        let missing = env.app.stop_execution("missing-exec").unwrap_err();
        assert_eq!(missing.code, IpcErrorCode::NotFound);
    }

    #[test]
    fn stop_task_executions_stops_all_active_and_queued_work() {
        let env = TestEnv::new("task-stop-all");
        let pkg = TempPackage::task("stop-all");
        let (registration_id, task_definition_id) =
            env.register_task(&pkg, OverlapPolicy::QueueOne);
        env.executor.set_behavior(
            &task_definition_id,
            TaskBehavior::WaitCancel {
                started: std::sync::mpsc::channel().0,
            },
        );
        let first = env.app.run_task(&registration_id, None, None).unwrap();
        let second = env.app.run_task(&registration_id, None, None).unwrap();
        assert!(second.outcome == crate::domain::request_state::RequestOutcome::Queued);

        let snapshots = env.app.stop_task_executions(&registration_id).unwrap();
        assert_eq!(snapshots.len(), 1);
        assert_eq!(
            snapshots[0].execution_id,
            first.execution_id.clone().unwrap()
        );

        wait_until("all executions terminal", || {
            let detail = env.app.get_task_detail(&registration_id).ok()?;
            (detail.active_executions.is_empty() && detail.queued_one.is_none()).then_some(())
        });
        let detail = env.app.get_task_detail(&registration_id).unwrap();
        assert_eq!(detail.summary_kind, SummaryKind::Idle);
        assert!(!action(&detail.allowed_actions, "stopAll").allowed);
    }

    // -- Service vertical slice --------------------------------------------

    #[test]
    fn service_commands_cover_start_ready_restart_stop_and_detail() {
        let env = TestEnv::new("service");
        let pkg = TempPackage::service("lifecycle");
        let registration_id = env.register_service(
            &pkg,
            ServicePolicy {
                auto_start: false,
                ..ServicePolicy::default()
            },
        );

        let detail = env.app.get_service_detail(&registration_id).unwrap();
        assert_eq!(detail.registration_id, registration_id);
        assert_eq!(detail.summary_kind, SummaryKind::Idle);
        assert_eq!(detail.state, ServiceState::Stopped);
        assert!(!action(&detail.allowed_actions, "stop").allowed);
        assert!(action(&detail.allowed_actions, "start").allowed);
        assert!(action(&detail.allowed_actions, "restart").allowed);

        let started = env.app.start_service(&registration_id).unwrap();
        assert_eq!(started.registration_id, registration_id);
        assert!(started.revision >= detail.revision);

        let process = wait_until("service process launched", || {
            let process = env.factory.latest();
            let running = {
                let state = process.state.lock().unwrap();
                !state.exited
            };
            running.then_some(process)
        });
        process.emit_ready("http://127.0.0.1:43123/");

        let ready = wait_until("service ready detail", || {
            let detail = env.app.get_service_detail(&registration_id).ok()?;
            (detail.state == ServiceState::Ready).then_some(detail)
        });
        assert_eq!(ready.summary_kind, SummaryKind::Running);
        assert_eq!(
            ready.ready_url.as_deref(),
            Some("http://127.0.0.1:43123/")
        );
        assert_eq!(ready.ready_links.len(), 1);
        assert_eq!(ready.ready_links[0].url, "http://127.0.0.1:43123/");
        assert!(action(&ready.allowed_actions, "stop").allowed);
        assert!(!action(&ready.allowed_actions, "start").allowed);
        assert!(action(&ready.allowed_actions, "restart").allowed);
        let ready_session_id = ready.current_session.as_ref().unwrap().session_id.clone();

        // Restart yields a new session that becomes ready again.
        let restarted = env.app.restart_service(&registration_id).unwrap();
        assert_eq!(restarted.registration_id, registration_id);
        let next_process = wait_until("restart launched new process", || {
            let processes = env.factory.processes.lock().unwrap();
            if processes.len() >= 2 {
                Some(processes.last().unwrap().clone())
            } else {
                None
            }
        });
        next_process.emit_ready("http://127.0.0.1:43124/");

        let ready_again = wait_until("restarted service ready", || {
            let detail = env.app.get_service_detail(&registration_id).ok()?;
            let new_session = detail
                .current_session
                .as_ref()
                .is_some_and(|session| session.session_id != ready_session_id);
            (detail.state == ServiceState::Ready && new_session).then_some(detail)
        });
        assert_eq!(
            ready_again.ready_url.as_deref(),
            Some("http://127.0.0.1:43124/")
        );
        assert!(env.app.get_shell_navigation().unwrap().items[0].summary_kind
            == SummaryKind::Running);

        // Stop and wait until settled.
        let stopped = env.app.stop_service(&registration_id).unwrap();
        assert_eq!(stopped.registration_id, registration_id);
        assert!(matches!(
            stopped.state,
            ServiceState::Stopping | ServiceState::Stopped
        ));

        let stopped_detail = wait_until("service stopped detail", || {
            let detail = env.app.get_service_detail(&registration_id).ok()?;
            (detail.state == ServiceState::Stopped).then_some(detail)
        });
        assert_eq!(stopped_detail.summary_kind, SummaryKind::Idle);
        assert!(stopped_detail.ready_url.is_none());
        assert!(action(&stopped_detail.allowed_actions, "start").allowed);
        assert!(!action(&stopped_detail.allowed_actions, "stop").allowed);

        // Records service activity with a navigable route and unread state.
        let activity = env
            .app
            .get_activity_page(ActivityQuery::default())
            .unwrap();
        assert!(!activity.items.is_empty());
        assert!(activity.items.iter().any(|item| {
            item.category == crate::application::read_models::ActivityCategory::Service
                && item.registration_id.as_deref() == Some(registration_id.as_str())
                && item.navigate_to.as_deref()
                    == Some(format!("/services/{registration_id}").as_str())
        }));
        assert!(activity.items.iter().filter(|item| {
            item.category == crate::application::read_models::ActivityCategory::Service
        }).all(|item| item.registration_id.as_deref() == Some(registration_id.as_str())));

        // Errors map cleanly.
        let missing = env.app.start_service("missing-service").unwrap_err();
        assert_eq!(missing.code, IpcErrorCode::NotFound);
    }

    #[test]
    fn archived_registration_detail_returns_snapshot_and_rejects_live_registrations() {
        let env = TestEnv::new("archived-detail");
        let pkg = TempPackage::task("archived-detail");
        let (registration_id, _) = env.register_task(&pkg, OverlapPolicy::Skip);

        let live = env
            .app
            .get_archived_registration_detail(&registration_id, None, None)
            .unwrap_err();
        assert_eq!(live.code, IpcErrorCode::NotFound);
        assert_eq!(live.detail.as_deref(), Some("not_found"));

        env.app
            .archive_registration(&registration_id, false)
            .unwrap();
        let detail = env
            .app
            .get_archived_registration_detail(&registration_id, None, None)
            .unwrap();
        assert_eq!(detail.registration_id, registration_id);
        assert_eq!(detail.name, "Commands Task");
        assert_eq!(detail.kind, "task");
        assert_eq!(detail.manifest_id, "pm.test.commands.archived-detail");
        assert_eq!(detail.version.as_deref(), Some("1.0.0"));
        assert!(!detail.removed_at.is_empty());
        assert!(detail
            .activities
            .iter()
            .any(|item| item.kind == "registration_archived"));
        assert!(detail
            .activities
            .iter()
            .all(|item| item.registration_id.as_deref() == Some(registration_id.as_str())
                || item.entity_id == registration_id));

        let missing = env
            .app
            .get_archived_registration_detail("missing-id", None, None)
            .unwrap_err();
        assert_eq!(missing.code, IpcErrorCode::NotFound);
    }

    // -- Shutdown gate ------------------------------------------------------

    #[test]
    fn shutdown_gates_task_and_service_start_actions() {
        let env = TestEnv::new("shutdown-gate");
        let task_pkg = TempPackage::task("shutdown-task");
        let (task_registration_id, _) =
            env.register_task(&task_pkg, OverlapPolicy::Skip);
        let service_pkg = TempPackage::service("shutdown-service");
        let service_registration_id = env.register_service(&service_pkg, ServicePolicy::default());

        env.lifecycle.shutdown().unwrap();

        let run_error = env.app.run_task(&task_registration_id, None, None).unwrap_err();
        assert_eq!(run_error.code, IpcErrorCode::Unavailable);
        assert_eq!(run_error.detail.as_deref(), Some("shutting_down"));

        let start_error = env.app.start_service(&service_registration_id).unwrap_err();
        assert_eq!(start_error.code, IpcErrorCode::Unavailable);
        assert_eq!(start_error.detail.as_deref(), Some("shutting_down"));

        let restart_error = env.app.restart_service(&service_registration_id).unwrap_err();
        assert_eq!(restart_error.code, IpcErrorCode::Unavailable);
        assert_eq!(restart_error.detail.as_deref(), Some("shutting_down"));

        let task_detail = env.app.get_task_detail(&task_registration_id).unwrap();
        let run = action(&task_detail.allowed_actions, "run");
        assert!(!run.allowed);
        assert_eq!(run.reason.as_deref(), Some("application is shutting down"));

        let service_detail = env.app.get_service_detail(&service_registration_id).unwrap();
        for name in ["start", "restart"] {
            let entry = action(&service_detail.allowed_actions, name);
            assert!(!entry.allowed);
            assert_eq!(entry.reason.as_deref(), Some("application is shutting down"));
        }
    }

    // -- History & managed logs ---------------------------------------------

    #[test]
    fn history_and_run_log_commands_cover_history_details_logs_and_errors() {
        let env = TestEnv::new("history");
        let pkg = TempPackage::task("history");
        let (registration_id, _) = env.register_task(&pkg, OverlapPolicy::Skip);

        let receipt = env
            .app
            .run_task(&registration_id, Some(json!({})), Some("history-key".to_string()))
            .unwrap();
        assert_eq!(receipt.outcome, RequestOutcome::Started);
        let execution_id = receipt.execution_id.clone().expect("execution id");
        wait_until("execution succeeds", || {
            let detail = env.app.get_execution_detail(&execution_id).ok()?;
            (detail.execution.status == ExecutionState::Succeeded).then_some(())
        });

        let page = env
            .app
            .get_task_request_history(&registration_id, RequestHistoryQuery::default())
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert!(page.next_cursor.is_none());
        let item = page.items[0].clone();
        assert_eq!(item.request_id, receipt.request_id);
        assert_eq!(item.registration_id, registration_id);
        assert_eq!(item.outcome, RequestOutcome::Started);
        assert_eq!(item.status, RequestStatus::Started);
        assert_eq!(item.principal_type, "user");
        assert!(!item.principal_id.is_empty());
        let execution = item.execution.as_ref().expect("execution summary");
        assert_eq!(execution.execution_id, execution_id);
        assert_eq!(execution.state, ExecutionState::Succeeded);
        assert_eq!(execution.attempts.len(), 1);
        let attempt = execution.attempts[0].clone();
        assert_eq!(attempt.attempt_no, 1);
        assert!(!attempt.log_available, "scripted executor writes no log file");

        let detail = env.app.get_request_detail(&receipt.request_id).unwrap();
        assert_eq!(detail, item);

        let executions = env
            .app
            .get_execution_history(&registration_id, ExecutionHistoryQuery::default())
            .unwrap();
        assert_eq!(executions.items.len(), 1);
        assert_eq!(executions.items[0].execution_id, execution_id);
        assert_eq!(executions.items[0].run_id.as_deref(), Some(attempt.run_id.as_str()));
        assert_eq!(executions.items[0].task_name, "Commands Task");

        // Missing log: summary is preserved and the page is empty.
        env.lifecycle
            .database()
            .with_write_txn(|tx| {
                tx.execute(
                    "UPDATE attempts SET summary = ?2 WHERE id = ?1",
                    params![attempt.run_id, "saved summary"],
                )?;
                Ok(())
            })
            .unwrap();
        let missing = env
            .app
            .get_run_log_page(&attempt.run_id, LogPageQuery::default())
            .unwrap();
        assert!(missing.entries.is_empty());
        assert!(!missing.log_available);
        assert!(missing.eof);
        assert_eq!(missing.byte_cursor, 0);
        assert_eq!(missing.next_cursor, None);
        assert_eq!(missing.total_bytes, 0);
        assert!(!missing.truncated);
        assert_eq!(missing.logging_state, LoggingState::Ok);
        assert_eq!(missing.degraded_reason, None);
        assert_eq!(missing.byte_limit, DEFAULT_RUN_LOG_MAX_BYTES);
        assert_eq!(missing.summary.as_deref(), Some("saved summary"));

        let missing_tail = env
            .app
            .tail_run_log(&attempt.run_id, LogTailQuery::default())
            .unwrap();
        assert_eq!(missing_tail.direction, LogPageDirection::Forward);
        assert_eq!(missing_tail.next_cursor, Some(0));
        assert!(missing_tail.eof);
        assert!(!missing_tail.log_available);

        // Managed log written under the bound run directory is paged by offset.
        let log_dir = env
            ._root
            .data_dir()
            .join("logs")
            .join("tasks")
            .join(&execution_id)
            .join(&attempt.run_id);
        fs::create_dir_all(&log_dir).unwrap();
        let log_path = log_dir.join("run.log");
        fs::write(&log_path, b"[stdout] first\n[stderr] oops\n[stdout] last\n").unwrap();

        let latest = env
            .app
            .get_run_log_page(
                &attempt.run_id,
                LogPageQuery {
                    limit: Some(2),
                    ..LogPageQuery::default()
                },
            )
            .unwrap();
        assert_eq!(latest.direction, LogPageDirection::Backward);
        assert!(latest.log_available);
        assert_eq!(latest.byte_limit, DEFAULT_RUN_LOG_MAX_BYTES);
        assert_eq!(latest.total_bytes, 43);
        assert!(!latest.eof);
        assert_eq!(latest.entries.len(), 2);
        assert_eq!(latest.entries[0].offset, 15);
        assert_eq!(latest.entries[0].stream, LogStream::Stderr);
        assert_eq!(latest.entries[0].text, "oops");
        assert_eq!(latest.entries[1].offset, 29);
        assert_eq!(latest.entries[1].stream, LogStream::Stdout);
        assert_eq!(latest.entries[1].text, "last");
        assert_eq!(latest.byte_cursor, 15);
        assert_eq!(latest.next_cursor, Some(15));
        assert_eq!(latest.summary.as_deref(), Some("saved summary"));

        let older = env
            .app
            .get_run_log_page(
                &attempt.run_id,
                LogPageQuery {
                    before_offset: latest.next_cursor,
                    limit: Some(2),
                    ..LogPageQuery::default()
                },
            )
            .unwrap();
        assert_eq!(older.entries.len(), 1);
        assert_eq!(older.entries[0].offset, 0);
        assert_eq!(older.entries[0].text, "first");
        assert_eq!(older.byte_cursor, 0);
        assert_eq!(older.next_cursor, None);
        assert!(older.eof);

        let tail = env
            .app
            .tail_run_log(
                &attempt.run_id,
                LogTailQuery {
                    stream: Some(LogStream::Stdout),
                    after_offset: Some(0),
                    limit: Some(2),
                },
            )
            .unwrap();
        assert_eq!(tail.direction, LogPageDirection::Forward);
        assert_eq!(tail.entries.len(), 2);
        assert_eq!(tail.entries[0].text, "first");
        assert_eq!(tail.entries[1].text, "last");
        assert!(tail.entries.iter().all(|entry| entry.stream == LogStream::Stdout));
        assert_eq!(tail.byte_cursor, 43);
        assert_eq!(tail.next_cursor, Some(43));
        assert!(tail.eof);

        // History reflects the now-available managed log.
        let refreshed = env
            .app
            .get_task_request_history(&registration_id, RequestHistoryQuery::default())
            .unwrap();
        assert!(refreshed.items[0]
            .execution
            .as_ref()
            .unwrap()
            .attempts[0]
            .log_available);

        // Cursor past the end is a Validation error.
        let beyond = env
            .app
            .get_run_log_page(
                &attempt.run_id,
                LogPageQuery {
                    before_offset: Some(999),
                    ..LogPageQuery::default()
                },
            )
            .unwrap_err();
        assert_eq!(beyond.code, IpcErrorCode::Validation);

        // Tampering the stored path is rejected as Forbidden.
        let original_path = log_path.to_string_lossy().into_owned();
        env.lifecycle
            .database()
            .with_write_txn(|tx| {
                tx.execute(
                    "UPDATE attempts SET log_path = ?2 WHERE id = ?1",
                    params![attempt.run_id, "C:\\outside\\run.log"],
                )?;
                Ok(())
            })
            .unwrap();
        let tampered = env
            .app
            .get_run_log_page(&attempt.run_id, LogPageQuery::default())
            .unwrap_err();
        assert_eq!(tampered.code, IpcErrorCode::Forbidden);
        assert_eq!(tampered.detail.as_deref(), Some("log_path_mismatch"));
        env.lifecycle
            .database()
            .with_write_txn(|tx| {
                tx.execute(
                    "UPDATE attempts SET log_path = ?2 WHERE id = ?1",
                    params![attempt.run_id, original_path],
                )?;
                Ok(())
            })
            .unwrap();

        // Missing records map to NotFound.
        let missing_run = env
            .app
            .get_run_log_page("missing-run", LogPageQuery::default())
            .unwrap_err();
        assert_eq!(missing_run.code, IpcErrorCode::NotFound);
        let missing_request = env.app.get_request_detail("missing-request").unwrap_err();
        assert_eq!(missing_request.code, IpcErrorCode::NotFound);
        let missing_registration = env
            .app
            .get_task_request_history("missing-registration", RequestHistoryQuery::default())
            .unwrap_err();
        assert_eq!(missing_registration.code, IpcErrorCode::NotFound);
    }

    #[test]
    fn history_and_service_log_commands_cover_sessions_details_and_logs() {
        let env = TestEnv::new("service-history");
        let pkg = TempPackage::service("history");
        let registration_id = env.register_service(
            &pkg,
            ServicePolicy {
                auto_start: false,
                ..ServicePolicy::default()
            },
        );

        env.app.start_service(&registration_id).unwrap();
        let process = wait_until("service process launched", || {
            let process = env.factory.latest();
            let running = {
                let state = process.state.lock().unwrap();
                !state.exited
            };
            running.then_some(process)
        });
        process.emit_ready("http://127.0.0.1:43125/");
        let ready = wait_until("service ready detail", || {
            let detail = env.app.get_service_detail(&registration_id).ok()?;
            (detail.state == ServiceState::Ready).then_some(detail)
        });
        let session_id = ready.current_session.as_ref().unwrap().session_id.clone();

        let page = env
            .app
            .get_service_session_history(&registration_id, ServiceSessionHistoryQuery::default())
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert!(page.next_cursor.is_none());
        let session = page.items[0].clone();
        assert_eq!(session.session_id, session_id);
        assert_eq!(session.registration_id, registration_id);
        assert_eq!(session.state, ServiceState::Ready);
        assert_eq!(session.ready_url.as_deref(), Some("http://127.0.0.1:43125/"));
        assert_eq!(session.ready_message.as_deref(), Some("ready"));
        assert_eq!(session.ready_links.len(), 1);
        assert_eq!(session.ready_links[0].url, "http://127.0.0.1:43125/");
        assert!(!session.log_available);

        let detail = env.app.get_service_session_detail(&session_id).unwrap();
        assert_eq!(detail.session, session);
        assert!(detail.revision >= page.revision);

        // Missing service log keeps the page empty and reports unavailability.
        let missing = env
            .app
            .get_service_log_page(&session_id, LogPageQuery::default())
            .unwrap();
        assert!(missing.entries.is_empty());
        assert!(!missing.log_available);
        assert!(missing.eof);
        assert_eq!(missing.next_cursor, None);
        assert_eq!(missing.summary, session.summary);

        let log_dir = env
            ._root
            .data_dir()
            .join("logs")
            .join("services")
            .join(&session_id);
        fs::create_dir_all(&log_dir).unwrap();
        fs::write(
            log_dir.join("run.log"),
            b"[stderr] ready\n[stderr] listening\n",
        )
        .unwrap();

        let tail = env
            .app
            .tail_service_log(
                &session_id,
                LogTailQuery {
                    stream: Some(LogStream::Stderr),
                    after_offset: Some(0),
                    limit: Some(1),
                },
            )
            .unwrap();
        assert!(tail.log_available);
        assert_eq!(tail.direction, LogPageDirection::Forward);
        assert_eq!(tail.entries.len(), 1);
        assert_eq!(tail.entries[0].text, "ready");
        assert_eq!(tail.entries[0].stream, LogStream::Stderr);
        assert!(!tail.eof);
        assert_eq!(tail.next_cursor, Some(tail.entries[0].offset + 15));

        let latest = env
            .app
            .get_service_log_page(
                &session_id,
                LogPageQuery {
                    limit: Some(1),
                    ..LogPageQuery::default()
                },
            )
            .unwrap();
        assert_eq!(latest.entries.len(), 1);
        assert_eq!(latest.entries[0].text, "listening");
        assert!(!latest.eof);

        let refreshed = env
            .app
            .get_service_session_history(&registration_id, ServiceSessionHistoryQuery::default())
            .unwrap();
        assert!(refreshed.items[0].log_available);

        env.app.stop_service(&registration_id).unwrap();
        wait_until("service stopped detail", || {
            let detail = env.app.get_service_detail(&registration_id).ok()?;
            (detail.state == ServiceState::Stopped).then_some(())
        });

        // Kind mismatch and missing records map to NotFound.
        let task_pkg = TempPackage::task("history-mismatch");
        let (task_registration_id, _) = env.register_task(&task_pkg, OverlapPolicy::Skip);
        let mismatch = env
            .app
            .get_service_session_history(
                &task_registration_id,
                ServiceSessionHistoryQuery::default(),
            )
            .unwrap_err();
        assert_eq!(mismatch.code, IpcErrorCode::NotFound);
        let mismatch = env
            .app
            .get_task_request_history(
                &registration_id,
                RequestHistoryQuery::default(),
            )
            .unwrap_err();
        assert_eq!(mismatch.code, IpcErrorCode::NotFound);
        let missing_session = env.app.get_service_session_detail("missing-session").unwrap_err();
        assert_eq!(missing_session.code, IpcErrorCode::NotFound);
        let missing_log = env
            .app
            .get_service_log_page("missing-session", LogPageQuery::default())
            .unwrap_err();
        assert_eq!(missing_log.code, IpcErrorCode::NotFound);
        let missing_tail = env
            .app
            .tail_service_log("missing-session", LogTailQuery::default())
            .unwrap_err();
        assert_eq!(missing_tail.code, IpcErrorCode::NotFound);
    }

    // -- Notification channels / routes / deliveries ----------------------

    #[test]
    fn notification_channel_route_delivery_and_quiet_hours_commands_round_trip() {
        let env = TestEnv::new("notif-commands");

        // Seeded built-in channel and fallback route.
        let channels = env.app.list_notification_channels().unwrap();
        assert_eq!(channels.len(), 1);
        assert_eq!(channels[0].id, "windows_native");
        assert_eq!(channels[0].channel_type, ChannelType::WindowsNative);
        assert!(channels[0].built_in);
        assert!(channels[0].enabled);
        let routes = env.app.list_notification_routes().unwrap();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].id, "default_desktop_route");
        assert_eq!(routes[0].target_channel_ids, vec!["windows_native"]);
        assert_eq!(env.app.get_quiet_hours().unwrap(), QuietHours::default());

        // Channel create with encrypted credentials; views/exports never leak.
        let mut input = NotificationChannelInput::webhook("Ops", "https://hooks.example.test/ops");
        input.credentials = Some(ChannelCredentials {
            token: Some("cmd-secret-token".to_string()),
            secret: None,
            device_key: None,
        });
        let created = env.app.create_notification_channel(input.clone()).unwrap();
        assert_eq!(created.name, "Ops");
        assert!(created.has_credentials);
        assert!(created.credentials_redacted);
        assert!(!serde_json::to_string(&created)
            .unwrap()
            .contains("cmd-secret-token"));
        let export = env.app.export_config().unwrap().to_string();
        assert!(!export.contains("cmd-secret-token"));
        let raw = env
            .app
            .lifecycle()
            .database()
            .read_json(
                "SELECT hex(credential_ciphertext) AS cipher FROM notification_channels WHERE id = ?1",
                &[&created.id],
            )
            .unwrap();
        let cipher_text = raw[0]["cipher"].as_str().unwrap();
        assert!(cipher_text.starts_with("504D454E433A")); // "PMENC:" in hex
        assert!(!cipher_text.contains("636D642D7365637265742D746F6B656E")); // plaintext hex absent

        // Updating without credentials preserves the stored ciphertext.
        let mut update = input.clone();
        update.name = "Ops renamed".to_string();
        update.credentials = None;
        update.follow_quiet_hours = false;
        let updated = env.app.update_notification_channel(&created.id, update).unwrap();
        assert_eq!(updated.name, "Ops renamed");
        assert!(updated.has_credentials);
        assert!(!updated.follow_quiet_hours);

        // Test send success and failure through the injected transport.
        let sent = env.app.test_notification_channel(&created.id).unwrap();
        assert!(sent.ok);
        assert_eq!(sent.status, DeliveryStatus::Delivered);
        assert_eq!(sent.attempts, 1);
        assert_eq!(sent.http_status, Some(200));
        let calls = env.transport.calls();
        assert_eq!(calls.len(), 1);
        assert!(calls[0]
            .headers
            .iter()
            .any(|(name, value)| name == "Authorization" && value == "Bearer cmd-secret-token"));

        env.transport.push(Err(TransportError::Timeout));
        env.transport.push(Err(TransportError::Timeout));
        let failed = env.app.test_notification_channel(&created.id).unwrap();
        assert!(!failed.ok);
        assert_eq!(failed.status, DeliveryStatus::Failed);
        assert_eq!(failed.attempts, 2);
        assert!(failed
            .error_summary
            .as_deref()
            .unwrap()
            .contains("timed out"));
        assert!(!failed.error_summary.unwrap().contains("cmd-secret-token"));

        // Built-in desktop test send is answered locally, never via HTTP.
        let calls_before_native = env.transport.calls().len();
        let native = env.app.test_notification_channel("windows_native").unwrap();
        assert!(native.ok);
        assert_eq!(native.attempts, 0);
        assert_eq!(env.transport.calls().len(), calls_before_native);

        // Route CRUD with target validation.
        let route_input = NotificationRouteInput {
            name: "Ops warnings".to_string(),
            enabled: true,
            sort_order: 5,
            source_scope: RouteSourceScope::All,
            source_registration_ids: Vec::new(),
            min_level: NotificationLevel::Warning,
            target_channel_ids: vec!["windows_native".to_string(), created.id.clone()],
        };
        let route = env.app.create_notification_route(route_input.clone()).unwrap();
        assert_eq!(route.target_channel_ids.len(), 2);
        assert!(!route.built_in);
        let route_updated = env
            .app
            .update_notification_route(
                &route.id,
                NotificationRouteInput {
                    name: "Ops errors".to_string(),
                    min_level: NotificationLevel::Error,
                    ..route_input.clone()
                },
            )
            .unwrap();
        assert_eq!(route_updated.name, "Ops errors");
        assert_eq!(route_updated.min_level, NotificationLevel::Error);
        assert_eq!(env.app.list_notification_routes().unwrap().len(), 2);

        // Deliveries are queryable newest-first with filters.
        let all = env
            .app
            .get_notification_deliveries(DeliveryQuery::default())
            .unwrap();
        assert_eq!(all.len(), 3);
        assert!(all.windows(2).all(|pair| pair[0].id > pair[1].id));
        let failed_only = env
            .app
            .get_notification_deliveries(DeliveryQuery {
                channel_id: Some(created.id.clone()),
                status: Some(DeliveryStatus::Failed),
                limit: Some(10),
            })
            .unwrap();
        assert_eq!(failed_only.len(), 1);
        assert_eq!(failed_only[0].status, DeliveryStatus::Failed);

        // Quiet hours persist and validate.
        let quiet = QuietHours {
            enabled: true,
            start: "22:00".to_string(),
            end: "07:00".to_string(),
            allow_error: true,
        };
        assert_eq!(env.app.update_quiet_hours(quiet.clone()).unwrap(), quiet);
        assert_eq!(env.app.get_quiet_hours().unwrap(), quiet);
        let invalid = env
            .app
            .update_quiet_hours(QuietHours {
                enabled: true,
                start: "25:00".to_string(),
                end: "07:00".to_string(),
                allow_error: false,
            })
            .unwrap_err();
        assert_eq!(invalid.code, IpcErrorCode::Validation);
        assert_eq!(invalid.detail.as_deref(), Some("validation"));

        // Validation / conflict / not found mapping.
        let mut bad = NotificationChannelInput::webhook("Bad", "https://hooks.example.test/x");
        bad.params = json!({"url": "https://hooks.example.test/x", "token": "inline"});
        let error = env.app.create_notification_channel(bad).unwrap_err();
        assert_eq!(error.code, IpcErrorCode::Validation);
        assert_eq!(error.detail.as_deref(), Some("validation"));
        let mut dup_native = NotificationChannelInput::webhook("Native", "https://unused.test");
        dup_native.channel_type = ChannelType::WindowsNative;
        dup_native.params = json!({});
        let conflict = env.app.create_notification_channel(dup_native).unwrap_err();
        assert_eq!(conflict.code, IpcErrorCode::Conflict);
        assert_eq!(conflict.detail.as_deref(), Some("windows_native_exists"));
        let built_in_channel = env
            .app
            .delete_notification_channel("windows_native")
            .unwrap_err();
        assert_eq!(built_in_channel.code, IpcErrorCode::Conflict);
        assert_eq!(built_in_channel.detail.as_deref(), Some("built_in_channel"));
        let built_in_route = env
            .app
            .delete_notification_route("default_desktop_route")
            .unwrap_err();
        assert_eq!(built_in_route.code, IpcErrorCode::Conflict);
        assert_eq!(built_in_route.detail.as_deref(), Some("built_in_route"));
        let missing = env.app.test_notification_channel("missing").unwrap_err();
        assert_eq!(missing.code, IpcErrorCode::NotFound);
        assert_eq!(missing.detail.as_deref(), Some("not_found"));
        let invalid_route = env
            .app
            .create_notification_route(NotificationRouteInput {
                name: "No targets".to_string(),
                enabled: true,
                sort_order: 1,
                source_scope: RouteSourceScope::All,
                source_registration_ids: Vec::new(),
                min_level: NotificationLevel::Info,
                target_channel_ids: vec!["missing".to_string()],
            })
            .unwrap_err();
        assert_eq!(invalid_route.code, IpcErrorCode::Validation);

        // Deleting a channel prunes route references; deleting routes works.
        env.app.delete_notification_channel(&created.id).unwrap();
        let after_delete = env
            .app
            .list_notification_routes()
            .unwrap()
            .into_iter()
            .find(|item| item.id == route.id)
            .unwrap();
        assert_eq!(after_delete.target_channel_ids, vec!["windows_native"]);
        env.app.delete_notification_route(&route.id).unwrap();
        assert_eq!(env.app.list_notification_routes().unwrap().len(), 1);
    }

    #[test]
    fn notification_publish_keeps_activity_when_quiet_or_failed_and_never_blocks() {
        use chrono::Timelike;
        let env = TestEnv::new("notif-publish");

        // A quiet-hours window around the fixed test clock's local time.
        let local = t0().with_timezone(&chrono::Local);
        let hour = local.hour();
        let quiet = QuietHours {
            enabled: true,
            start: format!("{:02}:00", (hour + 23) % 24),
            end: format!("{:02}:00", (hour + 1) % 24),
            allow_error: false,
        };
        env.app.update_quiet_hours(quiet).unwrap();

        let mut input = NotificationChannelInput::webhook("Ops", "https://hooks.example.test/ops");
        input.credentials = Some(ChannelCredentials {
            token: Some("activity-secret-token".to_string()),
            ..Default::default()
        });
        let channel = env.app.create_notification_channel(input).unwrap();
        env.app
            .create_notification_route(NotificationRouteInput {
                name: "Ops all".to_string(),
                enabled: true,
                sort_order: 1,
                source_scope: RouteSourceScope::All,
                source_registration_ids: Vec::new(),
                min_level: NotificationLevel::Info,
                target_channel_ids: vec!["windows_native".to_string(), channel.id.clone()],
            })
            .unwrap();

        let activity_count = || -> i64 {
            env.app
                .lifecycle()
                .database()
                .read_json(
                    "SELECT COUNT(*) AS n FROM activities WHERE entity_type = 'notify'",
                    &[],
                )
                .unwrap()[0]["n"]
                .as_i64()
                .unwrap()
        };

        let event = NotificationEvent {
            source: NotificationSource::Registration("reg-ops".to_string()),
            level: NotificationLevel::Warning,
            title: "Backup failed".to_string(),
            message: "exit code 1".to_string(),
            activation: NotificationActivation::task("exec-1", Some("run-1".to_string())),
        };
        let disposition = env.lifecycle.publish_notification(event).unwrap();
        assert_eq!(
            disposition,
            crate::bootstrap::lifecycle::NotificationDisposition::Delivered
        );
        assert_eq!(activity_count(), 1, "Activity persists despite quiet hours");
        std::thread::sleep(StdDuration::from_millis(60));
        assert_eq!(env.transport.calls().len(), 0, "quiet hours suppress delivery");
        let deliveries = env
            .app
            .get_notification_deliveries(DeliveryQuery::default())
            .unwrap();
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0].status, DeliveryStatus::SuppressedQuietHours);
        assert_eq!(deliveries[0].channel_id, channel.id);

        // Disable quiet hours and make the external endpoint time out. Publish
        // must return immediately; failure is recorded after two attempts and
        // does not create recursive notifications.
        env.app
            .update_quiet_hours(QuietHours {
                enabled: false,
                ..QuietHours::default()
            })
            .unwrap();
        env.transport.push(Err(TransportError::Timeout));
        env.transport.push(Err(TransportError::Timeout));
        let second = NotificationEvent {
            source: NotificationSource::Registration("reg-ops-2".to_string()),
            level: NotificationLevel::Error,
            title: "Service crashed".to_string(),
            message: "exit code 2".to_string(),
            activation: NotificationActivation::service("svc-1", Some("session-1".to_string())),
        };
        let started = Instant::now();
        env.lifecycle.publish_notification(second).unwrap();
        assert!(
            started.elapsed() < StdDuration::from_millis(100),
            "publish must not block on external HTTP"
        );
        let failed = wait_until("failed external delivery record", || {
            env.app
                .get_notification_deliveries(DeliveryQuery {
                    channel_id: Some(channel.id.clone()),
                    status: Some(DeliveryStatus::Failed),
                    limit: Some(10),
                })
                .ok()
                .and_then(|records| records.into_iter().next())
        });
        assert_eq!(failed.attempts, 2);
        assert!(failed
            .error_summary
            .as_deref()
            .unwrap()
            .contains("timed out"));
        assert!(!failed
            .error_summary
            .as_deref()
            .unwrap()
            .contains("activity-secret-token"));
        assert_eq!(env.transport.calls().len(), 2);
        assert_eq!(activity_count(), 2, "only the two published events");
        let all = env
            .app
            .get_notification_deliveries(DeliveryQuery::default())
            .unwrap();
        assert_eq!(all.len(), 2, "failure must not recurse into new deliveries");
    }

    #[test]
    fn notification_router_errors_map_to_stable_ipc_codes() {
        let validation: IpcError = NotificationRouterError::validation("bad").into();
        assert_eq!(validation.code, IpcErrorCode::Validation);
        assert_eq!(validation.detail.as_deref(), Some("validation"));
        let missing: IpcError = NotificationRouterError::not_found("gone").into();
        assert_eq!(missing.code, IpcErrorCode::NotFound);
        assert_eq!(missing.detail.as_deref(), Some("not_found"));
        let conflict: IpcError = NotificationRouterError::conflict("dup").into();
        assert_eq!(conflict.code, IpcErrorCode::Conflict);
        assert!(conflict.retryable);
        let unavailable: IpcError =
            NotificationRouterError::credential_unavailable("dpapi unavailable").into();
        assert_eq!(unavailable.code, IpcErrorCode::Unavailable);
        assert_eq!(unavailable.detail.as_deref(), Some("credential_unavailable"));
        let storage: IpcError = NotificationRouterError::storage("disk").into();
        assert_eq!(storage.code, IpcErrorCode::Storage);
        assert_eq!(storage.detail.as_deref(), Some("storage"));
    }

    // -- AI gateway: config, providers, routes, policies, callers, audit ----

    fn insert_ai_registration(env: &TestEnv, id: &str, kind: &str) {
        env.app
            .lifecycle()
            .database()
            .with_write_txn(|tx| {
                tx.execute(
                    "INSERT INTO registered_scripts
                         (id, path, manifest_id, name, kind, trusted, available,
                          created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?1, ?4, 1, 1, ?5, ?5)",
                    params![
                        id,
                        format!("C:\\pm-test\\{id}"),
                        format!("home.test.{id}"),
                        kind,
                        "2026-01-01T00:00:00.000Z"
                    ],
                )?;
                Ok(())
            })
            .unwrap();
    }

    fn ai_ok_reply(content: &str) -> crate::infrastructure::channels::HttpResponse {
        crate::infrastructure::channels::HttpResponse {
            status: 200,
            body: json!({
                "id": "chatcmpl-cmd",
                "object": "chat.completion",
                "choices": [{"index": 0, "message": {"role": "assistant", "content": content}}],
                "usage": {"prompt_tokens": 3, "completion_tokens": 4, "total_tokens": 7}
            })
            .to_string(),
        }
    }

    #[test]
    fn ai_gateway_configuration_and_audit_commands_round_trip() {
        let env = TestEnv::new("ai-gateway");
        insert_ai_registration(&env, "reg-ai", "task");

        // Gateway settings default off, loopback locked, port validated.
        let defaults = env.app.get_gateway_settings().unwrap();
        assert!(!defaults.enabled);
        assert!(!defaults.auto_start);
        assert_eq!(defaults.port, 17890);
        assert_eq!(defaults.listen_host, "127.0.0.1");
        let gateway_port = free_loopback_port();
        let settings = env
            .app
            .update_gateway_settings(GatewaySettings {
                enabled: true,
                auto_start: true,
                port: gateway_port,
                listen_host: "127.0.0.1".into(),
            })
            .unwrap();
        assert!(settings.enabled && settings.auto_start);
        assert_eq!(env.app.get_gateway_settings().unwrap(), settings);
        let status = env.app.get_gateway_status().unwrap();
        assert_eq!(status.listen_address, format!("127.0.0.1:{gateway_port}"));
        assert!(status.listening);
        assert!(!status.circuit_broken);
        let bad_settings = env
            .app
            .update_gateway_settings(GatewaySettings {
                port: 80,
                ..GatewaySettings::default()
            })
            .unwrap_err();
        assert_eq!(bad_settings.code, IpcErrorCode::Validation);
        let bad_host = env
            .app
            .update_gateway_settings(GatewaySettings {
                listen_host: "0.0.0.0".into(),
                ..GatewaySettings::default()
            })
            .unwrap_err();
        assert_eq!(bad_host.code, IpcErrorCode::Validation);

        // Provider CRUD with DPAPI-protected key and connectivity test.
        let secret_key = "sk-cmd-provider-secret";
        let mut provider_input =
            AiProviderInput::new("Primary", "https://primary.example.test/v1");
        provider_input.api_key = Some(secret_key.into());
        provider_input.timeout_seconds = 45;
        provider_input.models = vec!["gpt-4o-mini".into()];
        let provider = env.app.create_ai_provider(provider_input.clone()).unwrap();
        assert!(provider.has_api_key);
        assert!(provider.credentials_redacted);
        assert_eq!(provider.timeout_seconds, 45);
        assert!(!serde_json::to_string(&provider).unwrap().contains(secret_key));
        assert!(!env
            .app
            .export_config()
            .unwrap()
            .to_string()
            .contains(secret_key));
        assert_eq!(env.app.get_ai_provider(&provider.id).unwrap(), provider);
        assert_eq!(env.app.list_ai_providers().unwrap().len(), 1);

        env.transport.push(Ok(crate::infrastructure::channels::HttpResponse {
            status: 200,
            body: json!({"object": "list", "data": [{"id": "gpt-4o-mini"}]}).to_string(),
        }));
        let tested = env.app.test_ai_provider(&provider.id).unwrap();
        assert!(tested.ok);
        assert_eq!(tested.status_code, Some(200));
        let request = env.transport.calls().pop().unwrap();
        assert_eq!(request.url, "https://primary.example.test/v1/models");
        assert!(request
            .headers
            .iter()
            .any(|(name, value)| name == "Authorization" && value == &format!("Bearer {secret_key}")));
        env.transport.push(Err(TransportError::Timeout));
        let failed_test = env.app.test_ai_provider(&provider.id).unwrap();
        assert!(!failed_test.ok);
        assert!(failed_test
            .error_summary
            .as_deref()
            .unwrap()
            .contains("timed out"));
        assert!(!failed_test.error_summary.unwrap().contains(secret_key));

        let provider_update =
            AiProviderInput::new("Primary renamed", "https://primary.example.test/v1");
        let renamed = env.app.update_ai_provider(&provider.id, provider_update).unwrap();
        assert_eq!(renamed.name, "Primary renamed");
        assert!(renamed.has_api_key);
        let mut invalid_provider =
            AiProviderInput::new("Bad", "https://primary.example.test/v1");
        invalid_provider.api_key = Some("sk-x".into());
        invalid_provider.clear_api_key = true;
        let invalid = env.app.create_ai_provider(invalid_provider).unwrap_err();
        assert_eq!(invalid.code, IpcErrorCode::Validation);

        // Model route CRUD and alias conflict mapping.
        let route_input = ModelRouteInput {
            alias: "fast".into(),
            enabled: true,
            targets: vec![ModelTarget {
                provider_id: provider.id.clone(),
                model: "gpt-4o-mini".into(),
            }],
        };
        let route = env.app.create_ai_model_route(route_input.clone()).unwrap();
        assert_eq!(route.alias, "fast");
        assert_eq!(route.targets, route_input.targets);
        let duplicate = env.app.create_ai_model_route(route_input.clone()).unwrap_err();
        assert_eq!(duplicate.code, IpcErrorCode::Conflict);
        assert_eq!(duplicate.detail.as_deref(), Some("alias_exists"));
        assert_eq!(env.app.get_ai_model_route(&route.id).unwrap(), route);
        assert_eq!(env.app.list_ai_model_routes().unwrap().len(), 1);
        let route_updated = env
            .app
            .update_ai_model_route(
                &route.id,
                ModelRouteInput {
                    alias: "fast".into(),
                    enabled: false,
                    targets: route_input.targets.clone(),
                },
            )
            .unwrap();
        assert!(!route_updated.enabled);
        env.app
            .update_ai_model_route(
                &route.id,
                ModelRouteInput {
                    alias: "fast".into(),
                    enabled: true,
                    targets: route_input.targets.clone(),
                },
            )
            .unwrap();

        // Script AI policy round trip and validation.
        let mut policy = ScriptAiPolicy::disabled("reg-ai");
        policy.enabled = true;
        policy.default_model = Some("fast".into());
        policy.allowed_models = vec!["fast".into()];
        policy.max_concurrent_streams = 2;
        policy.rpm_limit = 60;
        policy.daily_request_limit = 2;
        policy.daily_token_limit = 10_000;
        policy.max_tokens_per_request = 256;
        let saved_policy = env.app.save_script_ai_policy(policy).unwrap();
        assert_eq!(env.app.get_script_ai_policy("reg-ai").unwrap(), Some(saved_policy.clone()));
        let invalid_policy = env
            .app
            .save_script_ai_policy(ScriptAiPolicy {
                enabled: true,
                allowed_models: Vec::new(),
                ..ScriptAiPolicy::disabled("reg-ai")
            })
            .unwrap_err();
        assert_eq!(invalid_policy.code, IpcErrorCode::Validation);

        // External caller lifecycle: token shown once, rotate/revoke/disable.
        let mut caller_input = ExternalCallerInput::new("Bot");
        caller_input.allowed_models = vec!["fast".into()];
        caller_input.default_model = Some("fast".into());
        caller_input.control_rpm_limit = 30;
        let created_caller = env.app.create_external_caller(caller_input.clone()).unwrap();
        assert!(created_caller.token.starts_with("pmx_"));
        assert!(created_caller.caller.has_token);
        assert!(!serde_json::to_string(&created_caller.caller)
            .unwrap()
            .contains(&created_caller.token));
        assert!(!serde_json::to_string(&created_caller.caller)
            .unwrap()
            .contains("tokenHash"));
        let caller_id = created_caller.caller.id.clone();
        assert_eq!(env.app.get_external_caller(&caller_id).unwrap(), created_caller.caller);
        assert_eq!(env.app.list_external_callers().unwrap().len(), 1);
        let rotated = env.app.rotate_external_caller_token(&caller_id).unwrap();
        assert_ne!(rotated.token, created_caller.token);
        assert!(env
            .app
            .ai_gateway()
            .authenticate_bearer(&created_caller.token, GatewayEntryType::AiProxy)
            .is_err());
        env.app
            .ai_gateway()
            .authenticate_bearer(&rotated.token, GatewayEntryType::AiProxy)
            .unwrap();
        let disabled = env.app.set_external_caller_enabled(&caller_id, false).unwrap();
        assert!(!disabled.enabled);
        assert!(env
            .app
            .ai_gateway()
            .authenticate_bearer(&rotated.token, GatewayEntryType::AiProxy)
            .is_err());
        env.app.set_external_caller_enabled(&caller_id, true).unwrap();
        let revoked = env.app.revoke_external_caller_token(&caller_id).unwrap();
        assert!(!revoked.has_token);
        assert_eq!(revoked.token_prefix, "");
        let rotated_again = env.app.rotate_external_caller_token(&caller_id).unwrap();
        env.app
            .ai_gateway()
            .authenticate_bearer(&rotated_again.token, GatewayEntryType::AiProxy)
            .unwrap();
        let updated_caller = env
            .app
            .update_external_caller(
                &caller_id,
                ExternalCallerInput {
                    name: "Bot renamed".into(),
                    ..caller_input.clone()
                },
            )
            .unwrap();
        assert_eq!(updated_caller.name, "Bot renamed");
        assert!(updated_caller.has_token);

        // Capability grants.
        assert!(env
            .app
            .list_caller_script_permissions(PrincipalType::ExternalCaller, &caller_id)
            .unwrap()
            .is_empty());
        let permission = env
            .app
            .set_caller_script_permission(CallerScriptPermissionInput {
                principal_type: PrincipalType::ExternalCaller,
                principal_id: caller_id.clone(),
                registration_id: "reg-ai".into(),
                read: true,
                trigger: true,
                stop: false,
            })
            .unwrap();
        assert!(permission.read && permission.trigger && !permission.stop);
        assert_eq!(
            env.app
                .list_caller_script_permissions(PrincipalType::ExternalCaller, &caller_id)
                .unwrap(),
            vec![permission]
        );
        env.app
            .delete_caller_script_permission(
                PrincipalType::ExternalCaller,
                &caller_id,
                "reg-ai",
            )
            .unwrap();
        assert!(env
            .app
            .list_caller_script_permissions(PrincipalType::ExternalCaller, &caller_id)
            .unwrap()
            .is_empty());

        // Proxy audit is queryable through the command and never stores prompts.
        let prompt_marker = "CMD-SECRET-PROMPT-MARKER";
        env.transport.push(Ok(ai_ok_reply("cmd-reply")));
        let run_token = env
            .app
            .ai_gateway()
            .issue_run_token("reg-ai", "run-cmd")
            .unwrap()
            .token;
        let response = env.app.ai_gateway().proxy_chat_completion(
            &run_token,
            json!({
                "model": "fast",
                "messages": [{"role": "user", "content": prompt_marker}]
            }),
        );
        assert_eq!(response.status_code, 200);
        assert_eq!(response.upstream_provider.as_deref(), Some("Primary renamed"));
        let audit = env
            .app
            .get_gateway_audit(GatewayAuditQuery {
                entry_type: Some(GatewayEntryType::AiProxy),
                limit: Some(10),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0].status_code, 200);
        assert_eq!(audit[0].principal_id, "reg-ai");
        assert_eq!(audit[0].input_tokens, Some(3));
        assert_eq!(audit[0].output_tokens, Some(4));
        assert!(!serde_json::to_string(&audit).unwrap().contains(prompt_marker));
        let errors = env
            .app
            .get_gateway_audit(GatewayAuditQuery {
                only_errors: Some(true),
                ..Default::default()
            })
            .unwrap();
        assert!(errors.is_empty());

        // Missing/bad ids map to stable IPC errors.
        assert_eq!(
            env.app.get_ai_provider("missing").unwrap_err().code,
            IpcErrorCode::NotFound
        );
        assert_eq!(
            env.app.get_external_caller("missing").unwrap_err().code,
            IpcErrorCode::NotFound
        );
        env.app.delete_script_ai_policy("reg-ai").unwrap();
        assert_eq!(env.app.get_script_ai_policy("reg-ai").unwrap(), None);
        assert_eq!(
            env.app.delete_ai_provider(&provider.id).unwrap_err().code,
            IpcErrorCode::Conflict
        );
        env.app.delete_ai_model_route(&route.id).unwrap();
        env.app.delete_ai_provider(&provider.id).unwrap();
        env.app.delete_external_caller(&caller_id).unwrap();
        assert!(env.app.list_external_callers().unwrap().is_empty());
    }

    #[test]
    fn gateway_listener_defaults_off_and_commands_start_stop_loopback_only() {
        let env = TestEnv::new("gateway-listener-cmd");
        let status = env.app.get_gateway_status().unwrap();
        assert!(!status.listening, "default gateway must not listen");
        assert_eq!(status.listen_address, "127.0.0.1:17890");
        assert!(status.bind_error.is_none());

        let port = free_loopback_port();
        env.app
            .update_gateway_settings(GatewaySettings {
                enabled: false,
                auto_start: false,
                port,
                listen_host: "127.0.0.1".into(),
            })
            .unwrap();
        let status = env.app.get_gateway_status().unwrap();
        assert!(!status.listening);
        assert_eq!(status.listen_address, format!("127.0.0.1:{port}"));

        let started = env.app.start_gateway().unwrap();
        assert!(started.listening);
        assert!(started.settings.enabled);
        assert_eq!(started.listen_address, format!("127.0.0.1:{port}"));
        drop(std::net::TcpStream::connect(("127.0.0.1", port)).unwrap());

        let stopped = env.app.stop_gateway().unwrap();
        assert!(!stopped.listening);
        assert!(!stopped.settings.enabled);
        assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());

        // update_gateway_settings synchronizes explicit enable / disable.
        env.app
            .update_gateway_settings(GatewaySettings {
                enabled: true,
                auto_start: false,
                port,
                listen_host: "127.0.0.1".into(),
            })
            .unwrap();
        assert!(env.app.get_gateway_status().unwrap().listening);
        env.app
            .update_gateway_settings(GatewaySettings {
                enabled: false,
                auto_start: false,
                port,
                listen_host: "127.0.0.1".into(),
            })
            .unwrap();
        assert!(!env.app.get_gateway_status().unwrap().listening);

        // Occupied port reports an explicit unavailable bind error and never
        // reports a false listening state.
        let occupied = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
        let error = env
            .app
            .update_gateway_settings(GatewaySettings {
                enabled: true,
                auto_start: false,
                port,
                listen_host: "127.0.0.1".into(),
            })
            .unwrap_err();
        assert_eq!(error.code, IpcErrorCode::Unavailable);
        assert_eq!(error.detail.as_deref(), Some("gateway_bind_failed"));
        let status = env.app.get_gateway_status().unwrap();
        assert!(!status.listening);
        assert!(status.bind_error.is_some());
        drop(occupied);
        let started = env.app.start_gateway().unwrap();
        assert!(started.listening);
        assert!(started.bind_error.is_none());
    }

    #[test]
    fn shell_navigation_gateway_nav_reflects_listener_and_circuit_state() {
        use crate::application::read_models::GatewayNavStatus;

        let env = TestEnv::new("nav-gateway");
        let nav = env.app.get_shell_navigation().unwrap();
        assert_eq!(nav.gateway_nav.status, GatewayNavStatus::Idle);
        assert_eq!(nav.gateway_nav.active_alerts, 0);

        let port = free_loopback_port();
        env.app
            .update_gateway_settings(GatewaySettings {
                enabled: true,
                auto_start: false,
                port,
                listen_host: "127.0.0.1".into(),
            })
            .unwrap();
        let nav = env.app.get_shell_navigation().unwrap();
        assert_eq!(nav.gateway_nav.status, GatewayNavStatus::Ready);
        assert_eq!(nav.gateway_nav.active_alerts, 0);

        // Trigger a daily quota circuit breaker through the real proxy path.
        insert_ai_registration(&env, "reg-nav", "task");
        let provider = env
            .app
            .create_ai_provider(AiProviderInput::new(
                "Primary",
                "https://primary.example.test/v1",
            ))
            .unwrap();
        env.app
            .create_ai_model_route(ModelRouteInput {
                alias: "fast".into(),
                enabled: true,
                targets: vec![ModelTarget {
                    provider_id: provider.id.clone(),
                    model: "gpt-4o-mini".into(),
                }],
            })
            .unwrap();
        let mut policy = ScriptAiPolicy::disabled("reg-nav");
        policy.enabled = true;
        policy.default_model = Some("fast".into());
        policy.allowed_models = vec!["fast".into()];
        policy.daily_request_limit = 1;
        env.app.save_script_ai_policy(policy).unwrap();
        let token = env
            .app
            .ai_gateway()
            .issue_run_token("reg-nav", "run-nav")
            .unwrap()
            .token;
        let request = json!({
            "model": "fast",
            "messages": [{"role": "user", "content": "nav circuit"}]
        });
        env.transport.push(Ok(ai_ok_reply("first")));
        assert_eq!(
            env.app
                .ai_gateway()
                .proxy_chat_completion(&token, request.clone())
                .status_code,
            200
        );
        assert_eq!(
            env.app
                .ai_gateway()
                .proxy_chat_completion(&token, request)
                .status_code,
            429
        );
        let nav = env.app.get_shell_navigation().unwrap();
        assert_eq!(nav.gateway_nav.status, GatewayNavStatus::Ready);
        assert_eq!(nav.gateway_nav.active_alerts, 1);

        // Bind failure reports the error status without pretending to listen.
        env.app.stop_gateway().unwrap();
        let occupied = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
        let error = env
            .app
            .update_gateway_settings(GatewaySettings {
                enabled: true,
                auto_start: false,
                port,
                listen_host: "127.0.0.1".into(),
            })
            .unwrap_err();
        assert_eq!(error.detail.as_deref(), Some("gateway_bind_failed"));
        let nav = env.app.get_shell_navigation().unwrap();
        assert_eq!(nav.gateway_nav.status, GatewayNavStatus::Error);
        assert_eq!(nav.gateway_nav.active_alerts, 1);
        drop(occupied);
    }

    #[test]
    fn get_gateway_usage_summary_aggregates_today_and_quota_limits() {
        let env = TestEnv::new("gateway-usage-cmd");
        insert_ai_registration(&env, "reg-usage", "task");
        let provider = env
            .app
            .create_ai_provider(AiProviderInput::new(
                "Primary",
                "https://primary.example.test/v1",
            ))
            .unwrap();
        env.app
            .create_ai_model_route(ModelRouteInput {
                alias: "fast".into(),
                enabled: true,
                targets: vec![ModelTarget {
                    provider_id: provider.id.clone(),
                    model: "gpt-4o-mini".into(),
                }],
            })
            .unwrap();
        let mut policy = ScriptAiPolicy::disabled("reg-usage");
        policy.enabled = true;
        policy.default_model = Some("fast".into());
        policy.allowed_models = vec!["fast".into()];
        policy.daily_request_limit = 4;
        policy.daily_token_limit = 10_000;
        policy.max_tokens_per_request = 128;
        env.app.save_script_ai_policy(policy).unwrap();
        let mut caller_input = ExternalCallerInput::new("QQ Bot");
        caller_input.allowed_models = vec!["fast".into()];
        caller_input.default_model = Some("fast".into());
        caller_input.daily_request_limit = 9;
        caller_input.daily_token_limit = 0;
        let caller = env.app.create_external_caller(caller_input).unwrap();

        let run_token = env
            .app
            .ai_gateway()
            .issue_run_token("reg-usage", "run-usage")
            .unwrap()
            .token;
        let request = json!({
            "model": "fast",
            "messages": [{"role": "user", "content": "usage test"}]
        });
        env.transport.push(Ok(ai_ok_reply("ok")));
        assert_eq!(
            env.app
                .ai_gateway()
                .proxy_chat_completion(&run_token, request.clone())
                .status_code,
            200
        );
        // Forwarded upstream error still counts as a request and an error.
        env.transport.push(Ok(crate::infrastructure::channels::HttpResponse {
            status: 400,
            body: json!({"error": {"message": "bad upstream"}}).to_string(),
        }));
        assert_eq!(
            env.app
                .ai_gateway()
                .proxy_chat_completion(&run_token, request.clone())
                .status_code,
            400
        );
        env.transport.push(Ok(ai_ok_reply("caller ok")));
        assert_eq!(
            env.app
                .ai_gateway()
                .proxy_chat_completion(&caller.token, request)
                .status_code,
            200
        );

        let summary = env.app.get_gateway_usage_summary().unwrap();
        assert_eq!(
            summary.date,
            t0().with_timezone(&chrono::Local).format("%Y-%m-%d").to_string()
        );
        assert_eq!(summary.total_requests, 3);
        assert_eq!(summary.error_requests, 1);
        assert_eq!(summary.total_input_tokens, 6);
        assert_eq!(summary.total_output_tokens, 8);
        assert_eq!(summary.principals.len(), 2);
        let task = summary
            .principals
            .iter()
            .find(|principal| principal.principal_id == "reg-usage")
            .unwrap();
        assert_eq!(task.principal_name.as_deref(), Some("reg-usage"));
        assert_eq!(task.requests, 2);
        assert_eq!(task.input_tokens, 3);
        assert_eq!(task.output_tokens, 4);
        assert_eq!(task.daily_request_limit, Some(4));
        assert_eq!(task.daily_token_limit, Some(10_000));
        let caller_usage = summary
            .principals
            .iter()
            .find(|principal| principal.principal_id == caller.caller.id)
            .unwrap();
        assert_eq!(caller_usage.principal_name.as_deref(), Some("QQ Bot"));
        assert_eq!(caller_usage.requests, 1);
        assert_eq!(caller_usage.input_tokens, 3);
        assert_eq!(caller_usage.output_tokens, 4);
        assert_eq!(caller_usage.daily_request_limit, Some(9));
        assert_eq!(caller_usage.daily_token_limit, None);

        let json = serde_json::to_value(&summary).unwrap();
        assert_eq!(json["totalRequests"], 3);
        assert_eq!(json["errorRequests"], 1);
        assert_eq!(json["totalInputTokens"], 6);
        let task_json = json["principals"]
            .as_array()
            .unwrap()
            .iter()
            .find(|principal| principal["principalId"] == "reg-usage")
            .unwrap();
        assert_eq!(task_json["dailyRequestLimit"], 4);
        assert_eq!(task_json["dailyTokenLimit"], 10_000);
    }

    #[test]
    fn ai_gateway_error_mapping_is_stable() {
        let validation: IpcError = AiGatewayError::validation("bad").into();
        assert_eq!(validation.code, IpcErrorCode::Validation);
        assert_eq!(validation.detail.as_deref(), Some("validation"));
        let missing: IpcError = AiGatewayError::not_found("gone").into();
        assert_eq!(missing.code, IpcErrorCode::NotFound);
        assert_eq!(missing.detail.as_deref(), Some("not_found"));
        let conflict: IpcError = AiGatewayError::conflict("dup").into();
        assert_eq!(conflict.code, IpcErrorCode::Conflict);
        assert!(conflict.retryable);
        let forbidden: IpcError = AiGatewayError::forbidden("no").into();
        assert_eq!(forbidden.code, IpcErrorCode::Forbidden);
        let unauthorized: IpcError = AiGatewayError::unauthorized("who").into();
        assert_eq!(unauthorized.code, IpcErrorCode::Forbidden);
        assert_eq!(unauthorized.detail.as_deref(), Some("unauthorized"));
        let credential: IpcError =
            AiGatewayError::credential_unavailable("dpapi unavailable").into();
        assert_eq!(credential.code, IpcErrorCode::Unavailable);
        assert_eq!(credential.detail.as_deref(), Some("credential_unavailable"));
        let limited: IpcError = AiGatewayError::rate_limited("slow down").into();
        assert_eq!(limited.code, IpcErrorCode::Conflict);
        assert_eq!(limited.detail.as_deref(), Some("rate_limited"));
        assert!(limited.retryable);
        let storage: IpcError = AiGatewayError::storage("disk").into();
        assert_eq!(storage.code, IpcErrorCode::Storage);
        let _ = AiGatewayErrorCode::Unavailable;
    }

    #[test]
    fn ai_gateway_daily_circuit_warning_uses_activity_and_notification_pipeline() {
        let env = TestEnv::new("ai-circuit");
        insert_ai_registration(&env, "reg-ai", "task");
        let provider = env
            .app
            .create_ai_provider(AiProviderInput::new(
                "Primary",
                "https://primary.example.test/v1",
            ))
            .unwrap();
        env.app
            .create_ai_model_route(ModelRouteInput {
                alias: "fast".into(),
                enabled: true,
                targets: vec![ModelTarget {
                    provider_id: provider.id.clone(),
                    model: "gpt-4o-mini".into(),
                }],
            })
            .unwrap();
        let mut policy = ScriptAiPolicy::disabled("reg-ai");
        policy.enabled = true;
        policy.default_model = Some("fast".into());
        policy.allowed_models = vec!["fast".into()];
        policy.daily_request_limit = 1;
        env.app.save_script_ai_policy(policy).unwrap();
        let token = env
            .app
            .ai_gateway()
            .issue_run_token("reg-ai", "run-circuit")
            .unwrap()
            .token;
        let request = json!({
            "model": "fast",
            "messages": [{"role": "user", "content": "circuit test"}]
        });

        env.transport.push(Ok(ai_ok_reply("first")));
        assert_eq!(
            env.app
                .ai_gateway()
                .proxy_chat_completion(&token, request.clone())
                .status_code,
            200
        );
        let limited = env
            .app
            .ai_gateway()
            .proxy_chat_completion(&token, request.clone());
        assert_eq!(limited.status_code, 429);
        assert_eq!(limited.error_code.as_deref(), Some("daily_request_limit"));
        assert!(env.app.get_gateway_status().unwrap().circuit_broken);

        // Activity + notification centre receive the single daily warning.
        let activities = env
            .app
            .lifecycle()
            .database()
            .read_json(
                "SELECT entity_type, entity_id, kind, message, payload_json
                 FROM activities WHERE entity_type = 'notify' ORDER BY id",
                &[],
            )
            .unwrap();
        assert_eq!(activities.len(), 1);
        let payload = activities[0]["payload_json"].as_str().unwrap();
        assert!(payload.contains("AI gateway daily quota circuit broken"));
        assert!(payload.contains("\"level\":\"warning\""));
        let page = env
            .app
            .get_notifications(NotificationQuery {
                limit: Some(10),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert!(page.items[0].title.contains("AI gateway daily quota"));
        assert_eq!(page.items[0].level, crate::application::read_models::ActivitySeverity::Warning);

        // Further breaches in the same day do not spam Activity/notifications.
        let again = env
            .app
            .ai_gateway()
            .proxy_chat_completion(&token, request);
        assert_eq!(again.status_code, 429);
        let activities_after = env
            .app
            .lifecycle()
            .database()
            .read_json(
                "SELECT COUNT(*) AS n FROM activities WHERE entity_type = 'notify'",
                &[],
            )
            .unwrap();
        assert_eq!(activities_after[0]["n"], 1);
    }

    #[test]
    fn task_and_service_runs_inject_ai_token_and_revoke_on_exit() {
        let env = TestEnv::new("ai-run-inject");
        let gateway_port = free_loopback_port();
        env.app
            .update_gateway_settings(GatewaySettings {
                enabled: true,
                auto_start: false,
                port: gateway_port,
                listen_host: "127.0.0.1".into(),
            })
            .unwrap();
        let provider = env
            .app
            .create_ai_provider(AiProviderInput::new(
                "Primary",
                "https://primary.example.test/v1",
            ))
            .unwrap();
        env.app
            .create_ai_model_route(ModelRouteInput {
                alias: "fast".into(),
                enabled: true,
                targets: vec![ModelTarget {
                    provider_id: provider.id.clone(),
                    model: "gpt-4o-mini".into(),
                }],
            })
            .unwrap();
        let gateway = env.app.ai_gateway();

        // Task run: token injected into PM_AI_* env only, revoked on exit.
        let task_package = TempPackage::task("ai-task");
        let (task_registration, _task_id) =
            env.register_task(&task_package, OverlapPolicy::Skip);
        let mut task_policy = ScriptAiPolicy::disabled(&task_registration);
        task_policy.enabled = true;
        task_policy.default_model = Some("fast".into());
        task_policy.allowed_models = vec!["fast".into()];
        env.app.save_script_ai_policy(task_policy).unwrap();
        env.app.run_task(&task_registration, None, None).unwrap();
        let task_env = wait_until("task executor environment", || {
            env.executor
                .last_environment()
                .filter(|values| values.contains_key("PM_AI_TOKEN"))
        });
        assert_eq!(
            task_env["PM_AI_BASE_URL"],
            format!("http://127.0.0.1:{gateway_port}/v1")
        );
        assert_eq!(task_env["PM_AI_DEFAULT_MODEL"], "fast");
        let task_token = task_env["PM_AI_TOKEN"].clone();
        assert!(task_token.starts_with("pmai_"));
        wait_until("task run token revoked", || {
            (gateway.active_run_token_count() == 0).then_some(())
        });
        assert_eq!(
            gateway
                .authenticate_bearer(&task_token, GatewayEntryType::AiProxy)
                .unwrap_err()
                .detail
                .as_deref(),
            Some("token_revoked")
        );

        // Service run: token injected at launch and revoked on stop.
        let service_package = TempPackage::service("ai-service");
        let service_registration =
            env.register_service(&service_package, ServicePolicy::default());
        let mut service_policy = ScriptAiPolicy::disabled(&service_registration);
        service_policy.enabled = true;
        service_policy.default_model = Some("fast".into());
        service_policy.allowed_models = vec!["fast".into()];
        env.app.save_script_ai_policy(service_policy).unwrap();
        env.app.start_service(&service_registration).unwrap();
        let service_env = wait_until("service launch environment", || {
            env.factory
                .latest_environment()
                .filter(|values| values.contains_key("PM_AI_TOKEN"))
        });
        assert_eq!(
            service_env["PM_AI_BASE_URL"],
            format!("http://127.0.0.1:{gateway_port}/v1")
        );
        assert_eq!(service_env["PM_AI_DEFAULT_MODEL"], "fast");
        let service_token = service_env["PM_AI_TOKEN"].clone();
        assert!(service_token.starts_with("pmai_"));
        gateway
            .authenticate_bearer(&service_token, GatewayEntryType::AiProxy)
            .unwrap();
        env.app.stop_service(&service_registration).unwrap();
        wait_until("service run token revoked", || {
            (gateway.active_run_token_count() == 0).then_some(())
        });
        assert_eq!(
            gateway
                .authenticate_bearer(&service_token, GatewayEntryType::AiProxy)
                .unwrap_err()
                .detail
                .as_deref(),
            Some("token_revoked")
        );
    }

    #[test]
    fn plugin_commands_round_trip_and_map_errors() {
        let env = TestEnv::new("plugin-commands");
        let plugin_pkg = TempPackage::with_manifest(
            "plugin",
            json!({
                "manifestVersion": 2,
                "protocolVersion": "1.2",
                "id": "pm.test.commands.plugin",
                "name": "Commands Plugin",
                "version": "1.0.0",
                "kind": "plugin",
                "permissions": ["actions", "storage", "notify"],
                "storageVersion": 1,
                "actions": [{
                    "id": "act",
                    "label": "Act",
                    "executable": "./run.exe",
                    "args": ["--fixture"],
                    "workingDirectory": "."
                }],
                "contributions": {
                    "sidebarPages": [{
                        "id": "main",
                        "title": "Main",
                        "renderer": "declarative",
                        "actionId": "act"
                    }],
                    "dashboardWidgets": [{
                        "id": "stats",
                        "title": "Stats",
                        "size": "sm",
                        "renderer": "declarative",
                        "actionId": "act"
                    }],
                    "detailTabs": [{
                        "id": "tab",
                        "title": "Tab",
                        "renderer": "declarative",
                        "actionId": "act",
                        "target": {"kinds": ["task"]}
                    }]
                }
            }),
        );
        let registered = env
            .app
            .register_package(RegisterPackageRequest {
                directory: plugin_pkg.root.to_string_lossy().into_owned(),
                display_name: Some("Commands Plugin".to_string()),
                trust_confirmed: true,
                task_policy: None,
                service_policy: None,
            })
            .unwrap();
        assert_eq!(registered.kind, "plugin");
        assert_eq!(registered.kv_version, 1);
        let registration_id = registered.registration_id.clone();

        let detail = env
            .app
            .get_plugin_package_detail(&registration_id)
            .unwrap();
        assert_eq!(detail.declared_permissions, vec!["actions", "storage", "notify"]);
        assert_eq!(detail.permissions, vec!["actions", "storage", "notify"]);
        assert_eq!(detail.contributions.sidebar_pages.len(), 1);
        assert_eq!(detail.themes.len(), 0);
        assert_eq!(detail.effective_action_concurrency_limit, 4);
        assert_eq!(detail.authorized_targets.len(), 1);

        let toggled = env
            .app
            .set_plugin_slot_enabled(&registration_id, PluginSlotKind::SidebarPages, "main", false)
            .unwrap();
        assert!(!toggled.enabled_slots.is_enabled(PluginSlotKind::SidebarPages, "main"));
        let invalid_slot = env
            .app
            .set_plugin_slot_enabled(&registration_id, PluginSlotKind::SidebarPages, "missing", true)
            .unwrap_err();
        assert_eq!(invalid_slot.code, IpcErrorCode::Validation);
        assert_eq!(invalid_slot.detail.as_deref(), Some("invalid_slot"));

        let reordered = env
            .app
            .set_plugin_widget_order(&registration_id, vec!["stats".to_string()])
            .unwrap();
        assert_eq!(reordered.widget_order, vec!["stats"]);
        assert_eq!(
            env.app
                .set_plugin_widget_order(&registration_id, vec!["missing".to_string()])
                .unwrap_err()
                .detail
                .as_deref(),
            Some("invalid_widget_order")
        );

        let denied_permission = env
            .app
            .set_plugin_permissions(&registration_id, vec!["unknown".to_string()], false)
            .unwrap_err();
        assert_eq!(denied_permission.code, IpcErrorCode::Validation);
        assert_eq!(denied_permission.detail.as_deref(), Some("invalid_argument"));
        // Revoking declared permissions is immediate.
        env.app
            .set_plugin_permissions(&registration_id, vec!["actions".to_string(), "storage".to_string()], false)
            .unwrap();
        let reconfirm = env
            .app
            .set_plugin_permissions(
                &registration_id,
                vec!["actions".to_string(), "storage".to_string(), "notify".to_string()],
                false,
            )
            .unwrap_err();
        assert_eq!(reconfirm.code, IpcErrorCode::Conflict);
        assert_eq!(
            reconfirm.detail.as_deref(),
            Some("authorization_confirmation_required")
        );
        assert_eq!(
            reconfirm.data.as_deref().unwrap()["addedPermissions"],
            json!(["notify"])
        );

        let dev_bad = env
            .app
            .set_plugin_dev_ui_url(&registration_id, Some("http://127.0.0.1:17890".to_string()))
            .unwrap_err();
        assert_eq!(dev_bad.code, IpcErrorCode::Validation);
        assert_eq!(dev_bad.detail.as_deref(), Some("invalid_dev_ui_url"));
        let dev_ok = env
            .app
            .set_plugin_dev_ui_url(&registration_id, Some("http://127.0.0.1:5173".to_string()))
            .unwrap();
        assert_eq!(dev_ok.dev_ui_url.as_deref(), Some("http://127.0.0.1:5173"));

        let concurrency_bad = env
            .app
            .set_plugin_action_concurrency(&registration_id, Some(0))
            .unwrap_err();
        assert_eq!(concurrency_bad.code, IpcErrorCode::Validation);
        let concurrency = env
            .app
            .set_plugin_action_concurrency(&registration_id, Some(2))
            .unwrap();
        assert_eq!(concurrency.effective_action_concurrency_limit, 2);

        let catalog = env.app.get_plugin_theme_catalog().unwrap();
        assert!(catalog.themes.iter().any(|t| t.id == "cyberpunk-2077"));
        assert!(catalog.themes.iter().any(|t| t.id == "notion-linear"));

        // Detail contributions only appear for matching authorized targets.
        let task_pkg = TempPackage::task("plugin-target");
        let (task_id, _) = env.register_task(&task_pkg, OverlapPolicy::Skip);
        let contributions = env.app.get_plugin_contributions(&task_id).unwrap();
        assert_eq!(contributions.tabs.len(), 1);
        assert_eq!(contributions.tabs[0].plugin_registration_id, registration_id);
        let emptied = env
            .app
            .set_plugin_authorized_targets(&registration_id, Vec::new())
            .unwrap();
        assert!(emptied.authorized_targets.is_empty());
        assert!(env.app.get_plugin_contributions(&task_id).unwrap().tabs.is_empty());

        // KV usage/clear commands work without the bridge.
        let db = env.lifecycle.database();
        PluginKvStore::new(&db)
            .set(&registration_id, "count", &json!(1))
            .unwrap();
        assert_eq!(
            env.app.get_plugin_kv_usage(&registration_id).unwrap().entries,
            1
        );
        assert_eq!(env.app.clear_plugin_kv(&registration_id).unwrap(), 1);
        assert_eq!(
            env.app.get_plugin_kv_usage(&registration_id).unwrap().entries,
            0
        );

        // Active action run blocks both archive and hot reload with stable codes.
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO plugin_action_runs
                     (id, registration_id, action_id, slot, package_generation, state,
                      timed_out, cancelled, started_at)
                 VALUES ('run-active', ?1, 'act', 'sidebarPage:main', 1, 'running', 0, 0,
                         '2026-01-01T00:00:00.000Z')",
                params![registration_id],
            )?;
            Ok(())
        })
        .unwrap();
        let archive_err = env
            .app
            .archive_registration(&registration_id, true)
            .unwrap_err();
        assert_eq!(archive_err.code, IpcErrorCode::Conflict);
        assert_eq!(archive_err.detail.as_deref(), Some("active_runs"));
        let reload_err = env
            .app
            .reload_plugin(PluginReloadRequest {
                registration_id: registration_id.clone(),
                trust_confirmed: true,
                approve_authorization_changes: true,
                clear_kv_on_downgrade: false,
            })
            .unwrap_err();
        assert_eq!(reload_err.code, IpcErrorCode::Conflict);
        assert_eq!(reload_err.detail.as_deref(), Some("active_runs"));

        db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE plugin_action_runs SET state = 'succeeded' WHERE id = 'run-active'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        let reloaded = env
            .app
            .reload_plugin(PluginReloadRequest {
                registration_id: registration_id.clone(),
                trust_confirmed: true,
                approve_authorization_changes: true,
                clear_kv_on_downgrade: false,
            })
            .unwrap();
        // Nothing changed on disk, so the reload is a clean no-op.
        assert!(!reloaded.reloaded);
        let archived = env
            .app
            .archive_registration(&registration_id, true)
            .unwrap();
        assert!(archived.clear_kv);
        assert_eq!(
            env.app
                .get_plugin_package_detail(&registration_id)
                .unwrap_err()
                .detail
                .as_deref(),
            Some("registration_archived")
        );
        let runs = env
            .app
            .list_plugin_action_runs(&registration_id, None)
            .unwrap_err();
        assert_eq!(runs.detail.as_deref(), Some("registration_archived"));
    }

    struct MediaPluginFixture {
        env: TestEnv,
        _plugin_pkg: TempPackage,
        _media_root: TempRoot,
        registration_id: String,
        media_root: String,
        file: PathBuf,
    }

    fn media_plugin_fixture(label: &str) -> MediaPluginFixture {
        let env = TestEnv::new(label);
        let media_root = TempRoot::new(label);
        let root_dir = media_root.path.join("media");
        fs::create_dir_all(&root_dir).unwrap();
        let file = root_dir.join("pic.png");
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13];
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(b"media");
        fs::write(&file, png).unwrap();
        let plugin_pkg = TempPackage::with_manifest(
            label,
            json!({
                "manifestVersion": 2,
                "protocolVersion": "1.2",
                "id": format!("pm.test.commands.{label}"),
                "name": "Media Plugin",
                "version": "1.0.0",
                "kind": "plugin",
                "permissions": ["actions", "storage", "notify", "media.read"],
                "storageVersion": 1,
                "actions": [{
                    "id": "act",
                    "label": "Act",
                    "executable": "./run.exe",
                    "args": ["--fixture"],
                    "workingDirectory": "."
                }],
                "contributions": {
                    "sidebarPages": [{
                        "id": "main",
                        "title": "Main",
                        "renderer": "declarative",
                        "actionId": "act"
                    }]
                }
            }),
        );
        let registered = env
            .app
            .register_package(RegisterPackageRequest {
                directory: plugin_pkg.root.to_string_lossy().into_owned(),
                display_name: Some("Media Plugin".to_string()),
                trust_confirmed: true,
                task_policy: None,
                service_policy: None,
            })
            .unwrap();
        let media_root_path = root_dir.to_string_lossy().into_owned();
        env.app
            .set_plugin_media_roots(&registered.registration_id, vec![media_root_path.clone()])
            .unwrap();
        MediaPluginFixture {
            env,
            _plugin_pkg: plugin_pkg,
            _media_root: media_root,
            registration_id: registered.registration_id,
            media_root: media_root_path,
            file,
        }
    }

    impl MediaPluginFixture {
        fn issue_token(&self) -> String {
            let resolution = self
                .env
                .app
                .resolve_plugin_media(
                    &self.registration_id,
                    &self.file.to_string_lossy(),
                )
                .unwrap();
            resolution.url.rsplit('/').next().unwrap().to_string()
        }

        fn media_status(&self, token: &str) -> tauri::http::StatusCode {
            let request = tauri::http::Request::builder()
                .method("GET")
                .uri(format!(
                    "http://{}/{token}",
                    crate::interfaces::tauri::media_protocol::PM_MEDIA_HOST
                ))
                .body(Vec::new())
                .unwrap();
            self.env.app.media_protocol().handle_media(&request).status()
        }

        fn token_alive(&self, token: &str) -> bool {
            self.env
                .app
                .media_protocol()
                .tokens()
                .lookup(token, &self.registration_id)
                .is_ok()
        }
    }

    #[test]
    fn plugin_media_tokens_revoked_on_roots_permissions_reload_and_archive() {
        let fx = media_plugin_fixture("plugin-media-revoke");

        // Control: the token resolves and serves while nothing changed.
        let token = fx.issue_token();
        assert_eq!(fx.media_status(&token), tauri::http::StatusCode::OK);

        // Re-setting media roots must revoke previously issued tokens even
        // when the resulting root set is identical.
        fx.env
            .app
            .set_plugin_media_roots(&fx.registration_id, vec![fx.media_root.clone()])
            .unwrap();
        assert!(!fx.token_alive(&token));
        assert_eq!(fx.media_status(&token), tauri::http::StatusCode::FORBIDDEN);

        // Revoking an unrelated declared permission must revoke tokens while
        // media.read itself remains granted.
        let token = fx.issue_token();
        assert_eq!(fx.media_status(&token), tauri::http::StatusCode::OK);
        fx.env
            .app
            .set_plugin_permissions(
                &fx.registration_id,
                vec![
                    "actions".to_string(),
                    "storage".to_string(),
                    "media.read".to_string(),
                ],
                false,
            )
            .unwrap();
        assert!(!fx.token_alive(&token));
        assert_eq!(fx.media_status(&token), tauri::http::StatusCode::FORBIDDEN);

        // Hot reload invalidates tokens issued for the previous generation.
        let token = fx.issue_token();
        assert_eq!(fx.media_status(&token), tauri::http::StatusCode::OK);
        fx.env
            .app
            .reload_plugin(PluginReloadRequest {
                registration_id: fx.registration_id.clone(),
                trust_confirmed: true,
                approve_authorization_changes: true,
                clear_kv_on_downgrade: false,
            })
            .unwrap();
        assert!(!fx.token_alive(&token));
        assert_eq!(fx.media_status(&token), tauri::http::StatusCode::FORBIDDEN);

        // Archiving removes issued tokens from the in-memory store.
        let token = fx.issue_token();
        assert_eq!(fx.media_status(&token), tauri::http::StatusCode::OK);
        fx.env
            .app
            .archive_registration(&fx.registration_id, false)
            .unwrap();
        assert!(!fx.token_alive(&token));
        assert_eq!(fx.media_status(&token), tauri::http::StatusCode::FORBIDDEN);
    }

    #[test]
    fn lifecycle_shutdown_revokes_all_media_tokens() {
        let fx = media_plugin_fixture("plugin-media-shutdown");
        let token = fx.issue_token();
        assert_eq!(fx.media_status(&token), tauri::http::StatusCode::OK);
        fx.env.lifecycle.shutdown().unwrap();
        assert!(!fx.token_alive(&token));
        assert_eq!(fx.media_status(&token), tauri::http::StatusCode::FORBIDDEN);
    }

    fn bridge_plugin_fixture(
        env: &TestEnv,
        label: &str,
        permissions: &[&str],
    ) -> (TempPackage, String) {
        let mut manifest_permissions = vec!["actions"];
        manifest_permissions.extend_from_slice(permissions);
        let mut manifest = json!({
            "manifestVersion": 2,
            "protocolVersion": "1.2",
            "id": format!("pm.test.commands.{label}"),
            "name": "Bridge Plugin",
            "version": "1.0.0",
            "kind": "plugin",
            "permissions": manifest_permissions,
            "actions": [{
                "id": "act",
                "label": "Act",
                "executable": "./run.exe",
                "args": ["--fixture"],
                "workingDirectory": "."
            }],
            "contributions": {
                "sidebarPages": [{
                    "id": "main",
                    "title": "Main",
                    "renderer": "declarative",
                    "actionId": "act"
                }]
            }
        });
        if permissions.contains(&"storage") {
            manifest["storageVersion"] = json!(1);
        }
        let pkg = TempPackage::with_manifest(label, manifest);
        let registered = env
            .app
            .register_package(RegisterPackageRequest {
                directory: pkg.root.to_string_lossy().into_owned(),
                display_name: Some("Bridge Plugin".to_string()),
                trust_confirmed: true,
                task_policy: None,
                service_policy: None,
            })
            .unwrap();
        (pkg, registered.registration_id)
    }

    #[test]
    fn plugin_kv_commands_enforce_permissions_quota_and_round_trip() {
        let env = TestEnv::new("plugin-kv-commands");
        let (_pkg, registration_id) = bridge_plugin_fixture(&env, "kv", &["storage"]);

        assert_eq!(env.app.get_plugin_kv(&registration_id, "missing").unwrap(), None);
        assert!(env.app.list_plugin_kv_keys(&registration_id).unwrap().is_empty());

        env.app
            .set_plugin_kv(&registration_id, "lastQuery", json!({"q": "灯塔"}))
            .unwrap();
        assert_eq!(
            env.app.get_plugin_kv(&registration_id, "lastQuery").unwrap(),
            Some(json!({"q": "灯塔"}))
        );
        env.app.set_plugin_kv(&registration_id, "count", json!(3)).unwrap();
        assert_eq!(
            env.app.list_plugin_kv_keys(&registration_id).unwrap(),
            vec!["count".to_string(), "lastQuery".to_string()]
        );
        env.app.set_plugin_kv(&registration_id, "count", json!(4)).unwrap();
        assert_eq!(
            env.app.get_plugin_kv(&registration_id, "count").unwrap(),
            Some(json!(4))
        );
        // Deleting a missing key is idempotent.
        env.app.delete_plugin_kv(&registration_id, "count").unwrap();
        env.app.delete_plugin_kv(&registration_id, "count").unwrap();
        assert_eq!(env.app.get_plugin_kv(&registration_id, "count").unwrap(), None);

        // Invalid keys map to validation/invalid_argument.
        let empty_key = env.app.get_plugin_kv(&registration_id, "").unwrap_err();
        assert_eq!(empty_key.code, IpcErrorCode::Validation);
        assert_eq!(empty_key.detail.as_deref(), Some("invalid_argument"));
        let long_key = "k".repeat(129);
        assert_eq!(
            env.app
                .set_plugin_kv(&registration_id, &long_key, json!(1))
                .unwrap_err()
                .code,
            IpcErrorCode::Validation
        );

        // Quota is enforced through PluginKvStore without loosening the 10 MiB cap.
        let huge = "x".repeat(crate::application::plugin_kv::MAX_KV_TOTAL_BYTES as usize);
        let quota = env
            .app
            .set_plugin_kv(&registration_id, "huge", json!(huge))
            .unwrap_err();
        assert_eq!(quota.code, IpcErrorCode::QuotaExceeded);
        assert_eq!(quota.detail.as_deref(), Some("quota_exceeded"));
        assert_eq!(env.app.get_plugin_kv(&registration_id, "huge").unwrap(), None);

        // Revoking storage blocks every KV command immediately and keeps rows.
        env.app
            .set_plugin_permissions(&registration_id, Vec::new(), false)
            .unwrap();
        let denied_get = env.app.get_plugin_kv(&registration_id, "lastQuery").unwrap_err();
        assert_eq!(denied_get.code, IpcErrorCode::Forbidden);
        assert_eq!(denied_get.detail.as_deref(), Some("forbidden"));
        let denied_set = env
            .app
            .set_plugin_kv(&registration_id, "x", json!(1))
            .unwrap_err();
        assert_eq!(denied_set.code, IpcErrorCode::Forbidden);
        let denied_delete = env.app.delete_plugin_kv(&registration_id, "lastQuery").unwrap_err();
        assert_eq!(denied_delete.code, IpcErrorCode::Forbidden);
        let denied_list = env.app.list_plugin_kv_keys(&registration_id).unwrap_err();
        assert_eq!(denied_list.code, IpcErrorCode::Forbidden);
        // Re-granting exposes the retained value again.
        env.app
            .set_plugin_permissions(&registration_id, vec!["storage".to_string()], true)
            .unwrap();
        assert_eq!(
            env.app.get_plugin_kv(&registration_id, "lastQuery").unwrap(),
            Some(json!({"q": "灯塔"}))
        );

        // Missing and archived registrations map to stable codes.
        let missing = env.app.get_plugin_kv("missing-reg", "k").unwrap_err();
        assert_eq!(missing.code, IpcErrorCode::NotFound);
        assert_eq!(missing.detail.as_deref(), Some("registration_not_found"));
        env.app
            .archive_registration(&registration_id, false)
            .unwrap();
        let archived = env.app.get_plugin_kv(&registration_id, "lastQuery").unwrap_err();
        assert_eq!(archived.code, IpcErrorCode::Conflict);
        assert_eq!(archived.detail.as_deref(), Some("registration_archived"));
    }

    #[test]
    fn send_plugin_notification_enforces_permission_validation_routing_and_rate_limit() {
        use chrono::Timelike;

        let env = TestEnv::new("plugin-notify");
        let (_pkg, registration_id) = bridge_plugin_fixture(&env, "notify", &["notify"]);
        let activity_count = || -> i64 {
            env.app
                .lifecycle()
                .database()
                .read_json(
                    "SELECT COUNT(*) AS n FROM activities WHERE entity_type = 'notify'",
                    &[],
                )
                .unwrap()[0]["n"]
                .as_i64()
                .unwrap()
        };
        let payload = |level: &str, title: &str, message: &str| PluginNotificationPayload {
            level: level.to_string(),
            title: title.to_string(),
            message: message.to_string(),
        };

        // Payload validation (level, title 1..=120, message 1..=1000).
        for bad in [
            payload("debug", "标题", "正文"),
            payload("info", "   ", "正文"),
            payload("info", &"标".repeat(121), "正文"),
            payload("warning", "标题", "  "),
            payload("error", "标题", &"文".repeat(1001)),
        ] {
            let error = env
                .app
                .send_plugin_notification(&registration_id, bad)
                .unwrap_err();
            assert_eq!(error.code, IpcErrorCode::Validation);
            assert_eq!(error.detail.as_deref(), Some("invalid_argument"));
        }
        assert_eq!(activity_count(), 0);

        // Explicit `notify` permission is required (PMSP §27.3 / doc/03 §27.3).
        env.app
            .set_plugin_permissions(&registration_id, Vec::new(), false)
            .unwrap();
        let denied = env
            .app
            .send_plugin_notification(
                &registration_id,
                payload("info", "标题", "正文"),
            )
            .unwrap_err();
        assert_eq!(denied.code, IpcErrorCode::Forbidden);
        assert_eq!(denied.detail.as_deref(), Some("forbidden"));
        assert_eq!(activity_count(), 0);
        env.app
            .set_plugin_permissions(&registration_id, vec!["notify".to_string()], true)
            .unwrap();

        // Success registers the plugin registration as the notification source.
        env.app
            .send_plugin_notification(
                &registration_id,
                payload("warning", "备份完成", "1250 个文件已备份"),
            )
            .unwrap();
        assert_eq!(activity_count(), 1);
        let activity_rows = env
            .app
            .lifecycle()
            .database()
            .read_json(
                "SELECT entity_id, message, payload_json FROM activities
                 WHERE entity_type = 'notify' ORDER BY id",
                &[],
            )
            .unwrap();
        assert_eq!(activity_rows[0]["entity_id"], json!(registration_id));
        assert_eq!(activity_rows[0]["message"], json!("备份完成"));
        let stored: Value =
            serde_json::from_str(activity_rows[0]["payload_json"].as_str().unwrap()).unwrap();
        assert_eq!(stored["source"], json!(format!("registration:{registration_id}")));
        assert_eq!(stored["level"], json!("warning"));
        assert_eq!(stored["title"], json!("备份完成"));
        assert_eq!(stored["message"], json!("1250 个文件已备份"));
        assert_eq!(stored["entityType"], json!("activity"));
        assert_eq!(stored["route"], json!("/activity"));
        assert_eq!(stored["activation"]["entityType"], json!("activity"));
        assert_eq!(stored["activation"]["entityId"], json!(registration_id));

        // Route matching + quiet hours suppress external delivery but keep Activity.
        let channel = env
            .app
            .create_notification_channel(NotificationChannelInput::webhook(
                "Plugin webhook",
                "https://hooks.example.test/plugin",
            ))
            .unwrap();
        env.app
            .create_notification_route(NotificationRouteInput {
                name: "Plugin source".to_string(),
                enabled: true,
                sort_order: 1,
                source_scope: RouteSourceScope::Registrations,
                source_registration_ids: vec![registration_id.clone()],
                min_level: NotificationLevel::Info,
                target_channel_ids: vec![channel.id.clone()],
            })
            .unwrap();
        let local = t0().with_timezone(&chrono::Local);
        let hour = local.hour();
        env.app
            .update_quiet_hours(QuietHours {
                enabled: true,
                start: format!("{:02}:00", (hour + 23) % 24),
                end: format!("{:02}:00", (hour + 1) % 24),
                allow_error: false,
            })
            .unwrap();
        env.app
            .send_plugin_notification(
                &registration_id,
                payload("info", "静音通知", "免打扰期间仍写 Activity"),
            )
            .unwrap();
        assert_eq!(activity_count(), 2);
        std::thread::sleep(StdDuration::from_millis(60));
        assert_eq!(env.transport.calls().len(), 0, "quiet hours suppress delivery");
        let deliveries = env
            .app
            .get_notification_deliveries(DeliveryQuery {
                channel_id: Some(channel.id.clone()),
                ..DeliveryQuery::default()
            })
            .unwrap();
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0].status, DeliveryStatus::SuppressedQuietHours);

        // Source-level limit is 5 per 60 seconds per registration: the two
        // earlier sends already consumed two slots, so only three of the next
        // five reach the route, while every event stays in Activity.
        env.app
            .update_quiet_hours(QuietHours {
                enabled: false,
                ..QuietHours::default()
            })
            .unwrap();
        for index in 0..5 {
            env.app
                .send_plugin_notification(
                    &registration_id,
                    payload("info", &format!("note-{index}"), "rate limit"),
                )
                .unwrap();
        }
        assert_eq!(activity_count(), 7);
        wait_until("three routed notifications", || {
            (env.transport.calls().len() >= 3).then_some(())
        });
        std::thread::sleep(StdDuration::from_millis(80));
        assert_eq!(
            env.transport.calls().len(),
            3,
            "source-level bucket suppresses the 6th and 7th sends"
        );

        // Unknown registration never publishes.
        let missing = env
            .app
            .send_plugin_notification("missing-reg", payload("info", "标题", "正文"))
            .unwrap_err();
        assert_eq!(missing.code, IpcErrorCode::NotFound);
        assert_eq!(missing.detail.as_deref(), Some("registration_not_found"));
    }

    #[test]
    fn plugin_host_bridge_validates_urls_and_reveal_paths() {
        let env = TestEnv::new("plugin-host");
        let (plugin_pkg, registration_id) = bridge_plugin_fixture(&env, "host", &["host.open"]);

        // -- host.openExternalUrl: only http:// and https:// --
        assert_eq!(
            env.app
                .validate_plugin_open_url(&registration_id, "https://example.com/docs?q=1")
                .unwrap(),
            "https://example.com/docs?q=1"
        );
        assert_eq!(
            env.app
                .validate_plugin_open_url(&registration_id, "http://example.com")
                .unwrap(),
            "http://example.com/"
        );
        let too_long = format!("https://example.com/{}", "a".repeat(2048));
        for bad in [
            "javascript:alert(1)",
            "file:///C:/secret.txt",
            "ftp://example.com/x",
            "",
            "https://",
            "example.com/path",
            "https://example.com/a b",
            " https://example.com",
            "https://example.com/\n",
            too_long.as_str(),
        ] {
            let error = env
                .app
                .validate_plugin_open_url(&registration_id, bad)
                .unwrap_err();
            assert_eq!(error.code, IpcErrorCode::Validation, "url={bad}");
            assert_eq!(error.detail.as_deref(), Some("invalid_argument"));
        }
        env.app
            .set_plugin_permissions(&registration_id, Vec::new(), false)
            .unwrap();
        let denied = env
            .app
            .validate_plugin_open_url(&registration_id, "https://example.com")
            .unwrap_err();
        assert_eq!(denied.code, IpcErrorCode::Forbidden);
        assert_eq!(denied.detail.as_deref(), Some("forbidden"));
        env.app
            .set_plugin_permissions(&registration_id, vec!["host.open".to_string()], true)
            .unwrap();

        // -- host.revealPath: package root, allowedMediaRoots, own artifact only --
        let allowed_root = TempRoot::new("host-reveal-allowed");
        let allowed_dir = allowed_root.path.join("media");
        fs::create_dir_all(&allowed_dir).unwrap();
        let allowed_file = allowed_dir.join("pic.png");
        fs::write(&allowed_file, b"png").unwrap();
        let outside_root = TempRoot::new("host-reveal-outside");
        let outside_file = outside_root.path.join("secret.txt");
        fs::write(&outside_file, b"secret").unwrap();
        env.app
            .set_plugin_media_roots(
                &registration_id,
                vec![allowed_dir.to_string_lossy().into_owned()],
            )
            .unwrap();

        let package_file = plugin_pkg.root.join("run.exe");
        assert_eq!(
            env.app
                .validate_plugin_reveal_path(&registration_id, &package_file.to_string_lossy())
                .unwrap(),
            fs::canonicalize(&package_file).unwrap()
        );
        assert_eq!(
            env.app
                .validate_plugin_reveal_path(&registration_id, &allowed_file.to_string_lossy())
                .unwrap(),
            fs::canonicalize(&allowed_file).unwrap()
        );
        let outside_err = env
            .app
            .validate_plugin_reveal_path(&registration_id, &outside_file.to_string_lossy())
            .unwrap_err();
        assert_eq!(outside_err.code, IpcErrorCode::Forbidden);
        assert_eq!(outside_err.detail.as_deref(), Some("forbidden"));

        let missing_inside = allowed_dir.join("missing.png");
        let missing = env
            .app
            .validate_plugin_reveal_path(&registration_id, &missing_inside.to_string_lossy())
            .unwrap_err();
        assert_eq!(missing.code, IpcErrorCode::NotFound);
        assert_eq!(missing.detail.as_deref(), Some("not_found"));
        let missing_outside = outside_root.path.join("missing.txt");
        let missing_outside_err = env
            .app
            .validate_plugin_reveal_path(&registration_id, &missing_outside.to_string_lossy())
            .unwrap_err();
        assert_eq!(missing_outside_err.code, IpcErrorCode::Forbidden);

        for bad in [
            "relative\\path.txt".to_string(),
            "\\\\server\\share\\a.txt".to_string(),
            "\\\\?\\C:\\Windows\\win.ini".to_string(),
            "".to_string(),
        ] {
            let error = env
                .app
                .validate_plugin_reveal_path(&registration_id, &bad)
                .unwrap_err();
            assert_eq!(error.code, IpcErrorCode::Validation, "path={bad}");
            assert_eq!(error.detail.as_deref(), Some("invalid_argument"));
        }

        // Own-run artifact outside allowed roots is revealable; another
        // registration's artifact path is not.
        let task_pkg = TempPackage::task("host-reveal-target");
        let (task_registration_id, task_definition_id) =
            env.register_task(&task_pkg, OverlapPolicy::Skip);
        let other_root = TempRoot::new("host-reveal-other");
        let other_artifact_file = other_root.path.join("other.txt");
        fs::write(&other_artifact_file, b"other").unwrap();
        let ts = "2026-01-01T00:00:00.000Z";
        let db = env.lifecycle.database();
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO task_requests
                     (id, registration_id, trigger_type, principal_type, principal_id,
                      package_generation, inputs_digest, outcome, status, created_at, updated_at)
                 VALUES ('req-host-art', ?1, 'plugin', 'plugin', ?2, 0, '{}', 'started',
                         'started', ?3, ?3)",
                params![task_registration_id, registration_id, ts],
            )?;
            tx.execute(
                "INSERT INTO executions
                     (id, task_id, request_id, state, attempt_count, started_at, finished_at,
                      created_at, updated_at)
                 VALUES ('exec-host-art', ?1, 'req-host-art', 'succeeded', 1, ?2, ?2, ?2, ?2)",
                params![task_definition_id, ts],
            )?;
            tx.execute(
                "INSERT INTO artifacts
                     (id, execution_id, run_id, kind, path, label, available, truncated, created_at)
                 VALUES ('art-own', 'exec-host-art', NULL, 'file', ?1, 'Output', 1, 0, ?2)",
                params![outside_file.to_string_lossy(), ts],
            )?;
            tx.execute(
                "INSERT INTO task_requests
                     (id, registration_id, trigger_type, principal_type, principal_id,
                      package_generation, inputs_digest, outcome, status, created_at, updated_at)
                 VALUES ('req-host-other', ?1, 'plugin', 'plugin', 'other-plugin', 0, '{}',
                         'started', 'started', ?2, ?2)",
                params![task_registration_id, ts],
            )?;
            tx.execute(
                "INSERT INTO executions
                     (id, task_id, request_id, state, attempt_count, started_at, finished_at,
                      created_at, updated_at)
                 VALUES ('exec-host-other', ?1, 'req-host-other', 'succeeded', 1, ?2, ?2, ?2, ?2)",
                params![task_definition_id, ts],
            )?;
            tx.execute(
                "INSERT INTO artifacts
                     (id, execution_id, run_id, kind, path, label, available, truncated, created_at)
                 VALUES ('art-other', 'exec-host-other', NULL, 'file', ?1, 'Output', 1, 0, ?2)",
                params![other_artifact_file.to_string_lossy(), ts],
            )?;
            Ok(())
        })
        .unwrap();
        assert_eq!(
            env.app
                .validate_plugin_reveal_path(&registration_id, &outside_file.to_string_lossy())
                .unwrap(),
            fs::canonicalize(&outside_file).unwrap()
        );
        let foreign = env
            .app
            .validate_plugin_reveal_path(
                &registration_id,
                &other_artifact_file.to_string_lossy(),
            )
            .unwrap_err();
        assert_eq!(foreign.code, IpcErrorCode::Forbidden);
        assert_eq!(foreign.detail.as_deref(), Some("forbidden"));
    }

    fn enable_plugin_ai_gateway(env: &TestEnv) {
        env.lifecycle
            .ai_gateway()
            .update_gateway_settings(GatewaySettings {
                enabled: true,
                auto_start: false,
                port: 17890,
                listen_host: "127.0.0.1".into(),
            })
            .unwrap();
    }

    fn seed_plugin_ai_route(env: &TestEnv, alias: &str, enabled: bool) {
        let provider = env
            .app
            .create_ai_provider(AiProviderInput::new(
                "Primary",
                "https://primary.example.test/v1",
            ))
            .unwrap();
        env.app
            .create_ai_model_route(ModelRouteInput {
                alias: alias.to_string(),
                enabled,
                targets: vec![ModelTarget {
                    provider_id: provider.id,
                    model: "gpt-4o-mini".into(),
                }],
            })
            .unwrap();
    }

    fn enabled_plugin_ai_policy(registration_id: &str) -> ScriptAiPolicy {
        let mut policy = ScriptAiPolicy::disabled(registration_id);
        policy.enabled = true;
        policy.default_model = Some("fast".into());
        policy.allowed_models = vec!["fast".into(), "slow".into()];
        policy.max_concurrent_streams = 4;
        policy.rpm_limit = 0;
        policy.daily_request_limit = 0;
        policy.daily_token_limit = 0;
        policy.max_tokens_per_request = 128;
        policy
    }

    #[test]
    fn plugin_ai_bridge_enforces_permission_gateway_policy_models_and_quota() {
        let env = TestEnv::new("plugin-ai-policy");
        let (_no_perm_pkg, no_permission) =
            bridge_plugin_fixture(&env, "ai-no-perm", &["storage"]);
        let denied = env.app.plugin_ai_models(&no_permission).unwrap_err();
        assert_eq!(denied.code, IpcErrorCode::Forbidden);
        assert_eq!(denied.detail.as_deref(), Some("forbidden"));
        let denied_chat = env
            .app
            .plugin_ai_chat(
                &no_permission,
                json!({"model": "fast", "messages": [{"role": "user", "content": "hi"}]}),
            )
            .unwrap_err();
        assert_eq!(denied_chat.code, IpcErrorCode::Forbidden);

        let (_pkg, registration_id) = bridge_plugin_fixture(&env, "ai-policy", &["ai.gateway"]);
        // Gateway disabled -> unavailable/gateway_unavailable.
        let disabled_gateway = env.app.plugin_ai_models(&registration_id).unwrap_err();
        assert_eq!(disabled_gateway.code, IpcErrorCode::Unavailable);
        assert_eq!(disabled_gateway.detail.as_deref(), Some("gateway_unavailable"));
        let disabled_chat = env
            .app
            .plugin_ai_chat_stream(
                &registration_id,
                json!({"model": "fast", "messages": [{"role": "user", "content": "hi"}]}),
            )
            .unwrap_err();
        assert_eq!(disabled_chat.code, IpcErrorCode::Unavailable);

        enable_plugin_ai_gateway(&env);
        // No policy / disabled policy -> forbidden.
        let no_policy = env.app.plugin_ai_models(&registration_id).unwrap_err();
        assert_eq!(no_policy.code, IpcErrorCode::Forbidden);
        let mut disabled_policy = ScriptAiPolicy::disabled(&registration_id);
        disabled_policy.enabled = false;
        disabled_policy.allowed_models = vec!["fast".into()];
        env.app.save_script_ai_policy(disabled_policy).unwrap();
        let disabled_policy_err = env
            .app
            .plugin_ai_chat(
                &registration_id,
                json!({"model": "fast", "messages": [{"role": "user", "content": "hi"}]}),
            )
            .unwrap_err();
        assert_eq!(disabled_policy_err.code, IpcErrorCode::Forbidden);

        seed_plugin_ai_route(&env, "fast", true);
        seed_plugin_ai_route(&env, "slow", false);
        env.app
            .save_script_ai_policy(enabled_plugin_ai_policy(&registration_id))
            .unwrap();
        let models = env.app.plugin_ai_models(&registration_id).unwrap();
        assert_eq!(models.default_model.as_deref(), Some("fast"));
        assert_eq!(
            models.models.iter().map(|m| m.alias.as_str()).collect::<Vec<_>>(),
            vec!["fast"]
        );

        // Default model resolution and request validation.
        let mut no_default = enabled_plugin_ai_policy(&registration_id);
        no_default.default_model = None;
        no_default.allowed_models = vec!["fast".into()];
        env.app.save_script_ai_policy(no_default).unwrap();
        let missing_default = env
            .app
            .plugin_ai_chat(
                &registration_id,
                json!({"messages": [{"role": "user", "content": "hi"}]}),
            )
            .unwrap_err();
        assert_eq!(missing_default.code, IpcErrorCode::Validation);
        assert_eq!(missing_default.detail.as_deref(), Some("invalid_argument"));
        for bad in [
            json!({"messages": []}),
            json!({"messages": [{"role": "tool", "content": "x"}]}),
            json!({"messages": [{"role": "user", "content": 1}]}),
            json!({"messages": "nope"}),
            json!({"messages": [{"role": "user", "content": "x"}], "unknown": true}),
        ] {
            let error = env.app.plugin_ai_chat(&registration_id, bad).unwrap_err();
            assert_eq!(error.code, IpcErrorCode::Validation);
            assert_eq!(error.detail.as_deref(), Some("invalid_argument"));
        }

        // Model allowlist and per-request maxTokens cap reject before upstream.
        env.app
            .save_script_ai_policy(enabled_plugin_ai_policy(&registration_id))
            .unwrap();
        let forbidden_model = env
            .app
            .plugin_ai_chat(
                &registration_id,
                json!({"model": "smart", "messages": [{"role": "user", "content": "hi"}]}),
            )
            .unwrap_err();
        assert_eq!(forbidden_model.code, IpcErrorCode::Forbidden);
        assert!(env.transport.calls().is_empty());
        let too_many = env
            .app
            .plugin_ai_chat(
                &registration_id,
                json!({
                    "model": "fast",
                    "messages": [{"role": "user", "content": "hi"}],
                    "max_tokens": 129
                }),
            )
            .unwrap_err();
        assert_eq!(too_many.code, IpcErrorCode::Validation);
        assert_eq!(too_many.detail.as_deref(), Some("invalid_argument"));
        assert!(env.transport.calls().is_empty());

        // Nominal success is audited under the plugin principal.
        env.transport.push(Ok(ai_ok_reply("ok")));
        let response = env
            .app
            .plugin_ai_chat(
                &registration_id,
                json!({"messages": [{"role": "user", "content": "hi"}]}),
            )
            .unwrap();
        assert_eq!(response.content, "ok");
        assert_eq!(response.model, "fast");
        assert_eq!(response.usage.as_ref().map(|u| u.total_tokens), Some(7));
        let audit = env
            .app
            .get_gateway_audit(GatewayAuditQuery {
                principal_id: Some(registration_id.clone()),
                ..Default::default()
            })
            .unwrap();
        assert!(audit.iter().any(|record| {
            record.action == "chat.completions"
                && record.status_code == 200
                && record.principal_type
                    == crate::application::ai_gateway::AuditPrincipalType::Plugin
                && record.upstream_provider.is_some()
        }));
        assert_eq!(env.transport.calls().len(), 1);

        // RPM quota -> quota_exceeded.
        let mut rpm_limited = enabled_plugin_ai_policy(&registration_id);
        rpm_limited.rpm_limit = 1;
        env.app.save_script_ai_policy(rpm_limited).unwrap();
        env.transport.push(Ok(ai_ok_reply("rpm ok")));
        env.app
            .plugin_ai_chat(
                &registration_id,
                json!({"model": "fast", "messages": [{"role": "user", "content": "once"}]}),
            )
            .unwrap();
        assert_eq!(env.transport.calls().len(), 2);
        let rpm_error = env
            .app
            .plugin_ai_chat(
                &registration_id,
                json!({"model": "fast", "messages": [{"role": "user", "content": "again"}]}),
            )
            .unwrap_err();
        assert_eq!(rpm_error.code, IpcErrorCode::QuotaExceeded);
        assert_eq!(rpm_error.detail.as_deref(), Some("quota_exceeded"));
        assert_eq!(env.transport.calls().len(), 2);

        // Daily request quota also maps to quota_exceeded.
        let mut daily_limited = enabled_plugin_ai_policy(&registration_id);
        daily_limited.daily_request_limit = 1;
        env.app.save_script_ai_policy(daily_limited).unwrap();
        let daily_error = env
            .app
            .plugin_ai_chat(
                &registration_id,
                json!({"model": "fast", "messages": [{"role": "user", "content": "again"}]}),
            )
            .unwrap_err();
        assert_eq!(daily_error.code, IpcErrorCode::QuotaExceeded);
        assert_eq!(daily_error.detail.as_deref(), Some("quota_exceeded"));
        assert_eq!(env.transport.calls().len(), 2);
    }

    #[test]
    fn plugin_ai_chat_stream_returns_chunks_audits_and_aborts() {
        let env = TestEnv::new("plugin-ai-chat");
        let (_pkg, registration_id) = bridge_plugin_fixture(&env, "ai-chat", &["ai.gateway"]);
        enable_plugin_ai_gateway(&env);
        seed_plugin_ai_route(&env, "fast", true);
        let mut policy = enabled_plugin_ai_policy(&registration_id);
        policy.allowed_models = vec!["fast".into()];
        env.app.save_script_ai_policy(policy).unwrap();

        // Non-streaming completion.
        env.transport.push(Ok(ai_ok_reply("你好")));
        let response = env
            .app
            .plugin_ai_chat(
                &registration_id,
                json!({"model": "fast", "messages": [{"role": "user", "content": "hi"}]}),
            )
            .unwrap();
        assert_eq!(response.id, "chatcmpl-cmd");
        assert_eq!(response.model, "fast");
        assert_eq!(response.content, "你好");
        assert_eq!(response.finish_reason, None);
        let usage = response.usage.expect("usage");
        assert_eq!((usage.prompt_tokens, usage.completion_tokens, usage.total_tokens), (3, 4, 7));
        let first_call = &env.transport.calls()[0];
        let first_body: Value = serde_json::from_slice(&first_call.body).unwrap();
        assert_eq!(first_body["model"], "gpt-4o-mini");
        assert_eq!(first_body["messages"][0]["role"], "user");
        assert_eq!(first_body.get("stream"), None);

        // Streaming completion: buffered SSE is parsed into ordered chunks.
        let sse = format!(
            "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            json!({"id": "chatcmpl-stream", "choices": [{"delta": {"content": "你"}}]}),
            json!({"choices": [{"delta": {"content": "好"}, "finish_reason": "stop"}]}),
            json!({"choices": [], "usage": {"prompt_tokens": 2, "completion_tokens": 3, "total_tokens": 5}})
        );
        env.transport.push(Ok(crate::infrastructure::channels::HttpResponse {
            status: 200,
            body: sse,
        }));
        let streamed = env
            .app
            .plugin_ai_chat_stream(
                &registration_id,
                json!({"model": "fast", "messages": [{"role": "user", "content": "hi"}]}),
            )
            .unwrap();
        assert_eq!(streamed.chunks.len(), 2);
        assert_eq!(streamed.chunks[0].delta, "你");
        assert_eq!(streamed.chunks[0].finish_reason, None);
        assert_eq!(streamed.chunks[1].delta, "好");
        assert_eq!(streamed.chunks[1].finish_reason.as_deref(), Some("stop"));
        assert_eq!(streamed.response.id, "chatcmpl-stream");
        assert_eq!(streamed.response.model, "fast");
        assert_eq!(streamed.response.content, "你好");
        assert_eq!(streamed.response.finish_reason.as_deref(), Some("stop"));
        assert_eq!(
            streamed.response.usage.as_ref().map(|u| u.total_tokens),
            Some(5)
        );
        let stream_call = &env.transport.calls()[1];
        let stream_body: Value = serde_json::from_slice(&stream_call.body).unwrap();
        assert_eq!(stream_body["stream"], true);
        let audit = env
            .app
            .get_gateway_audit(GatewayAuditQuery {
                principal_id: Some(registration_id.clone()),
                ..Default::default()
            })
            .unwrap();
        assert!(audit
            .iter()
            .any(|record| record.action == "chat.completions" && record.status_code == 200));

        // Abort command validation and success.
        env.app.abort_plugin_ai_stream(&registration_id, "pm-ai-1").unwrap();
        let invalid_abort = env
            .app
            .abort_plugin_ai_stream(&registration_id, "   ")
            .unwrap_err();
        assert_eq!(invalid_abort.code, IpcErrorCode::Validation);
        assert_eq!(invalid_abort.detail.as_deref(), Some("invalid_argument"));
    }

    fn grant_plugin_target(
        env: &TestEnv,
        plugin_registration_id: &str,
        target_registration_id: &str,
        read: bool,
        trigger: bool,
        stop: bool,
    ) {
        env.app
            .set_caller_script_permission(CallerScriptPermissionInput {
                principal_type: PrincipalType::Plugin,
                principal_id: plugin_registration_id.to_string(),
                registration_id: target_registration_id.to_string(),
                read,
                trigger,
                stop,
            })
            .unwrap();
    }

    #[test]
    fn plugin_capability_commands_enforce_permission_and_task_acl() {
        let env = TestEnv::new("plugin-cap-task");
        let (_no_cap_pkg, no_capability) =
            bridge_plugin_fixture(&env, "cap-no-perm", &["storage"]);
        let denied_list = env
            .app
            .list_plugin_capability_targets(&no_capability)
            .unwrap_err();
        assert_eq!(denied_list.code, IpcErrorCode::Forbidden);
        assert_eq!(denied_list.detail.as_deref(), Some("forbidden"));

        let (_pkg, plugin_id) = bridge_plugin_fixture(&env, "cap-task", &["capabilities"]);
        let task_pkg = TempPackage::task("cap-target");
        let (task_registration, task_definition) =
            env.register_task(&task_pkg, OverlapPolicy::QueueOne);

        assert!(env
            .app
            .list_plugin_capability_targets(&plugin_id)
            .unwrap()
            .is_empty());
        let acl_denied = env
            .app
            .get_plugin_capability_task_status(&plugin_id, &task_registration)
            .unwrap_err();
        assert_eq!(acl_denied.code, IpcErrorCode::Forbidden);
        assert_eq!(acl_denied.detail.as_deref(), Some("acl_denied"));
        let run_denied = env
            .app
            .run_plugin_capability_task(&plugin_id, &task_registration, None, None)
            .unwrap_err();
        assert_eq!(run_denied.code, IpcErrorCode::Forbidden);
        assert_eq!(run_denied.detail.as_deref(), Some("acl_denied"));

        grant_plugin_target(&env, &plugin_id, &task_registration, true, true, true);
        let targets = env
            .app
            .list_plugin_capability_targets(&plugin_id)
            .unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].registration_id, task_registration);
        assert_eq!(targets[0].kind, "task");
        assert!(targets[0].grants.read && targets[0].grants.trigger && targets[0].grants.stop);
        let status = env
            .app
            .get_plugin_capability_task_status(&plugin_id, &task_registration)
            .unwrap();
        assert_eq!(status.registration_id, task_registration);

        env.executor.set_behavior(
            &task_definition,
            TaskBehavior::WaitCancel {
                started: std::sync::mpsc::channel().0,
            },
        );
        let receipt = env
            .app
            .run_plugin_capability_task(&plugin_id, &task_registration, None, Some("idem-1"))
            .unwrap();
        assert_eq!(receipt.outcome, "started");
        let execution_id = receipt.execution_id.clone().expect("execution id");
        let request_row = env
            .app
            .lifecycle()
            .database()
            .read_json(
                "SELECT principal_type, principal_id, trigger_type
                 FROM task_requests WHERE id = ?1",
                &[&receipt.request_id],
            )
            .unwrap();
        assert_eq!(request_row[0]["principal_type"], json!("plugin"));
        assert_eq!(request_row[0]["principal_id"], json!(plugin_id));
        assert_eq!(request_row[0]["trigger_type"], json!("plugin"));

        let request = env
            .app
            .get_plugin_capability_request(&plugin_id, &receipt.request_id)
            .unwrap();
        assert_eq!(request["requestId"], json!(receipt.request_id));
        assert_eq!(request["status"], json!("started"));
        let execution = env
            .app
            .get_plugin_capability_execution(&plugin_id, &execution_id)
            .unwrap();
        assert_eq!(execution["executionId"], json!(execution_id));
        assert!(execution["revision"].as_u64().is_some());
        assert!(matches!(
            execution["status"].as_str(),
            Some("starting") | Some("running")
        ));

        let not_ready = env
            .app
            .get_plugin_capability_execution_result(&plugin_id, &execution_id, None)
            .unwrap_err();
        assert_eq!(not_ready.code, IpcErrorCode::Conflict);
        assert_eq!(not_ready.detail.as_deref(), Some("not_ready"));
        let artifacts_not_ready = env
            .app
            .get_plugin_capability_artifacts(&plugin_id, &execution_id, None)
            .unwrap_err();
        assert_eq!(artifacts_not_ready.code, IpcErrorCode::Conflict);
        assert_eq!(artifacts_not_ready.detail.as_deref(), Some("not_ready"));

        env.app
            .stop_plugin_capability_execution(&plugin_id, &execution_id)
            .unwrap();
        wait_until("capability execution reaches terminal state", || {
            let execution = env
                .app
                .get_plugin_capability_execution(&plugin_id, &execution_id)
                .ok()?;
            matches!(
                execution["status"].as_str(),
                Some("succeeded") | Some("failed") | Some("timed_out")
                    | Some("cancelled") | Some("interrupted")
            )
            .then_some(())
        });
        let results = env
            .app
            .get_plugin_capability_execution_result(&plugin_id, &execution_id, None)
            .unwrap();
        assert_eq!(results["executionId"], json!(execution_id));
        assert_eq!(results["items"], json!([]));
        assert_eq!(results["nextCursor"], Value::Null);
        assert_eq!(results["truncated"], json!(false));
        let artifacts = env
            .app
            .get_plugin_capability_artifacts(&plugin_id, &execution_id, None)
            .unwrap();
        assert_eq!(artifacts["executionId"], json!(execution_id));
        assert_eq!(artifacts["items"], json!([]));

        // Queued request cancellation through the same plugin principal.
        env.executor.set_behavior(
            &task_definition,
            TaskBehavior::WaitCancel {
                started: std::sync::mpsc::channel().0,
            },
        );
        let active = env
            .app
            .run_plugin_capability_task(&plugin_id, &task_registration, None, Some("idem-2"))
            .unwrap();
        assert_eq!(active.outcome, "started");
        let queued = env
            .app
            .run_plugin_capability_task(&plugin_id, &task_registration, None, Some("idem-3"))
            .unwrap();
        assert_eq!(queued.outcome, "queued");
        let queued_view = env
            .app
            .get_plugin_capability_request(&plugin_id, &queued.request_id)
            .unwrap();
        assert_eq!(queued_view["status"], json!("queued"));
        let cancelled = env
            .app
            .cancel_plugin_capability_request(&plugin_id, &queued.request_id)
            .unwrap();
        assert_eq!(cancelled["status"], json!("cancelled"));
        let cancelled_again = env
            .app
            .cancel_plugin_capability_request(&plugin_id, &queued.request_id)
            .unwrap();
        assert_eq!(cancelled_again["status"], json!("cancelled"));
        env.app
            .stop_plugin_capability_execution(&plugin_id, &active.execution_id.unwrap())
            .unwrap();

        // Revoking the target ACL immediately hides and blocks the target.
        grant_plugin_target(&env, &plugin_id, &task_registration, false, false, false);
        assert!(env
            .app
            .list_plugin_capability_targets(&plugin_id)
            .unwrap()
            .is_empty());
        let revoked = env
            .app
            .get_plugin_capability_task_status(&plugin_id, &task_registration)
            .unwrap_err();
        assert_eq!(revoked.code, IpcErrorCode::Forbidden);
        assert_eq!(revoked.detail.as_deref(), Some("acl_denied"));
    }

    #[test]
    fn plugin_capability_service_dependency_and_service_controls() {
        let env = TestEnv::new("plugin-cap-service");
        let service_pkg = TempPackage::service("cap-svc");
        let service_registration = env.register_service(
            &service_pkg,
            ServicePolicy {
                auto_start: false,
                ..ServicePolicy::default()
            },
        );
        let service_manifest_id = env
            .app
            .get_plugin_package_detail(&service_registration)
            .unwrap()
            .manifest_id;
        let plugin_pkg = TempPackage::with_manifest(
            "cap-svc-bridge",
            json!({
                "manifestVersion": 2,
                "protocolVersion": "1.2",
                "id": "pm.test.commands.cap-svc-bridge",
                "name": "Capability Service Plugin",
                "version": "1.0.0",
                "kind": "plugin",
                "permissions": ["actions", "capabilities"],
                "serviceDependencies": [{"manifestId": service_manifest_id}],
                "actions": [{
                    "id": "act",
                    "label": "Act",
                    "executable": "./run.exe",
                    "args": ["--fixture"],
                    "workingDirectory": "."
                }],
                "contributions": {
                    "sidebarPages": [{
                        "id": "main",
                        "title": "Main",
                        "renderer": "declarative",
                        "actionId": "act"
                    }]
                }
            }),
        );
        let plugin_id = env
            .app
            .register_package(RegisterPackageRequest {
                directory: plugin_pkg.root.to_string_lossy().into_owned(),
                display_name: Some("Capability Service Plugin".to_string()),
                trust_confirmed: true,
                task_policy: None,
                service_policy: None,
            })
            .unwrap()
            .registration_id;

        let undeclared = env
            .app
            .get_plugin_capability_service_dependency(&plugin_id, "other.service")
            .unwrap_err();
        assert_eq!(undeclared.code, IpcErrorCode::Validation);
        assert_eq!(undeclared.detail.as_deref(), Some("invalid_argument"));
        let unbound = env
            .app
            .get_plugin_capability_service_dependency(&plugin_id, &service_manifest_id)
            .unwrap();
        assert_eq!(unbound.state, "unbound");
        assert!(unbound.registration_id.is_none() && unbound.version.is_none());
        assert!(unbound.session_id.is_none() && unbound.url.is_none());

        env.app
            .bind_plugin_service(&plugin_id, &service_registration)
            .unwrap();
        // Bound but without target read ACL -> still unbound without leaking target.
        let unread = env
            .app
            .get_plugin_capability_service_dependency(&plugin_id, &service_manifest_id)
            .unwrap();
        assert_eq!(unread.state, "unbound");
        assert!(unread.registration_id.is_none());

        grant_plugin_target(&env, &plugin_id, &service_registration, true, true, true);
        let stopped = env
            .app
            .get_plugin_capability_service_dependency(&plugin_id, &service_manifest_id)
            .unwrap();
        assert_eq!(stopped.state, "stopped");
        assert_eq!(stopped.registration_id.as_deref(), Some(service_registration.as_str()));
        assert_eq!(stopped.version.as_deref(), Some("1.0.0"));
        let status = env
            .app
            .get_plugin_capability_service_status(&plugin_id, &service_registration)
            .unwrap();
        assert_eq!(status["registrationId"], json!(service_registration));
        assert_eq!(status["state"], json!("stopped"));

        env.app
            .start_plugin_capability_service(&plugin_id, &service_registration)
            .unwrap();
        let process = wait_until("plugin capability service process launched", || {
            let processes = env.factory.processes.lock().unwrap();
            processes.last().cloned()
        });
        process.emit_ready("http://127.0.0.1:43222/");
        let ready = wait_until("service dependency ready", || {
            let view = env
                .app
                .get_plugin_capability_service_dependency(&plugin_id, &service_manifest_id)
                .ok()?;
            (view.state == "ready").then_some(view)
        });
        assert_eq!(
            ready.url.as_deref(),
            Some("http://127.0.0.1:43222/")
        );
        assert!(ready.session_id.is_some());

        env.app
            .restart_plugin_capability_service(&plugin_id, &service_registration)
            .unwrap();
        let next_process = wait_until("restarted capability service process launched", || {
            let processes = env.factory.processes.lock().unwrap();
            (processes.len() >= 2).then(|| processes.last().unwrap().clone())
        });
        next_process.emit_ready("http://127.0.0.1:43223/");
        let ready_again = wait_until("restarted service dependency ready", || {
            let view = env
                .app
                .get_plugin_capability_service_dependency(&plugin_id, &service_manifest_id)
                .ok()?;
            (view.url.as_deref() == Some("http://127.0.0.1:43223/")).then_some(view)
        });
        assert_eq!(ready_again.state, "ready");

        env.app
            .stop_plugin_capability_service(&plugin_id, &service_registration)
            .unwrap();
        wait_until("service dependency stopped", || {
            let view = env
                .app
                .get_plugin_capability_service_dependency(&plugin_id, &service_manifest_id)
                .ok()?;
            (view.state == "stopped").then_some(())
        });

        // Missing trigger/read ACL blocks control and hides the bound target.
        grant_plugin_target(&env, &plugin_id, &service_registration, false, false, false);
        let denied_start = env
            .app
            .start_plugin_capability_service(&plugin_id, &service_registration)
            .unwrap_err();
        assert_eq!(denied_start.code, IpcErrorCode::Forbidden);
        assert_eq!(denied_start.detail.as_deref(), Some("acl_denied"));
        let hidden = env
            .app
            .get_plugin_capability_service_dependency(&plugin_id, &service_manifest_id)
            .unwrap();
        assert_eq!(hidden.state, "unbound");
        assert!(hidden.registration_id.is_none());
    }
}
