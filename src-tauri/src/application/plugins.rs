//! Plugin hosting backend (doc/01 §6.13, §12.3/12.4; doc/02 §6.10, §7.1,
//! §14.5; doc/03 §26–30).
//!
//! This module owns everything specific to the five contribution slots
//! (`sidebarPages`, `dashboardWidgets`, `detailTabs`, `detailActions`,
//! `themes`), declarative plugin theme validation/diagnostics, plugin
//! authorization snapshots and diffs, atomic hot reload with schema-versioned
//! KV migration, shared `service_bindings` degradation, and supervised
//! `PluginActionRun` records. Registration, manifest loading/negotiation and
//! process supervision stay in their existing services; this module reuses
//! them rather than duplicating their state machines.


mod actions;
mod bindings;
mod executor;
mod management;
mod manifest;
mod reload;
mod rows;
mod slots;
mod themes;

#[cfg(test)]
mod tests;

pub use actions::{
    PluginActionEventSink, PluginActionExecError, PluginActionJob, PluginActionManager,
    PluginActionOutcome, PluginActionResultSummary, PluginActionRunView, PluginActionState,
    PluginActionTerminalEvent, StartPluginActionRequest,
};
pub use bindings::{BoundServiceAction, ServiceBindingView, ServiceDependencyState};
pub use executor::{PluginActionControl, PluginActionExecutor, ProcessPluginActionExecutor};
pub use management::PluginHostService;
pub use manifest::{initial_plugin_columns, validate_manifest_extensions, InitialPluginColumns};
pub(crate) use reload::service_dependency_fingerprint;
pub use slots::{
    AuthorizedTarget, ContributionSlotView, ContributionsView, EnabledSlots, PluginSlotKind,
    SlotTargetView, ThemeSpecView,
};
pub use themes::{ThemeContrastCheck, ThemeDiagnostics, ValidatedTheme};

use crate::application::plugin_kv::{KvUsage, PluginKvError, PluginKvErrorCode};
use crate::application::registration_service::{RegistrationError, RegistrationErrorCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const DEFAULT_ACTION_CONCURRENCY: u8 = 4;
pub const MAX_ACTION_CONCURRENCY: u8 = 8;
pub const GLOBAL_ACTION_CONCURRENCY: usize = 16;
pub const MAX_THEME_BYTES: usize = 128 * 1024;
pub const MAX_ACTION_PAYLOAD_BYTES: usize = 64 * 1024;
pub const DEFAULT_HOST_GATEWAY_PORT: u16 = 17890;
pub const MAX_ACTION_RESULTS: usize = 1000;
pub const MAX_ACTION_UI_BLOCKS: usize = 200;
pub const MAX_ACTION_WARNINGS: usize = 200;

pub const PLUGIN_PERMISSIONS: [&str; 7] = [
    "actions",
    "storage",
    "notify",
    "media.read",
    "ai.gateway",
    "capabilities",
    "host.open",
];

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginErrorCode {
    RegistrationNotFound,
    RegistrationArchived,
    NotPlugin,
    InvalidArgument,
    InvalidSlot,
    InvalidWidgetOrder,
    InvalidMediaRoot,
    InvalidDevUiUrl,
    InvalidManifest,
    InvalidDirectory,
    IncompatibleProtocol,
    MissingCapability,
    PackagePathInvalid,
    TrustRequired,
    IdentityChanged,
    ActiveRuns,
    AuthorizationConfirmationRequired,
    PermissionRequired,
    PermissionDenied,
    ActionNotFound,
    ActionRunNotFound,
    ConcurrencyLimit,
    SharedServiceConfirmationRequired,
    ServiceDependencyNotDeclared,
    ServiceBindingNotFound,
    ServiceVersionIncompatible,
    ServiceUnavailable,
    Conflict,
    Unavailable,
    Storage,
    Kv(PluginKvErrorCode),
}

#[derive(Debug, Clone, PartialEq)]
pub struct PluginError {
    pub code: PluginErrorCode,
    pub message: String,
    pub detail: Option<Value>,
}

impl PluginError {
    pub fn new(code: PluginErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            detail: None,
        }
    }

    pub fn with_detail(mut self, detail: Value) -> Self {
        self.detail = Some(detail);
        self
    }

    fn storage(error: impl std::fmt::Display) -> Self {
        Self::new(PluginErrorCode::Storage, error.to_string())
    }

    fn from_kv(error: PluginKvError) -> Self {
        Self::new(PluginErrorCode::Kv(error.code), error.message)
    }

    fn from_registration(error: RegistrationError) -> Self {
        let code = match error.code {
            RegistrationErrorCode::RegistrationNotFound => PluginErrorCode::RegistrationNotFound,
            RegistrationErrorCode::RegistrationArchived => PluginErrorCode::RegistrationArchived,
            RegistrationErrorCode::InvalidDirectory => PluginErrorCode::InvalidDirectory,
            RegistrationErrorCode::InvalidManifest => PluginErrorCode::InvalidManifest,
            RegistrationErrorCode::IncompatibleProtocol => PluginErrorCode::IncompatibleProtocol,
            RegistrationErrorCode::MissingCapability => PluginErrorCode::MissingCapability,
            RegistrationErrorCode::PackagePathInvalid => PluginErrorCode::PackagePathInvalid,
            RegistrationErrorCode::TrustRequired => PluginErrorCode::TrustRequired,
            RegistrationErrorCode::IdentityChanged => PluginErrorCode::IdentityChanged,
            RegistrationErrorCode::ActiveRuns => PluginErrorCode::ActiveRuns,
            RegistrationErrorCode::PathConflict
            | RegistrationErrorCode::ManifestIdConflict
            | RegistrationErrorCode::InvalidPolicy => PluginErrorCode::Conflict,
            RegistrationErrorCode::AuthorizationConfirmationRequired => {
                PluginErrorCode::AuthorizationConfirmationRequired
            }
            RegistrationErrorCode::Storage => PluginErrorCode::Storage,
        };
        Self::new(code, error.message)
    }
}

