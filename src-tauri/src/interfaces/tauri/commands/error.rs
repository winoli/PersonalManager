//! IPC error envelope and domain error mappings.

use crate::application::ai_gateway::{AiGatewayError, AiGatewayErrorCode};
use crate::application::capabilities::{CapabilityError, CapabilityErrorCode};
use crate::application::config_service::{ConfigError, ConfigErrorCode};
use crate::application::history_service::{HistoryError, HistoryErrorCode};
use crate::application::management_service::{ManagementError, ManagementErrorCode};
use crate::application::notification_router::{
    NotificationRouterError, NotificationRouterErrorCode,
};
use crate::application::plugin_kv::{PluginKvError, PluginKvErrorCode};
use crate::application::plugins::{PluginError, PluginErrorCode};
use crate::application::read_models::{ReadModelError, ReadModelErrorCode};
use crate::application::registration_service::{RegistrationError, RegistrationErrorCode};
use crate::application::service_service::{ServiceError, ServiceErrorCode};
use crate::application::task_service::{TaskError, TaskErrorCode};
use crate::infrastructure::db::DbError;
use crate::interfaces::tauri::media_protocol::{MediaResolveError, MediaResolveErrorCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;

// ---------------------------------------------------------------------------
// IPC error envelope
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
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

    pub(super) fn shutting_down() -> Self {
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

pub(super) fn plugin_bridge_invalid_argument(message: impl Into<String>) -> IpcError {
    IpcError::new(IpcErrorCode::Validation, message).with_detail("invalid_argument")
}