impl std::fmt::Display for PluginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for PluginError {}

impl From<PluginKvError> for PluginError {
    fn from(error: PluginKvError) -> Self {
        Self::from_kv(error)
    }
}

pub(crate) fn registration_error_from_plugin(error: PluginError) -> RegistrationError {
    let code = match error.code {
        PluginErrorCode::RegistrationNotFound => RegistrationErrorCode::RegistrationNotFound,
        PluginErrorCode::RegistrationArchived => RegistrationErrorCode::RegistrationArchived,
        PluginErrorCode::InvalidDirectory => RegistrationErrorCode::InvalidDirectory,
        PluginErrorCode::IncompatibleProtocol => RegistrationErrorCode::IncompatibleProtocol,
        PluginErrorCode::MissingCapability => RegistrationErrorCode::MissingCapability,
        PluginErrorCode::PackagePathInvalid => RegistrationErrorCode::PackagePathInvalid,
        PluginErrorCode::TrustRequired => RegistrationErrorCode::TrustRequired,
        PluginErrorCode::IdentityChanged => RegistrationErrorCode::IdentityChanged,
        PluginErrorCode::ActiveRuns => RegistrationErrorCode::ActiveRuns,
        PluginErrorCode::AuthorizationConfirmationRequired => {
            RegistrationErrorCode::AuthorizationConfirmationRequired
        }
        PluginErrorCode::Storage => RegistrationErrorCode::Storage,
        _ => RegistrationErrorCode::InvalidManifest,
    };
    RegistrationError::new(code, error.message)
}

// ---------------------------------------------------------------------------
// Public DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PluginThemeSummary {
    pub id: String,
    pub global_id: String,
    pub name: String,
    pub appearance: String,
    pub extends: String,
    pub file: String,
    pub enabled: bool,
    pub diagnostics: ThemeDiagnostics,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PluginPackageDetail {
    pub registration_id: String,
    pub manifest_id: String,
    pub name: String,
    pub version: Option<String>,
    pub kind: String,
    pub path: String,
    pub trusted: bool,
    pub available: bool,
    pub package_generation: i64,
    pub authorization_revision: i64,
    pub kv_version: i64,
    pub kv_usage: KvUsage,
    pub contributions: ContributionsView,
    pub declared_permissions: Vec<String>,
    pub permissions: Vec<String>,
    pub enabled_slots: EnabledSlots,
    pub widget_order: Vec<String>,
    pub authorized_targets: Vec<AuthorizedTarget>,
    pub allowed_media_roots: Vec<String>,
    pub dev_ui_url: Option<String>,
    pub action_concurrency_limit: Option<u8>,
    pub effective_action_concurrency_limit: u8,
    pub action_ids: Vec<String>,
    pub service_dependencies: Vec<ServiceDependencyView>,
    pub themes: Vec<PluginThemeSummary>,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ServiceDependencyView {
    pub manifest_id: String,
    pub min_version: Option<String>,
    pub max_version_exclusive: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AuthorizationDiff {
    pub added_permissions: Vec<String>,
    pub removed_permissions: Vec<String>,
    pub added_slots: Vec<SlotRef>,
    pub removed_slots: Vec<SlotRef>,
    pub added_actions: Vec<String>,
    pub removed_actions: Vec<String>,
    pub added_targets: Vec<AuthorizedTarget>,
    pub removed_targets: Vec<AuthorizedTarget>,
    pub added_service_dependencies: Vec<String>,
    pub removed_service_dependencies: Vec<String>,
}

impl AuthorizationDiff {
    pub fn is_empty(&self) -> bool {
        self.added_permissions.is_empty()
            && self.removed_permissions.is_empty()
            && self.added_slots.is_empty()
            && self.removed_slots.is_empty()
            && self.added_actions.is_empty()
            && self.removed_actions.is_empty()
            && self.added_targets.is_empty()
            && self.removed_targets.is_empty()
            && self.added_service_dependencies.is_empty()
            && self.removed_service_dependencies.is_empty()
    }

    pub fn requires_confirmation(&self) -> bool {
        !self.added_permissions.is_empty() || !self.added_targets.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, PartialOrd, Ord, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SlotRef {
    pub slot: PluginSlotKind,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct KvMigrationPlan {
    pub from_version: i64,
    pub to_version: i64,
    pub downgrade: bool,
    pub requires_clear: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PluginReloadRequest {
    pub registration_id: String,
    #[serde(default)]
    pub trust_confirmed: bool,
    #[serde(default)]
    pub approve_authorization_changes: bool,
    #[serde(default)]
    pub clear_kv_on_downgrade: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PluginReloadOutcome {
    pub registration_id: String,
    pub manifest_id: String,
    pub version: Option<String>,
    pub package_generation: i64,
    pub kv_version: i64,
    pub authorization_revision: i64,
    pub authorization_diff: AuthorizationDiff,
    pub permissions: Vec<String>,
    pub enabled_slots: EnabledSlots,
    pub authorized_targets: Vec<AuthorizedTarget>,
    pub kv_migration: Option<KvMigrationPlan>,
    pub removed_service_bindings: usize,
    pub warnings: Vec<String>,
    pub reloaded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PluginContributionTab {
    pub plugin_registration_id: String,
    pub plugin_manifest_id: String,
    pub plugin_name: String,
    pub slot_id: String,
    pub title: String,
    pub renderer: Option<String>,
    pub source: Option<String>,
    pub entry: Option<String>,
    pub action_id: Option<String>,
    pub target_manifest_id: String,
    pub target_kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PluginContributionAction {
    pub plugin_registration_id: String,
    pub plugin_manifest_id: String,
    pub plugin_name: String,
    pub slot_id: String,
    pub label: String,
    pub kind: Option<String>,
    pub action_id: Option<String>,
    pub view_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PluginContributionsForTarget {
    pub tabs: Vec<PluginContributionTab>,
    pub actions: Vec<PluginContributionAction>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ThemeCatalogEntry {
    pub id: String,
    pub name: String,
    pub appearance: String,
    pub extends: Option<String>,
    pub source: String,
    pub plugin_registration_id: Option<String>,
    pub plugin_manifest_id: Option<String>,
    pub tokens: BTreeMap<String, String>,
    pub warnings: Vec<String>,
    pub contrast: Vec<ThemeContrastCheck>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PluginThemeCatalog {
    pub themes: Vec<ThemeCatalogEntry>,
    pub warnings: Vec<String>,
}

impl PluginError {
    fn invalid(message: impl Into<String>) -> Self {
        Self::new(PluginErrorCode::InvalidArgument, message)
    }
}

pub fn validate_dev_ui_url(raw: &str, gateway_port: u16) -> Result<String, PluginError> {
    let parsed = url::Url::parse(raw).map_err(|error| {
        PluginError::new(
            PluginErrorCode::InvalidDevUiUrl,
            format!("devUiUrl `{raw}` is not a valid URL: {error}"),
        )
    })?;
    if parsed.scheme() != "http" {
        return Err(PluginError::new(
            PluginErrorCode::InvalidDevUiUrl,
            "devUiUrl must use http://127.0.0.1:<port> or http://localhost:<port>",
        ));
    }
    let Some(host) = parsed.host_str() else {
        return Err(PluginError::new(
            PluginErrorCode::InvalidDevUiUrl,
            "devUiUrl must include a loopback host",
        ));
    };
    if host != "127.0.0.1" && host != "localhost" {
        return Err(PluginError::new(
            PluginErrorCode::InvalidDevUiUrl,
            "devUiUrl is restricted to 127.0.0.1 or localhost",
        ));
    }
    let Some(port) = parsed.port() else {
        return Err(PluginError::new(
            PluginErrorCode::InvalidDevUiUrl,
            "devUiUrl must include an explicit port",
        ));
    };
    if port == gateway_port || port == DEFAULT_HOST_GATEWAY_PORT {
        return Err(PluginError::new(
            PluginErrorCode::InvalidDevUiUrl,
            "devUiUrl port must not equal the host gateway port",
        ));
    }
    if parsed.username() != "" || parsed.password().is_some() {
        return Err(PluginError::new(
            PluginErrorCode::InvalidDevUiUrl,
            "devUiUrl must not contain credentials",
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(PluginError::new(
            PluginErrorCode::InvalidDevUiUrl,
            "devUiUrl must not contain a query string or fragment",
        ));
    }
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}
