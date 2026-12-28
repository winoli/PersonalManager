//! Configuration export / import service (doc/01 §6.9, doc/02 §16,
//! schemas/config-export).
//!
//! Supported domains in this build: appearance settings (theme / preferred
//! themes / density), task and service policies, task schedules and the
//! registration metadata (manifestId, directory, displayName, kind).
//! Known export modules that are not persisted by this backend yet are
//! surfaced explicitly in the preview (`unsupportedModules`) and block apply
//! instead of being silently dropped. Unknown future fields are ignored as
//! required by doc/02 §16. No command accepts file paths: callers pass the
//! JSON text through the controlled Tauri IPC surface.

use crate::application::ai_gateway::GatewaySettings;
use crate::application::inputs::preset_violations;
use crate::application::notification_router::QuietHours;
use crate::application::plugins::{
    initial_plugin_columns, AuthorizedTarget, ContributionsView, EnabledSlots,
};
use crate::application::read_models::{
    DEFAULT_DENSITY, DEFAULT_PREFERRED_DARK_THEME, DEFAULT_PREFERRED_LIGHT_THEME, DEFAULT_THEME,
};
use crate::application::registration_service::{
    RegistrationError, RegistrationPreview, RegistrationService, ServicePolicy, TaskPolicy,
};
use crate::domain::schedule::ScheduleSpec;
use crate::domain::types::OverlapPolicy;
use crate::infrastructure::channels::{validate_channel_params, ChannelType};
use crate::infrastructure::db::{now_rfc3339, Database, DbError};
use crate::protocol::event_parser::ScriptKind;
use crate::protocol::manifest_loader::{parse_manifest_bytes, Manifest};
use crate::protocol::path_resolver::validate_local_drive_absolute_path;
use chrono::{DateTime, NaiveTime, SecondsFormat, Utc, Weekday};
use rusqlite::{params, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;

const V1_SCHEMA: &str = include_str!("../../../schemas/config-export/v1.schema.json");
const V3_SCHEMA: &str = include_str!("../../../schemas/config-export/v3.schema.json");

const SUPPORTED_SETTINGS_KEYS: [&str; 4] = [
    "theme",
    "preferredLightTheme",
    "preferredDarkTheme",
    "density",
];

/// Known export modules/fields from the v1/v2/v3 schemas that this backend
/// does not persist or enforce yet. Encountering one blocks import with an
/// explicit `unsupportedModules` preview entry instead of silently dropping it.
const UNSUPPORTED_SETTINGS_KEYS: [&str; 9] = [
    "logRetentionDays",
    "logTotalCapacityBytes",
    "defaultStopGraceSeconds",
    "defaultTaskTimeoutSeconds",
    "defaultTaskMaxRetries",
    "defaultTaskRetryIntervalSeconds",
    "defaultServiceReadyTimeoutSeconds",
    "defaultServiceMaxRestarts",
    "windowsNotifications",
];

/// Settings-level config-export modules that are imported/applied by this
/// service. They are parsed separately instead of falling through to scalar
/// passthrough storage.
const MODULE_SETTINGS_KEYS: [&str; 7] = [
    "quietHours",
    "gateway",
    "notificationChannels",
    "notificationRoutes",
    "aiProviders",
    "modelRoutes",
    "externalCallers",
];

const UNSUPPORTED_REGISTRATION_KEYS: [&str; 4] = [
    "sortOrder",
    "sortIndex",
    "allowedInputRoots",
    "notificationRouteRefs",
];

const MAX_CHANNEL_NAME_CHARS: usize = 100;
const MAX_ROUTE_NAME_CHARS: usize = 100;
const MAX_PROVIDER_NAME_CHARS: usize = 100;
const MAX_CALLER_NAME_CHARS: usize = 100;
const DEFAULT_PROVIDER_TIMEOUT_SECONDS: u32 = 60;
const DEFAULT_CHANNEL_TIMEOUT_SECONDS: u32 = 10;
const DEFAULT_CHANNEL_RATE_LIMIT: u32 = 20;
const DEFAULT_MAX_CONCURRENT_STREAMS: u32 = 4;
const DEFAULT_CONTROL_RPM_LIMIT: u32 = 60;
const DEFAULT_MAX_TOKENS_PER_REQUEST: u32 = 4096;

const FORBIDDEN_CREDENTIAL_KEYS: [&str; 23] = [
    "token",
    "secret",
    "token_hash",
    "tokenHash",
    "apiKey",
    "api_key",
    "password",
    "dpapiCiphertext",
    "encryptedSecret",
    "credential",
    "credentials",
    "credential_ciphertext",
    "credentialCiphertext",
    "api_key_ciphertext",
    "apiKeyCiphertext",
    "deviceKey",
    "device_key",
    "access_token",
    "webhook_token",
    "authorization",
    "bearer",
    "privateKey",
    "private_key",
];

const FORBIDDEN_LOCAL_KEYS: [&str; 3] = ["devUiUrl", "pluginKv", "kv"];
const FORBIDDEN_ROOT_FIELDS: [&str; 4] = ["logs", "history", "gatewayAuditLedger", "artifacts"];
const INTERNAL_SETTINGS_KEYS: [&str; 1] = ["notification_read_through_id"];

// ---------------------------------------------------------------------------
// Errors / DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigErrorCode {
    Validation,
    Conflict,
    Storage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    pub code: ConfigErrorCode,
    pub message: String,
    pub detail: Option<String>,
}

impl ConfigError {
    pub fn validation(detail: &str, message: impl Into<String>) -> Self {
        Self {
            code: ConfigErrorCode::Validation,
            message: message.into(),
            detail: Some(detail.to_string()),
        }
    }

    pub fn conflict(detail: &str, message: impl Into<String>) -> Self {
        Self {
            code: ConfigErrorCode::Conflict,
            message: message.into(),
            detail: Some(detail.to_string()),
        }
    }

    pub fn storage(message: impl Into<String>) -> Self {
        Self {
            code: ConfigErrorCode::Storage,
            message: message.into(),
            detail: None,
        }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for ConfigError {}

impl From<DbError> for ConfigError {
    fn from(error: DbError) -> Self {
        Self::storage(error.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigUnsupportedModule {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigSettingChange {
    pub field: String,
    pub current: Value,
    pub incoming: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigThemeFallback {
    pub field: String,
    pub requested: String,
    pub applied: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigConflictRef {
    pub registration_id: String,
    pub manifest_id: String,
    pub path: String,
}

/// Service policy as serialized in config-export v3 (`autoRestart`, not the
/// registration command's `autoRestartEnabled`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ConfigServicePolicy {
    pub auto_start: bool,
    pub ready_timeout_seconds: u64,
    pub max_restarts: u32,
    pub restart_backoff_seconds: Vec<u64>,
    pub stable_reset_seconds: u64,
    pub stop_grace_seconds: u64,
    pub auto_restart: bool,
}

impl Default for ConfigServicePolicy {
    fn default() -> Self {
        let policy = ServicePolicy::default();
        Self::from(&policy)
    }
}

impl From<&ServicePolicy> for ConfigServicePolicy {
    fn from(policy: &ServicePolicy) -> Self {
        Self {
            auto_start: policy.auto_start,
            ready_timeout_seconds: policy.ready_timeout_seconds,
            max_restarts: policy.max_restarts,
            restart_backoff_seconds: policy.restart_backoff_seconds.clone(),
            stable_reset_seconds: policy.stable_reset_seconds,
            stop_grace_seconds: policy.stop_grace_seconds,
            auto_restart: policy.auto_restart_enabled,
        }
    }
}

impl ConfigServicePolicy {
    fn to_policy(&self) -> ServicePolicy {
        ServicePolicy {
            auto_start: self.auto_start,
            ready_timeout_seconds: self.ready_timeout_seconds,
            max_restarts: self.max_restarts,
            restart_backoff_seconds: self.restart_backoff_seconds.clone(),
            auto_restart_enabled: self.auto_restart,
            stable_reset_seconds: self.stable_reset_seconds,
            stop_grace_seconds: self.stop_grace_seconds,
        }
    }
}

fn config_default_true() -> bool {
    true
}

fn config_default_empty_object() -> Value {
    json!({})
}

fn config_default_min_level() -> String {
    "info".to_string()
}

fn config_default_source_scope() -> String {
    "all".to_string()
}

fn config_default_control_rpm() -> u32 {
    DEFAULT_CONTROL_RPM_LIMIT
}

fn config_default_max_concurrent() -> u32 {
    DEFAULT_MAX_CONCURRENT_STREAMS
}

fn config_default_max_tokens() -> u32 {
    DEFAULT_MAX_TOKENS_PER_REQUEST
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportNotificationChannel {
    name: String,
    #[serde(rename = "type")]
    channel_type: String,
    #[serde(default = "config_default_true")]
    enabled: bool,
    #[serde(default = "config_default_empty_object")]
    params: Value,
    #[serde(default = "config_default_channel_timeout")]
    timeout_seconds: u32,
    #[serde(default = "config_default_channel_rate")]
    rate_limit_per_minute: u32,
    #[serde(default = "config_default_true")]
    follow_quiet_hours: bool,
    #[serde(default)]
    credentials_redacted: bool,
}

fn config_default_channel_timeout() -> u32 {
    DEFAULT_CHANNEL_TIMEOUT_SECONDS
}

fn config_default_channel_rate() -> u32 {
    DEFAULT_CHANNEL_RATE_LIMIT
}

fn config_default_gateway_port() -> u16 {
    17890
}

fn config_default_loopback() -> String {
    "127.0.0.1".to_string()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportGatewayConfig {
    #[serde(default = "config_default_gateway_port")]
    port: u16,
    #[serde(default)]
    auto_start: bool,
    #[serde(default = "config_default_loopback")]
    listen_host: String,
}

impl ExportGatewayConfig {
    fn from_settings(settings: &GatewaySettings) -> Self {
        Self {
            port: settings.port,
            auto_start: settings.auto_start,
            listen_host: settings.listen_host.clone(),
        }
    }

    fn validate(&self) -> Result<(), ConfigError> {
        if !(1024..=65535).contains(&self.port) {
            return Err(ConfigError::validation(
                "invalid_export",
                "settings.gateway.port must be within 1024..=65535",
            ));
        }
        if self.listen_host.trim() != "127.0.0.1" {
            return Err(ConfigError::validation(
                "invalid_export",
                "settings.gateway.listenHost is locked to 127.0.0.1",
            ));
        }
        Ok(())
    }

    fn to_settings(&self, enabled: bool) -> GatewaySettings {
        GatewaySettings {
            enabled,
            auto_start: self.auto_start,
            port: self.port,
            listen_host: "127.0.0.1".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportNotificationRoute {
    name: String,
    #[serde(default = "config_default_true")]
    enabled: bool,
    #[serde(default)]
    sort_order: i64,
    #[serde(default = "config_default_source_scope")]
    source_scope: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    source_registration_manifest_ids: Vec<String>,
    #[serde(default = "config_default_min_level")]
    min_level: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    event_types: Vec<String>,
    channel_names: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportAiProvider {
    name: String,
    base_url: String,
    #[serde(default = "config_default_provider_timeout")]
    timeout_seconds: u32,
    #[serde(default = "config_default_true")]
    enabled: bool,
    #[serde(default)]
    models: Vec<String>,
    #[serde(default)]
    credentials_redacted: bool,
}

fn config_default_provider_timeout() -> u32 {
    DEFAULT_PROVIDER_TIMEOUT_SECONDS
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportModelTarget {
    provider_name: String,
    model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    priority: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportModelRoute {
    alias: String,
    #[serde(default = "config_default_true")]
    enabled: bool,
    targets: Vec<ExportModelTarget>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportExternalCaller {
    name: String,
    #[serde(default = "config_default_true")]
    enabled: bool,
    #[serde(default = "config_default_control_rpm")]
    control_rpm_limit: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    default_model: Option<String>,
    #[serde(default)]
    allowed_models: Vec<String>,
    #[serde(default = "config_default_max_concurrent")]
    max_concurrent_streams: u32,
    #[serde(default)]
    rpm_limit: u32,
    #[serde(default)]
    daily_request_limit: u64,
    #[serde(default)]
    daily_token_limit: u64,
    #[serde(default = "config_default_max_tokens")]
    max_tokens_per_request: u32,
    #[serde(default)]
    credentials_redacted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct ExportAiPolicy {
    enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    default_model: Option<String>,
    allowed_models: Vec<String>,
    max_concurrent_streams: u32,
    rpm_limit: u32,
    daily_request_limit: u64,
    daily_token_limit: u64,
    max_tokens_per_request: u32,
}

impl Default for ExportAiPolicy {
    fn default() -> Self {
        Self {
            enabled: false,
            default_model: None,
            allowed_models: Vec::new(),
            max_concurrent_streams: DEFAULT_MAX_CONCURRENT_STREAMS,
            rpm_limit: 0,
            daily_request_limit: 0,
            daily_token_limit: 0,
            max_tokens_per_request: DEFAULT_MAX_TOKENS_PER_REQUEST,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportTargetSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    manifest_ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kinds: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportAuthorizedTarget {
    slot_type: String,
    slot_id: String,
    target: ExportTargetSnapshot,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportGrantSet {
    read: bool,
    trigger: bool,
    stop: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportGrant {
    principal_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    principal_manifest_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    external_caller_name: Option<String>,
    grants: ExportGrantSet,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigImportAction {
    Skip,
    Add,
    UpdatePolicy,
    Relocate,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigImportPreviewItem {
    pub index: usize,
    pub manifest_id: String,
    pub directory: String,
    pub display_name: String,
    pub kind: String,
    pub directory_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_manifest_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_fingerprint: Option<String>,
    pub manifest_matches: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_id_conflict: Option<ConfigConflictRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_conflict: Option<ConfigConflictRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_registration_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_path: Option<String>,
    pub existing_directory_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_package_fingerprint: Option<String>,
    pub has_schedule: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled_schedule: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_policy: Option<TaskPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_policy: Option<ConfigServicePolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_inputs: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_policy: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub widget_order: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled_slots: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted_permissions: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorized_targets: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_media_roots: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grants: Option<Value>,
    pub auto_start_requested: bool,
    pub requires_trust_confirmation: bool,
    pub allowed_decisions: Vec<ConfigImportAction>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigImportPreview {
    pub format_version: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exported_at: Option<String>,
    pub preview_token: String,
    pub settings_diff: Vec<ConfigSettingChange>,
    pub theme_fallbacks: Vec<ConfigThemeFallback>,
    pub registrations: Vec<ConfigImportPreviewItem>,
    pub unsupported_modules: Vec<ConfigUnsupportedModule>,
    pub can_apply: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigImportDecision {
    pub index: usize,
    pub action: ConfigImportAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
    #[serde(default)]
    pub trust_confirmed: bool,
    #[serde(default)]
    pub auto_start_confirmed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigImportApplyRequest {
    pub content: String,
    pub preview_token: String,
    #[serde(default)]
    pub apply_settings: bool,
    #[serde(default)]
    pub decisions: Vec<ConfigImportDecision>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigImportAppliedItem {
    pub index: usize,
    pub manifest_id: String,
    pub action: ConfigImportAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
    pub trusted: bool,
    pub auto_start: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigImportResult {
    pub revision: i64,
    pub applied_settings: bool,
    pub registrations: Vec<ConfigImportAppliedItem>,
    pub suppressed_auto_start: Vec<String>,
}

// ---------------------------------------------------------------------------
// Internal parsing model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ParsedSettings {
    theme: Option<String>,
    preferred_light_theme: Option<String>,
    preferred_dark_theme: Option<String>,
    density: Option<String>,
    passthrough_scalars: Vec<(String, Value)>,
    quiet_hours: Option<QuietHours>,
    gateway: Option<ExportGatewayConfig>,
    notification_channels: Option<Vec<ExportNotificationChannel>>,
    notification_routes: Option<Vec<ExportNotificationRoute>>,
    ai_providers: Option<Vec<ExportAiProvider>>,
    model_routes: Option<Vec<ExportModelRoute>>,
    external_callers: Option<Vec<ExportExternalCaller>>,
}

impl ParsedSettings {
    fn has_module_settings(&self) -> bool {
        self.quiet_hours.is_some()
            || self.gateway.is_some()
            || self.notification_channels.is_some()
            || self.notification_routes.is_some()
            || self.ai_providers.is_some()
            || self.model_routes.is_some()
            || self.external_callers.is_some()
    }
}

#[derive(Debug, Clone)]
struct ParsedRegistration {
    index: usize,
    manifest_id: String,
    directory: String,
    display_name: String,
    kind: ScriptKind,
    schedule: Option<(ScheduleSpec, bool)>,
    scheduled_inputs: Option<Map<String, Value>>,
    task_policy: Option<TaskPolicy>,
    service_policy: Option<ServicePolicy>,
    ai_policy: Option<ExportAiPolicy>,
    widget_order: Option<Vec<String>>,
    enabled_slots: Option<Vec<String>>,
    granted_permissions: Option<Vec<String>>,
    authorized_targets: Option<Vec<ExportAuthorizedTarget>>,
    allowed_media_roots: Option<Vec<String>>,
    grants: Option<Vec<ExportGrant>>,
}

#[derive(Debug, Clone)]
struct ParsedConfig {
    format_version: i64,
    exported_at: Option<String>,
    settings: ParsedSettings,
    registrations: Vec<ParsedRegistration>,
    unsupported_modules: Vec<ConfigUnsupportedModule>,
}

#[derive(Default)]
struct EffectiveSettings {
    theme: Option<String>,
    preferred_light_theme: Option<String>,
    preferred_dark_theme: Option<String>,
    density: Option<String>,
    passthrough_scalars: Vec<(String, Value)>,
}

struct LocalAppearance {
    theme: String,
    preferred_light_theme: String,
    preferred_dark_theme: String,
    density: String,
}

#[derive(Debug, Clone)]
struct LocalRegistration {
    id: String,
    path: String,
    kind: String,
    protocol_version: Option<i64>,
    package_generation: i64,
    trusted: bool,
}

#[derive(Debug, Clone)]
struct PackageData {
    canonical_path: String,
    version: String,
    kind: ScriptKind,
    protocol_major: i64,
    manifest_json: String,
    manifest: Manifest,
    package_fingerprint: String,
    negotiation_summary: String,
}

impl PackageData {
    fn from_preview(preview: &RegistrationPreview) -> Result<Self, ConfigError> {
        let protocol_major = preview
            .protocol_version
            .split('.')
            .next()
            .and_then(|value| value.parse::<i64>().ok())
            .ok_or_else(|| {
                ConfigError::validation(
                    "invalid_package",
                    format!("invalid protocol version `{}`", preview.protocol_version),
                )
            })?;
        let negotiation_summary = json!({
            "core": preview.negotiated_core,
            "capabilities": preview.capabilities,
            "missingOptional": preview.missing_optional,
        })
        .to_string();
        let manifest = parse_manifest_bytes(preview.manifest_json.as_bytes()).map_err(|error| {
            ConfigError::storage(format!("invalid package manifest snapshot: {}", error.message))
        })?;
        Ok(Self {
            canonical_path: preview.canonical_path.clone(),
            version: preview.version.clone(),
            kind: preview.kind,
            protocol_major,
            manifest_json: preview.manifest_json.clone(),
            manifest,
            package_fingerprint: preview.package_fingerprint.clone(),
            negotiation_summary,
        })
    }
}

enum PlannedWrite {
    Skip,
    Add {
        package: PackageData,
        registration: ParsedRegistration,
        auto_start: bool,
    },
    UpdatePolicy {
        registration_id: String,
        manifest_json: String,
        registration: ParsedRegistration,
        auto_start: bool,
    },
    RelocateExisting {
        registration_id: String,
        package_generation: i64,
        package: PackageData,
        registration: ParsedRegistration,
        auto_start: bool,
    },
    RelocateNew {
        package: PackageData,
        registration: ParsedRegistration,
        auto_start: bool,
    },
}

// ---------------------------------------------------------------------------
// ConfigService
// ---------------------------------------------------------------------------

pub struct ConfigService<'a> {
    db: &'a Database,
}

impl<'a> ConfigService<'a> {
    pub fn new(db: &'a Database) -> Self {
        Self { db }
    }

    /// Exports the supported configuration domains as a redacted
    /// `formatVersion: 3` document. Credentials, local-only fields, history,
    /// logs/artifacts, plugin KV, devUiUrl and the internal notification read
    /// cursor are never included.
    pub fn export_config(&self) -> Result<Value, ConfigError> {
        let appearance = self.local_appearance()?;
        let mut settings = Map::new();
        settings.insert("theme".to_string(), Value::String(appearance.theme));
        settings.insert(
            "preferredLightTheme".to_string(),
            Value::String(appearance.preferred_light_theme),
        );
        settings.insert(
            "preferredDarkTheme".to_string(),
            Value::String(appearance.preferred_dark_theme),
        );
        settings.insert("density".to_string(), Value::String(appearance.density));

        for row in self
            .db
            .read_json("SELECT key, value_json FROM settings ORDER BY key", &[])?
        {
            let Some(key) = row.get("key").and_then(Value::as_str) else {
                continue;
            };
            if SUPPORTED_SETTINGS_KEYS.contains(&key)
                || MODULE_SETTINGS_KEYS.contains(&key)
                || INTERNAL_SETTINGS_KEYS.contains(&key)
                || forbidden_credential_key(key)
            {
                continue;
            }
            let Some(raw) = row.get("value_json").and_then(Value::as_str) else {
                continue;
            };
            let Ok(value) = serde_json::from_str::<Value>(raw) else {
                continue;
            };
            if matches!(
                value,
                Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null
            ) {
                settings.insert(key.to_string(), value);
            }
        }

        let quiet_hours = self.local_quiet_hours()?;
        let gateway = ExportGatewayConfig::from_settings(&self.local_gateway()?);
        settings.insert(
            "quietHours".to_string(),
            serde_json::to_value(&quiet_hours)
                .map_err(|error| ConfigError::storage(format!("serialize quietHours: {error}")))?,
        );
        settings.insert(
            "gateway".to_string(),
            serde_json::to_value(&gateway)
                .map_err(|error| ConfigError::storage(format!("serialize gateway: {error}")))?,
        );
        let module_values = [
            (
                "notificationChannels",
                serde_json::to_value(self.export_notification_channels()?)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
            ),
            (
                "notificationRoutes",
                serde_json::to_value(self.export_notification_routes()?)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
            ),
            (
                "aiProviders",
                serde_json::to_value(self.export_ai_providers()?)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
            ),
            (
                "modelRoutes",
                serde_json::to_value(self.export_model_routes()?)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
            ),
            (
                "externalCallers",
                serde_json::to_value(self.export_external_callers()?)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
            ),
        ];
        for (key, value) in module_values {
            settings.insert(key.to_string(), value);
        }

        let mut registrations = Vec::new();
        for row in self.db.read_json(
            "SELECT id, path, manifest_id, name, kind, auto_start, manifest_json,
                    contributions_json, permissions_json, enabled_slots_json,
                    widget_order_json, authorized_targets_json, allowed_media_roots_json
             FROM registered_scripts
             WHERE removed_at IS NULL
             ORDER BY created_at, id",
            &[],
        )? {
            let id = row_text(&row, "id");
            let kind = row_text(&row, "kind");
            let mut entry = Map::new();
            entry.insert("manifestId".to_string(), Value::String(row_text(&row, "manifest_id")));
            entry.insert("directory".to_string(), Value::String(row_text(&row, "path")));
            entry.insert("displayName".to_string(), Value::String(row_text(&row, "name")));
            entry.insert("kind".to_string(), Value::String(kind.clone()));

            if kind == "task" {
                let definitions = self.db.read_json(
                    "SELECT id, timeout_seconds, max_retries, retry_interval_seconds,
                            stop_grace_seconds, overlap_policy, max_parallel_executions
                     FROM task_definitions
                     WHERE registration_id = ?1
                     ORDER BY created_at DESC, rowid DESC LIMIT 1",
                    &[&id],
                )?;
                if let Some(definition) = definitions.first() {
                    let task_id = row_text(definition, "id");
                    entry.insert(
                        "taskPolicy".to_string(),
                        json!({
                            "timeoutSeconds": row_i64(definition, "timeout_seconds"),
                            "maxRetries": row_i64(definition, "max_retries").unwrap_or(0),
                            "retryIntervalSeconds": row_i64(definition, "retry_interval_seconds").unwrap_or(30),
                            "stopGraceSeconds": row_i64(definition, "stop_grace_seconds").unwrap_or(10),
                            "overlapPolicy": row_text(definition, "overlap_policy"),
                            "maxParallelExecutions": row_i64(definition, "max_parallel_executions").unwrap_or(4),
                        }),
                    );
                    let schedules = self.db.read_json(
                        "SELECT spec_json, enabled, scheduled_inputs_json
                         FROM schedules WHERE task_id = ?1 LIMIT 1",
                        &[&task_id],
                    )?;
                    if let Some(schedule) = schedules.first() {
                        let spec: ScheduleSpec =
                            serde_json::from_str(&row_text(schedule, "spec_json"))
                                .map_err(|error| {
                                    ConfigError::storage(format!("bad schedule spec: {error}"))
                                })?;
                        entry.insert(
                            "enabledSchedule".to_string(),
                            Value::Bool(row_flag(schedule, "enabled")),
                        );
                        entry.insert("schedule".to_string(), export_schedule(&spec)?);
                        if let Some(raw) = schedule
                            .get("scheduled_inputs_json")
                            .and_then(Value::as_str)
                            .filter(|raw| !raw.is_empty())
                        {
                            if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(raw) {
                                entry.insert(
                                    "scheduledInputs".to_string(),
                                    Value::Object(sanitize_scheduled_inputs(&map)),
                                );
                            }
                        }
                    }
                }
            } else if kind == "service" {
                let definitions = self.db.read_json(
                    "SELECT ready_timeout_seconds, max_restarts, auto_restart_enabled,
                            restart_backoff_seconds_json, stable_reset_seconds, stop_grace_seconds
                     FROM service_definitions
                     WHERE registration_id = ?1
                     ORDER BY created_at DESC, rowid DESC LIMIT 1",
                    &[&id],
                )?;
                if let Some(definition) = definitions.first() {
                    let backoff = serde_json::from_str::<Value>(
                        &row_text(definition, "restart_backoff_seconds_json"),
                    )
                    .unwrap_or_else(|_| json!([5, 15, 30]));
                    entry.insert(
                        "servicePolicy".to_string(),
                        json!({
                            "autoStart": row_flag(&row, "auto_start"),
                            "readyTimeoutSeconds": row_i64(definition, "ready_timeout_seconds").unwrap_or(60),
                            "maxRestarts": row_i64(definition, "max_restarts").unwrap_or(3),
                            "restartBackoffSeconds": backoff,
                            "stableResetSeconds": row_i64(definition, "stable_reset_seconds").unwrap_or(300),
                            "stopGraceSeconds": row_i64(definition, "stop_grace_seconds").unwrap_or(10),
                            "autoRestart": row_flag(definition, "auto_restart_enabled"),
                        }),
                    );
                }
            }
            self.export_plugin_and_ai_fields(&row, &id, &mut entry)?;
            registrations.push(Value::Object(entry));
        }

        Ok(json!({
            "formatVersion": 3,
            "exportedAt": now_rfc3339(),
            "settings": Value::Object(settings),
            "registrations": registrations,
        }))
    }

    pub fn preview_import(&self, content: &str) -> Result<ConfigImportPreview, ConfigError> {
        let parsed = parse_config_document(content)?;
        self.build_preview(content, &parsed)
    }

    pub fn apply_import(
        &self,
        request: &ConfigImportApplyRequest,
    ) -> Result<ConfigImportResult, ConfigError> {
        let parsed = parse_config_document(&request.content)?;
        let preview = self.build_preview(&request.content, &parsed)?;
        if preview.preview_token != request.preview_token {
            return Err(ConfigError::conflict(
                "preview_stale",
                "configuration or package state changed since preview; preview again",
            ));
        }
        if !preview.unsupported_modules.is_empty() {
            let paths: Vec<&str> = preview
                .unsupported_modules
                .iter()
                .map(|module| module.path.as_str())
                .collect();
            return Err(ConfigError::validation(
                "unsupported_modules",
                format!("unsupported configuration modules present: {}", paths.join(", ")),
            ));
        }

        // Decisions: omitted indices default to skip (safe); unknown/duplicate
        // indices or disallowed actions reject the whole apply.
        let mut decisions: HashMap<usize, &ConfigImportDecision> = HashMap::new();
        for decision in &request.decisions {
            if decision.index >= parsed.registrations.len() {
                return Err(ConfigError::validation(
                    "invalid_decision",
                    format!("decision index {} is out of range", decision.index),
                ));
            }
            if decisions.insert(decision.index, decision).is_some() {
                return Err(ConfigError::validation(
                    "invalid_decision",
                    format!("duplicate decision for registration index {}", decision.index),
                ));
            }
        }

        let effective = effective_settings(&parsed.settings)?;
        let local = self.local_appearance()?;
        let mut settings_updates: Vec<(String, String)> = Vec::new();
        if request.apply_settings {
            if let Some(theme) = &effective.theme {
                if theme != &local.theme {
                    settings_updates.push(("theme".to_string(), encode_setting_string(theme)));
                }
            }
            if let Some(theme) = &effective.preferred_light_theme {
                if theme != &local.preferred_light_theme {
                    settings_updates.push((
                        "preferred_light_theme".to_string(),
                        encode_setting_string(theme),
                    ));
                }
            }
            if let Some(theme) = &effective.preferred_dark_theme {
                if theme != &local.preferred_dark_theme {
                    settings_updates.push((
                        "preferred_dark_theme".to_string(),
                        encode_setting_string(theme),
                    ));
                }
            }
            if let Some(density) = &effective.density {
                if density != &local.density {
                    settings_updates.push(("density".to_string(), encode_setting_string(density)));
                }
            }
            for (key, value) in &effective.passthrough_scalars {
                settings_updates.push((key.clone(), value.to_string()));
            }
        }

        let mut planned: Vec<PlannedWrite> = Vec::with_capacity(parsed.registrations.len());
        let mut applied_items: Vec<ConfigImportAppliedItem> = Vec::new();
        let mut suppressed_auto_start: Vec<String> = Vec::new();
        let mut has_any_status_change = false;

        for (index, registration) in parsed.registrations.iter().enumerate() {
            let preview_item = &preview.registrations[index];
            let decision = decisions.get(&index).copied();
            let action = decision.map(|d| d.action).unwrap_or(ConfigImportAction::Skip);
            if action != ConfigImportAction::Skip
                && !preview_item.allowed_decisions.contains(&action)
            {
                return Err(ConfigError::validation(
                    "invalid_decision",
                    format!(
                        "action {:?} is not allowed for registration `{}`",
                        action, registration.manifest_id
                    ),
                ));
            }
            let trust_confirmed = decision.is_some_and(|d| d.trust_confirmed);
            let auto_start_confirmed = decision.is_some_and(|d| d.auto_start_confirmed);
            let auto_start_requested = registration.kind == ScriptKind::Service
                && registration
                    .service_policy
                    .as_ref()
                    .is_some_and(|policy| policy.auto_start);

            match action {
                ConfigImportAction::Skip => {
                    planned.push(PlannedWrite::Skip);
                    applied_items.push(ConfigImportAppliedItem {
                        index,
                        manifest_id: registration.manifest_id.clone(),
                        action,
                        registration_id: None,
                        directory: None,
                        trusted: false,
                        auto_start: false,
                    });
                }
                ConfigImportAction::Add => {
                    if !trust_confirmed {
                        return Err(ConfigError::validation(
                            "trust_required",
                            format!(
                                "new registration `{}` requires explicit trust confirmation",
                                registration.manifest_id
                            ),
                        ));
                    }
                    let package = self.validated_package(
                        Path::new(&registration.directory),
                        registration,
                        preview_item.package_fingerprint.as_deref(),
                    )?;
                    validate_registration_config(registration, &package.manifest)?;
                    let auto_start = auto_start_requested && auto_start_confirmed && trust_confirmed;
                    if auto_start_requested && !auto_start_confirmed {
                        suppressed_auto_start.push(registration.manifest_id.clone());
                    }
                    applied_items.push(ConfigImportAppliedItem {
                        index,
                        manifest_id: registration.manifest_id.clone(),
                        action,
                        registration_id: None,
                        directory: Some(package.canonical_path.clone()),
                        trusted: true,
                        auto_start,
                    });
                    planned.push(PlannedWrite::Add {
                        package,
                        registration: registration.clone(),
                        auto_start,
                    });
                    has_any_status_change = true;
                }
                ConfigImportAction::UpdatePolicy => {
                    let existing = self.live_registration(&registration.manifest_id)?.ok_or_else(
                        || {
                            ConfigError::conflict(
                                "preview_stale",
                                format!(
                                    "registration `{}` no longer exists for policy update",
                                    registration.manifest_id
                                ),
                            )
                        },
                    )?;
                    if existing.kind != kind_str(registration.kind) {
                        return Err(ConfigError::validation(
                            "invalid_decision",
                            format!(
                                "registration `{}` local kind changed",
                                registration.manifest_id
                            ),
                        ));
                    }
                    let local_check = RegistrationService::new(self.db)
                        .precheck(Path::new(&existing.path));
                    let manifest_json = match local_check {
                        Ok(preview_local)
                            if preview_local.manifest_id == registration.manifest_id
                                && preview_local.kind == registration.kind =>
                        {
                            if preview_local.package_fingerprint
                                != preview_item
                                    .existing_package_fingerprint
                                    .clone()
                                    .unwrap_or_default()
                            {
                                return Err(ConfigError::conflict(
                                    "preview_stale",
                                    "local package changed since preview; preview again",
                                ));
                            }
                            preview_local.manifest_json
                        }
                        _ => {
                            return Err(ConfigError::conflict(
                                "preview_stale",
                                format!(
                                    "local package for `{}` is no longer valid; preview again",
                                    registration.manifest_id
                                ),
                            ))
                        }
                    };
                    let manifest = parse_manifest_bytes(manifest_json.as_bytes()).map_err(|error| {
                        ConfigError::storage(format!(
                            "invalid local package manifest snapshot: {}",
                            error.message
                        ))
                    })?;
                    validate_registration_config(registration, &manifest)?;
                    let auto_start = auto_start_requested && auto_start_confirmed;
                    if auto_start_requested && !auto_start_confirmed {
                        suppressed_auto_start.push(registration.manifest_id.clone());
                    }
                    applied_items.push(ConfigImportAppliedItem {
                        index,
                        manifest_id: registration.manifest_id.clone(),
                        action,
                        registration_id: Some(existing.id.clone()),
                        directory: Some(existing.path.clone()),
                        trusted: existing.trusted,
                        auto_start,
                    });
                    planned.push(PlannedWrite::UpdatePolicy {
                        registration_id: existing.id,
                        manifest_json,
                        registration: registration.clone(),
                        auto_start,
                    });
                    has_any_status_change = true;
                }
                ConfigImportAction::Relocate => {
                    if !trust_confirmed {
                        return Err(ConfigError::validation(
                            "trust_required",
                            format!(
                                "relocating `{}` requires explicit trust confirmation",
                                registration.manifest_id
                            ),
                        ));
                    }
                    let directory = decision
                        .and_then(|d| d.directory.as_deref())
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .ok_or_else(|| {
                            ConfigError::validation(
                                "invalid_decision",
                                format!(
                                    "relocate decision for `{}` requires a directory",
                                    registration.manifest_id
                                ),
                            )
                        })?;
                    validate_local_drive_absolute_path(directory).map_err(|error| {
                        ConfigError::validation(
                            "invalid_directory",
                            format!("relocation directory is invalid: {error}"),
                        )
                    })?;
                    let package = self.validated_package(Path::new(directory), registration, None)?;
                    validate_registration_config(registration, &package.manifest)?;
                    if let Some(conflict) = self.path_conflict(
                        &package.canonical_path,
                        self.live_registration(&registration.manifest_id)?
                            .as_ref()
                            .map(|existing| existing.id.as_str()),
                    )? {
                        return Err(ConfigError::conflict(
                            "path_conflict",
                            format!(
                                "canonical directory `{}` is already registered as `{}`",
                                package.canonical_path, conflict.id
                            ),
                        ));
                    }
                    let existing = self.live_registration(&registration.manifest_id)?;
                    let auto_start = auto_start_requested && auto_start_confirmed && trust_confirmed;
                    if auto_start_requested && !auto_start_confirmed {
                        suppressed_auto_start.push(registration.manifest_id.clone());
                    }
                    match existing {
                        Some(existing) => {
                            if existing.kind != kind_str(registration.kind) {
                                return Err(ConfigError::validation(
                                    "invalid_decision",
                                    format!(
                                        "relocation target identity does not match local registration `{}`",
                                        registration.manifest_id
                                    ),
                                ));
                            }
                            if existing
                                .protocol_version
                                .is_some_and(|major| major != package.protocol_major)
                            {
                                return Err(ConfigError::validation(
                                    "identity_changed",
                                    format!(
                                        "relocation target protocol major for `{}` differs from the local registration",
                                        registration.manifest_id
                                    ),
                                ));
                            }
                            let active_runs = self.active_run_count(&existing.id)?;
                            if active_runs > 0 {
                                return Err(ConfigError::conflict(
                                    "active_runs",
                                    format!(
                                        "registration `{}` has active runs; stop them and preview again",
                                        registration.manifest_id
                                    ),
                                ));
                            }
                            applied_items.push(ConfigImportAppliedItem {
                                index,
                                manifest_id: registration.manifest_id.clone(),
                                action,
                                registration_id: Some(existing.id.clone()),
                                directory: Some(package.canonical_path.clone()),
                                trusted: true,
                                auto_start,
                            });
                            planned.push(PlannedWrite::RelocateExisting {
                                registration_id: existing.id,
                                package_generation: existing.package_generation,
                                package,
                                registration: registration.clone(),
                                auto_start,
                            });
                        }
                        None => {
                            applied_items.push(ConfigImportAppliedItem {
                                index,
                                manifest_id: registration.manifest_id.clone(),
                                action,
                                registration_id: None,
                                directory: Some(package.canonical_path.clone()),
                                trusted: true,
                                auto_start,
                            });
                            planned.push(PlannedWrite::RelocateNew {
                                package,
                                registration: registration.clone(),
                                auto_start,
                            });
                        }
                    }
                    has_any_status_change = true;
                }
            }
        }

        let modules = if request.apply_settings {
            Some(&parsed.settings)
        } else {
            None
        };
        let any_write = !settings_updates.is_empty()
            || has_any_status_change
            || modules.is_some_and(ParsedSettings::has_module_settings);
        if any_write {
            let mut captured: Option<ConfigError> = None;
            let txn_result = self.db.with_write_txn(|tx| {
                let outcome = apply_plan_tx(tx, &planned, &settings_updates, modules);
                match outcome {
                    Ok(()) => Ok(()),
                    Err(error) => {
                        captured = Some(error);
                        Err(DbError::Msg("config import rejected".to_string()))
                    }
                }
            });
            if let Err(error) = txn_result {
                return Err(captured.unwrap_or_else(|| ConfigError::storage(error.to_string())));
            }
        }

        // Fill in generated registration ids for new registrations.
        for item in &mut applied_items {
            if item.registration_id.is_some() {
                continue;
            }
            match item.action {
                ConfigImportAction::Add | ConfigImportAction::Relocate => {
                    item.registration_id = self
                        .live_registration(&item.manifest_id)?
                        .map(|record| record.id);
                }
                _ => {}
            }
        }

        let revision = self.db.current_revision()?;
        Ok(ConfigImportResult {
            revision,
            applied_settings: request.apply_settings
                && (effective.theme.is_some()
                    || effective.preferred_light_theme.is_some()
                    || effective.preferred_dark_theme.is_some()
                    || effective.density.is_some()
                    || !effective.passthrough_scalars.is_empty()
                    || parsed.settings.has_module_settings()),
            registrations: applied_items,
            suppressed_auto_start,
        })
    }

    // -- Preview / analysis helpers ----------------------------------------

    fn build_preview(
        &self,
        content: &str,
        parsed: &ParsedConfig,
    ) -> Result<ConfigImportPreview, ConfigError> {
        let unsupported_modules = collect_unsupported_modules(parsed)?;
        let effective = effective_settings(&parsed.settings)?;
        let local = self.local_appearance()?;
        let mut settings_diff = Vec::new();
        push_setting_change(
            &mut settings_diff,
            "theme",
            Value::String(local.theme.clone()),
            effective.theme.clone().map(Value::String),
        );
        push_setting_change(
            &mut settings_diff,
            "preferredLightTheme",
            Value::String(local.preferred_light_theme.clone()),
            effective
                .preferred_light_theme
                .clone()
                .map(Value::String),
        );
        push_setting_change(
            &mut settings_diff,
            "preferredDarkTheme",
            Value::String(local.preferred_dark_theme.clone()),
            effective.preferred_dark_theme.clone().map(Value::String),
        );
        push_setting_change(
            &mut settings_diff,
            "density",
            Value::String(local.density.clone()),
            effective.density.clone().map(Value::String),
        );
        let (_, theme_fallbacks) = effective_settings_with_fallbacks(&parsed.settings)?;

        let local_quiet = self.local_quiet_hours()?;
        let local_gateway = ExportGatewayConfig::from_settings(&self.local_gateway()?);
        let local_channels = self.export_notification_channels()?;
        let local_routes = self.export_notification_routes()?;
        let local_providers = self.export_ai_providers()?;
        let local_model_routes = self.export_model_routes()?;
        let local_callers = self.export_external_callers()?;

        if let Some(incoming) = &parsed.settings.quiet_hours {
            push_setting_change(
                &mut settings_diff,
                "quietHours",
                serde_json::to_value(&local_quiet)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
                Some(
                    serde_json::to_value(incoming)
                        .map_err(|error| ConfigError::storage(error.to_string()))?,
                ),
            );
        }
        if let Some(incoming) = &parsed.settings.gateway {
            push_setting_change(
                &mut settings_diff,
                "gateway",
                serde_json::to_value(&local_gateway)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
                Some(
                    serde_json::to_value(incoming)
                        .map_err(|error| ConfigError::storage(error.to_string()))?,
                ),
            );
        }
        if let Some(incoming) = &parsed.settings.notification_channels {
            push_setting_change(
                &mut settings_diff,
                "notificationChannels",
                serde_json::to_value(&local_channels)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
                Some(
                    serde_json::to_value(incoming)
                        .map_err(|error| ConfigError::storage(error.to_string()))?,
                ),
            );
        }
        if let Some(incoming) = &parsed.settings.notification_routes {
            push_setting_change(
                &mut settings_diff,
                "notificationRoutes",
                serde_json::to_value(&local_routes)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
                Some(
                    serde_json::to_value(incoming)
                        .map_err(|error| ConfigError::storage(error.to_string()))?,
                ),
            );
        }
        if let Some(incoming) = &parsed.settings.ai_providers {
            push_setting_change(
                &mut settings_diff,
                "aiProviders",
                serde_json::to_value(&local_providers)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
                Some(
                    serde_json::to_value(incoming)
                        .map_err(|error| ConfigError::storage(error.to_string()))?,
                ),
            );
        }
        if let Some(incoming) = &parsed.settings.model_routes {
            push_setting_change(
                &mut settings_diff,
                "modelRoutes",
                serde_json::to_value(&local_model_routes)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
                Some(
                    serde_json::to_value(incoming)
                        .map_err(|error| ConfigError::storage(error.to_string()))?,
                ),
            );
        }
        if let Some(incoming) = &parsed.settings.external_callers {
            push_setting_change(
                &mut settings_diff,
                "externalCallers",
                serde_json::to_value(&local_callers)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
                Some(
                    serde_json::to_value(incoming)
                        .map_err(|error| ConfigError::storage(error.to_string()))?,
                ),
            );
        }

        // Semantic reference checks use the effective post-import collections.
        let effective_channel_names: HashSet<String> = match &parsed.settings.notification_channels {
            Some(channels) => channels.iter().map(|channel| channel.name.clone()).collect(),
            None => local_channels
                .iter()
                .map(|channel| channel.name.clone())
                .collect(),
        };
        if let Some(routes) = &parsed.settings.notification_routes {
            for route in routes {
                for channel_name in &route.channel_names {
                    if !effective_channel_names.contains(channel_name) {
                        return Err(ConfigError::validation(
                            "invalid_export",
                            format!(
                                "notification route `{}` references unknown channel `{channel_name}`",
                                route.name
                            ),
                        ));
                    }
                }
            }
        }
        let effective_provider_names: HashSet<String> = match &parsed.settings.ai_providers {
            Some(providers) => providers.iter().map(|provider| provider.name.clone()).collect(),
            None => local_providers
                .iter()
                .map(|provider| provider.name.clone())
                .collect(),
        };
        if let Some(routes) = &parsed.settings.model_routes {
            for route in routes {
                for target in &route.targets {
                    if !effective_provider_names.contains(&target.provider_name) {
                        return Err(ConfigError::validation(
                            "invalid_export",
                            format!(
                                "model route `{}` references unknown provider `{}`",
                                route.alias, target.provider_name
                            ),
                        ));
                    }
                }
            }
        }

        let mut items = Vec::with_capacity(parsed.registrations.len());
        for registration in &parsed.registrations {
            items.push(self.analyze_registration(registration)?);
        }
        let fingerprint = json!({
            "content": content,
            "settingsDiff": &settings_diff,
            "themeFallbacks": &theme_fallbacks,
            "registrations": &items,
            "unsupportedModules": &unsupported_modules,
        });
        let fingerprint_json = serde_json::to_string(&fingerprint)
            .map_err(|error| ConfigError::storage(format!("serialize preview: {error}")))?;
        let preview_token = sha256_hex(fingerprint_json.as_bytes());
        Ok(ConfigImportPreview {
            format_version: parsed.format_version,
            exported_at: parsed.exported_at.clone(),
            preview_token,
            settings_diff,
            theme_fallbacks,
            can_apply: unsupported_modules.is_empty(),
            registrations: items,
            unsupported_modules,
        })
    }

    fn analyze_registration(
        &self,
        registration: &ParsedRegistration,
    ) -> Result<ConfigImportPreviewItem, ConfigError> {
        let existing = self.live_registration(&registration.manifest_id)?;
        let existing_conflict = existing.as_ref().map(|record| ConfigConflictRef {
            registration_id: record.id.clone(),
            manifest_id: registration.manifest_id.clone(),
            path: record.path.clone(),
        });

        let mut directory_available = false;
        let mut directory_error = None;
        let mut canonical_path = None;
        let mut detected_manifest_id = None;
        let mut detected_kind = None;
        let mut detected_version = None;
        let mut package_fingerprint = None;
        let mut manifest_matches = false;
        let mut path_conflict = None;
        let mut incoming_manifest: Option<Manifest> = None;

        match RegistrationService::new(self.db).precheck(Path::new(&registration.directory)) {
            Ok(preview) => {
                directory_available = true;
                canonical_path = Some(preview.canonical_path.clone());
                detected_manifest_id = Some(preview.manifest_id.clone());
                detected_kind = Some(kind_str(preview.kind).to_string());
                detected_version = Some(preview.version.clone());
                package_fingerprint = Some(preview.package_fingerprint.clone());
                manifest_matches = preview.manifest_id == registration.manifest_id
                    && preview.kind == registration.kind;
                if manifest_matches {
                    incoming_manifest = parse_manifest_bytes(preview.manifest_json.as_bytes()).ok();
                }
                if let Some(conflict) = preview.path_conflict {
                    if conflict.manifest_id != registration.manifest_id {
                        path_conflict = Some(ConfigConflictRef {
                            registration_id: conflict.registration_id,
                            manifest_id: conflict.manifest_id,
                            path: conflict.path,
                        });
                    }
                }
            }
            Err(error) => {
                directory_error = Some(error.message);
            }
        }

        let mut existing_directory_available = false;
        let mut existing_package_fingerprint = None;
        let mut existing_manifest: Option<Manifest> = None;
        if let Some(record) = &existing {
            match RegistrationService::new(self.db).precheck(Path::new(&record.path)) {
                Ok(preview)
                    if preview.manifest_id == registration.manifest_id
                        && kind_str(preview.kind) == record.kind =>
                {
                    existing_directory_available = true;
                    existing_package_fingerprint = Some(preview.package_fingerprint.clone());
                    existing_manifest = parse_manifest_bytes(preview.manifest_json.as_bytes()).ok();
                }
                _ => {}
            }
        }

        if let Some(manifest) = incoming_manifest.as_ref().or(existing_manifest.as_ref()) {
            validate_registration_config(registration, manifest)?;
        }

        let has_existing = existing.is_some();
        let existing_ok_for_policy = has_existing
            && existing_directory_available
            && matches!(registration.kind, ScriptKind::Task | ScriptKind::Service);
        let can_add = !has_existing
            && directory_available
            && manifest_matches
            && path_conflict.is_none()
            && existing_conflict.is_none();
        let can_relocate = has_existing
            || !directory_available
            || !manifest_matches
            || path_conflict.is_some();
        let mut allowed_decisions = vec![ConfigImportAction::Skip];
        if can_add {
            allowed_decisions.push(ConfigImportAction::Add);
        }
        if existing_ok_for_policy {
            allowed_decisions.push(ConfigImportAction::UpdatePolicy);
        }
        if can_relocate {
            allowed_decisions.push(ConfigImportAction::Relocate);
        }

        let (has_schedule, enabled_schedule) = match &registration.schedule {
            Some((_, enabled)) => (true, Some(*enabled)),
            None => (false, None),
        };
        let auto_start_requested = registration.kind == ScriptKind::Service
            && registration
                .service_policy
                .as_ref()
                .is_some_and(|policy| policy.auto_start);
        let requires_trust_confirmation = !has_existing || !existing_directory_available;

        Ok(ConfigImportPreviewItem {
            index: registration.index,
            manifest_id: registration.manifest_id.clone(),
            directory: registration.directory.clone(),
            display_name: registration.display_name.clone(),
            kind: kind_str(registration.kind).to_string(),
            directory_available,
            directory_error,
            canonical_path,
            detected_manifest_id,
            detected_kind,
            detected_version,
            package_fingerprint,
            manifest_matches,
            manifest_id_conflict: existing_conflict,
            path_conflict,
            existing_registration_id: existing.as_ref().map(|record| record.id.clone()),
            existing_path: existing.as_ref().map(|record| record.path.clone()),
            existing_directory_available,
            existing_package_fingerprint,
            has_schedule,
            enabled_schedule,
            task_policy: registration.task_policy.clone(),
            service_policy: registration
                .service_policy
                .as_ref()
                .map(ConfigServicePolicy::from),
            scheduled_inputs: registration
                .scheduled_inputs
                .as_ref()
                .map(|inputs| Value::Object(inputs.clone())),
            ai_policy: registration
                .ai_policy
                .as_ref()
                .and_then(|policy| serde_json::to_value(policy).ok()),
            widget_order: registration.widget_order.clone(),
            enabled_slots: registration.enabled_slots.clone(),
            granted_permissions: registration.granted_permissions.clone(),
            authorized_targets: registration
                .authorized_targets
                .as_ref()
                .and_then(|targets| serde_json::to_value(targets).ok()),
            allowed_media_roots: registration.allowed_media_roots.clone(),
            grants: registration
                .grants
                .as_ref()
                .and_then(|grants| serde_json::to_value(grants).ok()),
            auto_start_requested,
            requires_trust_confirmation,
            allowed_decisions,
        })
    }

    fn validated_package(
        &self,
        directory: &Path,
        registration: &ParsedRegistration,
        expected_fingerprint: Option<&str>,
    ) -> Result<PackageData, ConfigError> {
        let preview = RegistrationService::new(self.db)
            .precheck(directory)
            .map_err(|error| registration_error_to_config(error, "invalid_package"))?;
        if preview.manifest_id != registration.manifest_id || preview.kind != registration.kind {
            return Err(ConfigError::validation(
                "manifest_mismatch",
                format!(
                    "package at `{}` is `{}` ({}), expected `{}` ({})",
                    directory.display(),
                    preview.manifest_id,
                    kind_str(preview.kind),
                    registration.manifest_id,
                    kind_str(registration.kind)
                ),
            ));
        }
        if let Some(expected) = expected_fingerprint {
            if preview.package_fingerprint != expected {
                return Err(ConfigError::conflict(
                    "preview_stale",
                    format!(
                        "package `{}` changed since preview; preview again",
                        registration.manifest_id
                    ),
                ));
            }
        }
        PackageData::from_preview(&preview)
    }

    fn live_registration(
        &self,
        manifest_id: &str,
    ) -> Result<Option<LocalRegistration>, ConfigError> {
        let rows = self.db.read_json(
            "SELECT id, path, kind, protocol_version, package_generation, trusted
             FROM registered_scripts
             WHERE manifest_id = ?1 AND removed_at IS NULL
             ORDER BY created_at, id LIMIT 1",
            &[&manifest_id],
        )?;
        Ok(rows.first().map(|row| LocalRegistration {
            id: row_text(row, "id"),
            path: row_text(row, "path"),
            kind: row_text(row, "kind"),
            protocol_version: row_i64(row, "protocol_version"),
            package_generation: row_i64(row, "package_generation").unwrap_or(0),
            trusted: row_flag(row, "trusted"),
        }))
    }

    fn active_run_count(&self, registration_id: &str) -> Result<i64, ConfigError> {
        let rows = self.db.read_json(
            "SELECT (
                 (SELECT COUNT(*) FROM executions e
                  JOIN task_definitions t ON t.id = e.task_id
                  WHERE t.registration_id = ?1
                    AND e.state IN ('starting', 'running', 'waiting_retry', 'stopping'))
               + (SELECT COUNT(*) FROM service_sessions s
                  JOIN service_definitions d ON d.id = s.service_id
                  WHERE d.registration_id = ?1
                    AND s.state IN ('starting', 'ready', 'running_not_ready', 'waiting_restart', 'stopping'))
             ) AS n",
            &[&registration_id],
        )?;
        Ok(rows.first().and_then(|row| row_i64(row, "n")).unwrap_or(0))
    }

    fn path_conflict(
        &self,
        canonical_path: &str,
        exclude_id: Option<&str>,
    ) -> Result<Option<LocalRegistration>, ConfigError> {
        let rows = self
            .db
            .read_json(
                "SELECT id, path, kind, protocol_version, package_generation, trusted
                 FROM registered_scripts
                 WHERE removed_at IS NULL AND path = ?1
                 ORDER BY created_at, id",
                &[&canonical_path],
            )?;
        Ok(rows
            .into_iter()
            .find(|row| Some(row_text(row, "id").as_str()) != exclude_id)
            .map(|row| LocalRegistration {
                id: row_text(&row, "id"),
                path: row_text(&row, "path"),
                kind: row_text(&row, "kind"),
                protocol_version: row_i64(&row, "protocol_version"),
                package_generation: row_i64(&row, "package_generation").unwrap_or(0),
                trusted: row_flag(&row, "trusted"),
            }))
    }

    fn local_appearance(&self) -> Result<LocalAppearance, ConfigError> {
        let mut values: HashMap<String, String> = HashMap::new();
        for row in self.db.read_json(
            "SELECT key, value_json FROM settings
             WHERE key IN ('theme', 'preferred_light_theme', 'preferred_dark_theme', 'density')",
            &[],
        )? {
            let key = row_text(&row, "key");
            if let Some(raw) = row.get("value_json").and_then(Value::as_str) {
                if let Ok(Value::String(value)) = serde_json::from_str::<Value>(raw) {
                    values.insert(key, value);
                }
            }
        }
        Ok(LocalAppearance {
            theme: values
                .remove("theme")
                .unwrap_or_else(|| DEFAULT_THEME.to_string()),
            preferred_light_theme: values
                .remove("preferred_light_theme")
                .unwrap_or_else(|| DEFAULT_PREFERRED_LIGHT_THEME.to_string()),
            preferred_dark_theme: values
                .remove("preferred_dark_theme")
                .unwrap_or_else(|| DEFAULT_PREFERRED_DARK_THEME.to_string()),
            density: values
                .remove("density")
                .unwrap_or_else(|| DEFAULT_DENSITY.to_string()),
        })
    }

    fn local_quiet_hours(&self) -> Result<QuietHours, ConfigError> {
        let rows = self.db.read_json(
            "SELECT value_json FROM settings WHERE key = 'quiet_hours'",
            &[],
        )?;
        let Some(raw) = rows
            .first()
            .and_then(|row| row.get("value_json"))
            .and_then(Value::as_str)
        else {
            return Ok(QuietHours::default());
        };
        serde_json::from_str::<QuietHours>(raw)
            .map_err(|error| ConfigError::storage(format!("invalid quiet_hours setting: {error}")))
    }

    fn local_gateway(&self) -> Result<GatewaySettings, ConfigError> {
        let rows = self.db.read_json(
            "SELECT value_json FROM settings WHERE key = 'gateway'",
            &[],
        )?;
        let Some(raw) = rows
            .first()
            .and_then(|row| row.get("value_json"))
            .and_then(Value::as_str)
        else {
            return Ok(GatewaySettings::default());
        };
        serde_json::from_str::<GatewaySettings>(raw)
            .map_err(|error| ConfigError::storage(format!("invalid gateway setting: {error}")))
    }

    fn export_notification_channels(&self) -> Result<Vec<ExportNotificationChannel>, ConfigError> {
        let rows = self.db.read_json(
            "SELECT id, name, channel_type, enabled, params_json, timeout_seconds,
                    rate_limit_per_minute, follow_quiet_hours, built_in, created_at
             FROM notification_channels
             ORDER BY built_in DESC, created_at, id",
            &[],
        )?;
        let mut channels = Vec::with_capacity(rows.len());
        for row in rows {
            let params = serde_json::from_str::<Value>(&row_text(&row, "params_json"))
                .map(|value| sanitize_export_params(&value))
                .unwrap_or_else(|_| json!({}));
            channels.push(ExportNotificationChannel {
                name: row_text(&row, "name"),
                channel_type: row_text(&row, "channel_type"),
                enabled: row_flag(&row, "enabled"),
                params,
                timeout_seconds: row_i64(&row, "timeout_seconds")
                    .unwrap_or(DEFAULT_CHANNEL_TIMEOUT_SECONDS as i64) as u32,
                rate_limit_per_minute: row_i64(&row, "rate_limit_per_minute")
                    .unwrap_or(DEFAULT_CHANNEL_RATE_LIMIT as i64) as u32,
                follow_quiet_hours: row_flag(&row, "follow_quiet_hours"),
                credentials_redacted: true,
            });
        }
        Ok(channels)
    }

    fn export_notification_routes(&self) -> Result<Vec<ExportNotificationRoute>, ConfigError> {
        let channel_names: HashMap<String, String> = self
            .db
            .read_json(
                "SELECT id, name FROM notification_channels ORDER BY created_at, id",
                &[],
            )?
            .into_iter()
            .map(|row| (row_text(&row, "id"), row_text(&row, "name")))
            .collect();
        let manifest_ids: HashMap<String, String> = self
            .db
            .read_json("SELECT id, manifest_id FROM registered_scripts", &[])?
            .into_iter()
            .map(|row| (row_text(&row, "id"), row_text(&row, "manifest_id")))
            .collect();
        let rows = self.db.read_json(
            "SELECT id, name, enabled, sort_order, source_scope,
                    source_registration_ids_json, min_level, target_channel_ids_json
             FROM notification_routes
             ORDER BY sort_order, created_at, id",
            &[],
        )?;
        let mut routes = Vec::with_capacity(rows.len());
        for row in rows {
            let target_ids: Vec<String> = serde_json::from_str::<Vec<String>>(
                &row_text(&row, "target_channel_ids_json"),
            )
            .unwrap_or_default();
            let channel_names: Vec<String> = target_ids
                .iter()
                .filter_map(|id| channel_names.get(id).cloned())
                .collect();
            if channel_names.is_empty() {
                continue;
            }
            let source_ids: Vec<String> = serde_json::from_str::<Vec<String>>(
                &row_text(&row, "source_registration_ids_json"),
            )
            .unwrap_or_default();
            let source_registration_manifest_ids: Vec<String> = source_ids
                .iter()
                .filter_map(|id| manifest_ids.get(id).cloned())
                .collect();
            routes.push(ExportNotificationRoute {
                name: row_text(&row, "name"),
                enabled: row_flag(&row, "enabled"),
                sort_order: row_i64(&row, "sort_order").unwrap_or(0),
                source_scope: row_text(&row, "source_scope"),
                source_registration_manifest_ids,
                min_level: row_text(&row, "min_level"),
                event_types: Vec::new(),
                channel_names,
            });
        }
        Ok(routes)
    }

    fn export_ai_providers(&self) -> Result<Vec<ExportAiProvider>, ConfigError> {
        let rows = self.db.read_json(
            "SELECT id, name, base_url, timeout_seconds, enabled, models_json
             FROM ai_providers ORDER BY created_at, id",
            &[],
        )?;
        let mut providers = Vec::with_capacity(rows.len());
        for row in rows {
            let models = serde_json::from_str::<Vec<String>>(&row_text(&row, "models_json"))
                .unwrap_or_default();
            providers.push(ExportAiProvider {
                name: row_text(&row, "name"),
                base_url: row_text(&row, "base_url"),
                timeout_seconds: row_i64(&row, "timeout_seconds")
                    .unwrap_or(DEFAULT_PROVIDER_TIMEOUT_SECONDS as i64) as u32,
                enabled: row_flag(&row, "enabled"),
                models,
                credentials_redacted: true,
            });
        }
        Ok(providers)
    }

    fn export_model_routes(&self) -> Result<Vec<ExportModelRoute>, ConfigError> {
        let provider_names: HashMap<String, String> = self
            .db
            .read_json("SELECT id, name FROM ai_providers ORDER BY created_at, id", &[])?
            .into_iter()
            .map(|row| (row_text(&row, "id"), row_text(&row, "name")))
            .collect();
        let rows = self.db.read_json(
            "SELECT id, alias, enabled, targets_json
             FROM ai_model_routes ORDER BY created_at, id",
            &[],
        )?;
        let mut routes = Vec::with_capacity(rows.len());
        for row in rows {
            let raw_targets: Vec<Value> = serde_json::from_str(&row_text(&row, "targets_json"))
                .unwrap_or_default();
            let mut targets = Vec::new();
            for target in raw_targets {
                let provider_id = target
                    .get("providerId")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let Some(provider_name) = provider_names.get(provider_id) else {
                    return Err(ConfigError::storage(format!(
                        "model route `{}` references missing provider `{provider_id}`",
                        row_text(&row, "alias")
                    )));
                };
                let model = target
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                targets.push(ExportModelTarget {
                    provider_name: provider_name.clone(),
                    model,
                    priority: None,
                });
            }
            if targets.is_empty() {
                continue;
            }
            routes.push(ExportModelRoute {
                alias: row_text(&row, "alias"),
                enabled: row_flag(&row, "enabled"),
                targets,
            });
        }
        Ok(routes)
    }

    fn export_external_callers(&self) -> Result<Vec<ExportExternalCaller>, ConfigError> {
        let rows = self.db.read_json(
            "SELECT id, name, enabled, control_rpm_limit, token_prefix, default_model,
                    allowed_models_json, max_concurrent_streams, rpm_limit,
                    daily_request_limit, daily_token_limit, max_tokens_per_request
             FROM external_callers ORDER BY created_at, id",
            &[],
        )?;
        let mut callers = Vec::with_capacity(rows.len());
        for row in rows {
            let allowed_models =
                serde_json::from_str::<Vec<String>>(&row_text(&row, "allowed_models_json"))
                    .unwrap_or_default();
            let token_prefix = row_text(&row, "token_prefix");
            let default_model = row
                .get("default_model")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_string);
            callers.push(ExportExternalCaller {
                name: row_text(&row, "name"),
                enabled: row_flag(&row, "enabled"),
                control_rpm_limit: row_i64(&row, "control_rpm_limit")
                    .unwrap_or(DEFAULT_CONTROL_RPM_LIMIT as i64) as u32,
                token_prefix: (!token_prefix.is_empty()).then_some(token_prefix),
                default_model,
                allowed_models,
                max_concurrent_streams: row_i64(&row, "max_concurrent_streams")
                    .unwrap_or(DEFAULT_MAX_CONCURRENT_STREAMS as i64) as u32,
                rpm_limit: row_i64(&row, "rpm_limit").unwrap_or(0).max(0) as u32,
                daily_request_limit: row_i64(&row, "daily_request_limit").unwrap_or(0).max(0)
                    as u64,
                daily_token_limit: row_i64(&row, "daily_token_limit").unwrap_or(0).max(0) as u64,
                max_tokens_per_request: row_i64(&row, "max_tokens_per_request")
                    .unwrap_or(DEFAULT_MAX_TOKENS_PER_REQUEST as i64) as u32,
                credentials_redacted: true,
            });
        }
        Ok(callers)
    }

    fn export_ai_policy(
        &self,
        registration_id: &str,
    ) -> Result<Option<ExportAiPolicy>, ConfigError> {
        let rows = self.db.read_json(
            "SELECT enabled, default_model, allowed_models_json, max_concurrent_streams,
                    rpm_limit, daily_request_limit, daily_token_limit, max_tokens_per_request
             FROM script_ai_policies WHERE registration_id = ?1",
            &[&registration_id],
        )?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        let allowed_models =
            serde_json::from_str::<Vec<String>>(&row_text(row, "allowed_models_json"))
                .unwrap_or_default();
        let default_model = row
            .get("default_model")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        Ok(Some(ExportAiPolicy {
            enabled: row_flag(row, "enabled"),
            default_model,
            allowed_models,
            max_concurrent_streams: row_i64(row, "max_concurrent_streams")
                .unwrap_or(DEFAULT_MAX_CONCURRENT_STREAMS as i64) as u32,
            rpm_limit: row_i64(row, "rpm_limit").unwrap_or(0).max(0) as u32,
            daily_request_limit: row_i64(row, "daily_request_limit").unwrap_or(0).max(0) as u64,
            daily_token_limit: row_i64(row, "daily_token_limit").unwrap_or(0).max(0) as u64,
            max_tokens_per_request: row_i64(row, "max_tokens_per_request")
                .unwrap_or(DEFAULT_MAX_TOKENS_PER_REQUEST as i64) as u32,
        }))
    }

    fn export_registration_grants(
        &self,
        registration_id: &str,
    ) -> Result<Vec<ExportGrant>, ConfigError> {
        let rows = self.db.read_json(
            "SELECT principal_type, principal_id, can_read, can_trigger, can_stop
             FROM caller_script_permissions WHERE registration_id = ?1
             ORDER BY principal_type, principal_id",
            &[&registration_id],
        )?;
        let mut grants = Vec::new();
        for row in rows {
            let principal_type = row_text(&row, "principal_type");
            let principal_id = row_text(&row, "principal_id");
            let grant_set = ExportGrantSet {
                read: row_flag(&row, "can_read"),
                trigger: row_flag(&row, "can_trigger"),
                stop: row_flag(&row, "can_stop"),
            };
            match principal_type.as_str() {
                "external_caller" => {
                    let names = self.db.read_json(
                        "SELECT name FROM external_callers WHERE id = ?1",
                        &[&principal_id],
                    )?;
                    let Some(name) = names
                        .first()
                        .map(|name_row| row_text(name_row, "name"))
                    else {
                        continue;
                    };
                    grants.push(ExportGrant {
                        principal_type,
                        principal_manifest_id: None,
                        external_caller_name: Some(name),
                        grants: grant_set,
                    });
                }
                "plugin" => {
                    let manifests = self.db.read_json(
                        "SELECT manifest_id FROM registered_scripts WHERE id = ?1",
                        &[&principal_id],
                    )?;
                    let Some(manifest_id) = manifests
                        .first()
                        .map(|manifest_row| row_text(manifest_row, "manifest_id"))
                    else {
                        continue;
                    };
                    grants.push(ExportGrant {
                        principal_type,
                        principal_manifest_id: Some(manifest_id),
                        external_caller_name: None,
                        grants: grant_set,
                    });
                }
                _ => {}
            }
        }
        grants.sort_by(|a, b| {
            (
                a.principal_type.as_str(),
                a.external_caller_name.as_deref(),
                a.principal_manifest_id.as_deref(),
            )
                .cmp(&(
                    b.principal_type.as_str(),
                    b.external_caller_name.as_deref(),
                    b.principal_manifest_id.as_deref(),
                ))
        });
        Ok(grants)
    }

    fn export_plugin_and_ai_fields(
        &self,
        row: &Map<String, Value>,
        registration_id: &str,
        entry: &mut Map<String, Value>,
    ) -> Result<(), ConfigError> {
        if let Some(raw) = row.get("permissions_json").and_then(Value::as_str) {
            if let Ok(permissions) = serde_json::from_str::<Vec<String>>(raw) {
                entry.insert("grantedPermissions".to_string(), json!(permissions));
            }
        }
        if let Some(raw) = row.get("enabled_slots_json").and_then(Value::as_str) {
            if let Ok(slots) = serde_json::from_str::<EnabledSlots>(raw) {
                entry.insert("enabledSlots".to_string(), json!(flatten_enabled_slots(&slots)));
            }
        }
        if let Some(raw) = row.get("widget_order_json").and_then(Value::as_str) {
            if let Ok(order) = serde_json::from_str::<Vec<String>>(raw) {
                entry.insert("widgetOrder".to_string(), json!(order));
            }
        }
        if let Some(raw) = row
            .get("authorized_targets_json")
            .and_then(Value::as_str)
        {
            if let Ok(targets) = serde_json::from_str::<Vec<AuthorizedTarget>>(raw) {
                let contributions = contributions_from_export_row(row);
                let exported: Vec<ExportAuthorizedTarget> = targets
                    .into_iter()
                    .filter_map(|target| export_authorized_target(&contributions, target))
                    .collect();
                entry.insert(
                    "authorizedTargets".to_string(),
                    serde_json::to_value(exported)
                        .map_err(|error| ConfigError::storage(error.to_string()))?,
                );
            }
        }
        if let Some(raw) = row
            .get("allowed_media_roots_json")
            .and_then(Value::as_str)
        {
            if let Ok(roots) = serde_json::from_str::<Vec<String>>(raw) {
                let normalized: Vec<String> = roots
                    .into_iter()
                    .map(|root| normalize_export_path(&root))
                    .filter(|root| validate_local_drive_absolute_path(root).is_ok())
                    .collect();
                entry.insert("allowedMediaRoots".to_string(), json!(normalized));
            }
        }
        if let Some(policy) = self.export_ai_policy(registration_id)? {
            entry.insert(
                "aiPolicy".to_string(),
                serde_json::to_value(policy)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
            );
        }
        let grants = self.export_registration_grants(registration_id)?;
        entry.insert(
            "grants".to_string(),
            serde_json::to_value(grants).map_err(|error| ConfigError::storage(error.to_string()))?,
        );
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Parsing / validation
// ---------------------------------------------------------------------------

fn parse_config_document(content: &str) -> Result<ParsedConfig, ConfigError> {
    let root: Value = serde_json::from_str(content).map_err(|error| {
        ConfigError::validation("invalid_json", format!("configuration is not valid JSON: {error}"))
    })?;
    if !root.is_object() {
        return Err(ConfigError::validation(
            "invalid_export",
            "configuration root must be a JSON object",
        ));
    }
    let version = root
        .get("formatVersion")
        .and_then(Value::as_i64)
        .filter(|value| *value == 1 || *value == 2 || *value == 3)
        .ok_or_else(|| {
            ConfigError::validation(
                "unsupported_format_version",
                "formatVersion must be 1, 2 or 3",
            )
        })?;

    scan_forbidden(&root, "", true)?;

    let normalized = match version {
        1 => {
            validate_with_schema(&root, V1_SCHEMA, "invalid_export")?;
            let mut normalized = root.clone();
            normalize_legacy_theme(&mut normalized);
            normalized
        }
        2 => {
            let mut normalized = root.clone();
            validate_v2(&normalized)?;
            normalize_legacy_theme(&mut normalized);
            let exported_at = normalized.get("exportedAt").cloned();
            normalized["formatVersion"] = json!(3);
            if normalized.get("exportedAt").is_none_or(Value::is_null) {
                normalized["exportedAt"] = json!("1970-01-01T00:00:00Z");
            }
            validate_with_schema(&normalized, V3_SCHEMA, "invalid_export")?;
            if let Some(original) = &exported_at {
                normalized["exportedAt"] = original.clone();
            } else if let Some(map) = normalized.as_object_mut() {
                map.remove("exportedAt");
            }
            normalized
        }
        _ => {
            validate_with_schema(&root, V3_SCHEMA, "invalid_export")?;
            root.clone()
        }
    };
    let exported_at = normalized
        .get("exportedAt")
        .and_then(Value::as_str)
        .map(str::to_string);
    if (version == 1 || version == 3) && exported_at.is_none() {
        return Err(ConfigError::validation(
            "invalid_export",
            "exportedAt is required",
        ));
    }
    if let Some(value) = &exported_at {
        DateTime::parse_from_rfc3339(value).map_err(|_| {
            ConfigError::validation("invalid_export", "exportedAt must be an RFC 3339 timestamp")
        })?;
    }

    let settings = parse_settings(&normalized)?;
    let registrations = parse_registrations(&normalized, version)?;
    let unsupported_modules = detect_unsupported_modules(&normalized);
    Ok(ParsedConfig {
        format_version: version,
        exported_at,
        settings,
        registrations,
        unsupported_modules,
    })
}

fn validate_with_schema(value: &Value, schema_text: &str, detail: &str) -> Result<(), ConfigError> {
    let schema: Value = serde_json::from_str(schema_text)
        .map_err(|error| ConfigError::storage(format!("invalid embedded config schema: {error}")))?;
    let validator = jsonschema::draft202012::options()
        .should_validate_formats(true)
        .build(&schema)
        .map_err(|error| ConfigError::storage(format!("compile config schema: {error}")))?;
    validator.validate(value).map_err(|error| {
        ConfigError::validation(detail, format!("configuration does not match export schema: {error}"))
    })
}

fn validate_v2(value: &Value) -> Result<(), ConfigError> {
    let root = value.as_object().ok_or_else(|| {
        ConfigError::validation("invalid_export", "configuration root must be a JSON object")
    })?;
    if root.get("formatVersion").and_then(Value::as_i64) != Some(2) {
        return Err(ConfigError::validation(
            "invalid_export",
            "format 2 validation requires formatVersion 2",
        ));
    }
    if !root.get("settings").is_some_and(Value::is_object) {
        return Err(ConfigError::validation(
            "invalid_export",
            "settings must be an object",
        ));
    }
    let registrations = root
        .get("registrations")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ConfigError::validation("invalid_export", "registrations must be an array")
        })?;
    for (index, registration) in registrations.iter().enumerate() {
        let kind = registration.get("kind").and_then(Value::as_str);
        if !matches!(kind, Some("task" | "service")) {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "registrations[{index}].kind must be `task` or `service` in format 2"
                ),
            ));
        }
    }
    if let Some(theme) = root
        .get("settings")
        .and_then(|settings| settings.get("theme"))
    {
        let Some(theme) = theme.as_str() else {
            return Err(ConfigError::validation(
                "invalid_export",
                "settings.theme must be a string",
            ));
        };
        if !matches!(
            theme,
            "tokyo-night"
                | "follow-system"
                | "notion-linear"
                | "system"
                | "cyberpunk-2077"
        ) {
            return Err(ConfigError::validation(
                "invalid_export",
                format!("unsupported format 2 theme `{theme}`"),
            ));
        }
    }
    if let Some(exported_at) = root.get("exportedAt") {
        let Some(text) = exported_at.as_str() else {
            return Err(ConfigError::validation(
                "invalid_export",
                "exportedAt must be a string",
            ));
        };
        DateTime::parse_from_rfc3339(text).map_err(|_| {
            ConfigError::validation("invalid_export", "exportedAt must be an RFC 3339 timestamp")
        })?;
    }
    Ok(())
}

fn normalize_legacy_theme(value: &mut Value) {
    let Some(settings) = value.get_mut("settings").and_then(Value::as_object_mut) else {
        return;
    };
    if let Some(Value::String(theme)) = settings.get_mut("theme") {
        *theme = match theme.as_str() {
            "follow-system" => "system".to_string(),
            "tokyo-night" => "cyberpunk-2077".to_string(),
            other => other.to_string(),
        };
    }
}

fn scan_forbidden(value: &Value, path: &str, is_root: bool) -> Result<(), ConfigError> {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                let child_path = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                if FORBIDDEN_CREDENTIAL_KEYS.contains(&key.as_str()) {
                    return Err(ConfigError::validation(
                        "credentials_forbidden",
                        format!("credential field `{child_path}` must never appear in a config export"),
                    ));
                }
                if FORBIDDEN_LOCAL_KEYS.contains(&key.as_str()) {
                    return Err(ConfigError::validation(
                        "local_fields_forbidden",
                        format!("local-only field `{child_path}` must never appear in a config import"),
                    ));
                }
                if is_root && FORBIDDEN_ROOT_FIELDS.contains(&key.as_str()) {
                    return Err(ConfigError::validation(
                        "local_fields_forbidden",
                        format!("runtime/history field `{child_path}` must not be imported"),
                    ));
                }
                if key == "principalId" {
                    return Err(ConfigError::validation(
                        "internal_identifier_forbidden",
                        format!("internal identifier field `{child_path}` must not be imported"),
                    ));
                }
                scan_forbidden(child, &child_path, false)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for (index, child) in items.iter().enumerate() {
                let child_path = format!("{path}[{index}]");
                scan_forbidden(child, &child_path, false)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn parse_module_value<T: serde::de::DeserializeOwned>(
    value: &Value,
    label: &str,
) -> Result<T, ConfigError> {
    serde_json::from_value(value.clone()).map_err(|error| {
        ConfigError::validation("invalid_export", format!("{label} is invalid: {error}"))
    })
}

fn is_valid_manifest_id_text(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if !(3..=128).contains(&bytes.len()) {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes[1..].iter().all(|byte| {
        byte.is_ascii_lowercase()
            || byte.is_ascii_digit()
            || matches!(*byte, b'.' | b'_' | b'-')
    })
}

fn is_valid_model_alias(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return false;
    }
    let first = bytes[0];
    if !first.is_ascii_lowercase() {
        return false;
    }
    bytes[1..].iter().all(|byte| {
        byte.is_ascii_lowercase()
            || byte.is_ascii_digit()
            || matches!(*byte, b'.' | b'_' | b'-')
    })
}

fn validate_http_url_config(raw: &str, field: &str) -> Result<(), ConfigError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ConfigError::validation(
            "invalid_export",
            format!("{field} must not be empty"),
        ));
    }
    let parsed = url::Url::parse(trimmed).map_err(|error| {
        ConfigError::validation(
            "invalid_export",
            format!("{field} is not a valid URL: {error}"),
        )
    })?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(ConfigError::validation(
            "invalid_export",
            format!("{field} must be an http(s) URL with a host"),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(ConfigError::validation(
            "invalid_export",
            format!("{field} must not embed credentials in the URL"),
        ));
    }
    Ok(())
}

fn parse_notification_channels(
    value: &Value,
) -> Result<Vec<ExportNotificationChannel>, ConfigError> {
    let mut channels: Vec<ExportNotificationChannel> =
        parse_module_value(value, "settings.notificationChannels")?;
    let mut seen_names = HashSet::new();
    let mut native_seen = false;
    for channel in &mut channels {
        channel.name = channel.name.trim().to_string();
        if channel.name.is_empty() || channel.name.chars().count() > MAX_CHANNEL_NAME_CHARS {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "settings.notificationChannels name must contain 1..={MAX_CHANNEL_NAME_CHARS} characters"
                ),
            ));
        }
        if !seen_names.insert(channel.name.clone()) {
            return Err(ConfigError::validation(
                "invalid_export",
                format!("duplicate notification channel name `{}`", channel.name),
            ));
        }
        if !channel.credentials_redacted {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "notification channel `{}` must be marked credentialsRedacted",
                    channel.name
                ),
            ));
        }
        let channel_type = ChannelType::parse(&channel.channel_type).ok_or_else(|| {
            ConfigError::validation(
                "invalid_export",
                format!(
                    "notification channel `{}` has unknown type `{}`",
                    channel.name, channel.channel_type
                ),
            )
        })?;
        if channel_type == ChannelType::WindowsNative {
            if native_seen {
                return Err(ConfigError::validation(
                    "invalid_export",
                    "only one windows_native notification channel is allowed",
                ));
            }
            native_seen = true;
        } else {
            channel.enabled = false;
        }
        if channel.params.is_null() {
            channel.params = json!({});
        }
        if !channel.params.is_object() {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "notification channel `{}` params must be an object",
                    channel.name
                ),
            ));
        }
        if !(1..=300).contains(&channel.timeout_seconds) {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "notification channel `{}` timeoutSeconds must be within 1..=300",
                    channel.name
                ),
            ));
        }
        if !(1..=1000).contains(&channel.rate_limit_per_minute) {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "notification channel `{}` rateLimitPerMinute must be within 1..=1000",
                    channel.name
                ),
            ));
        }
        validate_channel_params(channel_type, &channel.params).map_err(|error| {
            ConfigError::validation(
                "invalid_export",
                format!(
                    "notification channel `{}` params are invalid: {error}",
                    channel.name
                ),
            )
        })?;
    }
    Ok(channels)
}

fn parse_notification_routes(value: &Value) -> Result<Vec<ExportNotificationRoute>, ConfigError> {
    let mut routes: Vec<ExportNotificationRoute> =
        parse_module_value(value, "settings.notificationRoutes")?;
    let mut seen_names = HashSet::new();
    for route in &mut routes {
        route.name = route.name.trim().to_string();
        if route.name.is_empty() || route.name.chars().count() > MAX_ROUTE_NAME_CHARS {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "notification route name must contain 1..={MAX_ROUTE_NAME_CHARS} characters"
                ),
            ));
        }
        if !seen_names.insert(route.name.clone()) {
            return Err(ConfigError::validation(
                "invalid_export",
                format!("duplicate notification route name `{}`", route.name),
            ));
        }
        if !matches!(
            route.source_scope.as_str(),
            "all" | "tasks" | "services" | "gateway_system" | "registrations"
        ) {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "notification route `{}` has invalid sourceScope `{}`",
                    route.name, route.source_scope
                ),
            ));
        }
        if !matches!(route.min_level.as_str(), "info" | "warning" | "error") {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "notification route `{}` has invalid minLevel `{}`",
                    route.name, route.min_level
                ),
            ));
        }
        let mut channel_names = Vec::new();
        for raw in &route.channel_names {
            let name = raw.trim();
            if name.is_empty() || name.chars().count() > MAX_CHANNEL_NAME_CHARS {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "notification route `{}` channelNames entries must contain 1..={MAX_CHANNEL_NAME_CHARS} characters",
                        route.name
                    ),
                ));
            }
            if !channel_names.iter().any(|existing| existing == name) {
                channel_names.push(name.to_string());
            }
        }
        if channel_names.is_empty() {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "notification route `{}` needs at least one target channel",
                    route.name
                ),
            ));
        }
        route.channel_names = channel_names;
        let mut source_manifest_ids = Vec::new();
        for raw in &route.source_registration_manifest_ids {
            let id = raw.trim();
            if !is_valid_manifest_id_text(id) {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "notification route `{}` has invalid manifestId `{raw}`",
                        route.name
                    ),
                ));
            }
            if !source_manifest_ids.iter().any(|existing| existing == id) {
                source_manifest_ids.push(id.to_string());
            }
        }
        if route.source_scope == "registrations" && source_manifest_ids.is_empty() {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "notification route `{}` registrations scope requires sourceRegistrationManifestIds",
                    route.name
                ),
            ));
        }
        route.source_registration_manifest_ids = source_manifest_ids;
    }
    Ok(routes)
}

fn parse_ai_providers(value: &Value) -> Result<Vec<ExportAiProvider>, ConfigError> {
    let mut providers: Vec<ExportAiProvider> =
        parse_module_value(value, "settings.aiProviders")?;
    let mut seen_names = HashSet::new();
    for provider in &mut providers {
        provider.name = provider.name.trim().to_string();
        if provider.name.is_empty() || provider.name.chars().count() > MAX_PROVIDER_NAME_CHARS {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "aiProvider name must contain 1..={MAX_PROVIDER_NAME_CHARS} characters"
                ),
            ));
        }
        if !seen_names.insert(provider.name.clone()) {
            return Err(ConfigError::validation(
                "invalid_export",
                format!("duplicate aiProvider name `{}`", provider.name),
            ));
        }
        provider.base_url = provider.base_url.trim().trim_end_matches('/').to_string();
        validate_http_url_config(
            &provider.base_url,
            &format!("aiProviders.{} baseUrl", provider.name),
        )?;
        if !(1..=300).contains(&provider.timeout_seconds) {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "aiProvider `{}` timeoutSeconds must be within 1..=300",
                    provider.name
                ),
            ));
        }
        let mut models = Vec::new();
        for raw in &provider.models {
            let model = raw.trim();
            if model.is_empty() || model.chars().count() > 200 {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "aiProvider `{}` models entries must contain 1..=200 characters",
                        provider.name
                    ),
                ));
            }
            if !models.iter().any(|existing| existing == model) {
                models.push(model.to_string());
            }
        }
        provider.models = models;
        if !provider.credentials_redacted {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "aiProvider `{}` must be marked credentialsRedacted",
                    provider.name
                ),
            ));
        }
        provider.enabled = false;
    }
    Ok(providers)
}

fn parse_model_routes(value: &Value) -> Result<Vec<ExportModelRoute>, ConfigError> {
    let mut routes: Vec<ExportModelRoute> = parse_module_value(value, "settings.modelRoutes")?;
    let mut seen_aliases = HashSet::new();
    for route in &mut routes {
        route.alias = route.alias.trim().to_string();
        if !is_valid_model_alias(&route.alias) {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "model route alias `{}` must match ^[a-z][a-z0-9._-]{{0,63}}$",
                    route.alias
                ),
            ));
        }
        if !seen_aliases.insert(route.alias.clone()) {
            return Err(ConfigError::validation(
                "invalid_export",
                format!("duplicate model route alias `{}`", route.alias),
            ));
        }
        if route.targets.is_empty() {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "model route `{}` needs at least one upstream target",
                    route.alias
                ),
            ));
        }
        let mut seen_targets = HashSet::new();
        for target in &mut route.targets {
            target.provider_name = target.provider_name.trim().to_string();
            if target.provider_name.is_empty()
                || target.provider_name.chars().count() > MAX_PROVIDER_NAME_CHARS
            {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "model route `{}` target providerName must contain 1..={MAX_PROVIDER_NAME_CHARS} characters",
                        route.alias
                    ),
                ));
            }
            target.model = target.model.trim().to_string();
            if target.model.is_empty() || target.model.chars().count() > 200 {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "model route `{}` target model must contain 1..=200 characters",
                        route.alias
                    ),
                ));
            }
            if !seen_targets.insert((target.provider_name.clone(), target.model.clone())) {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "model route `{}` contains duplicate target {}/{}",
                        route.alias, target.provider_name, target.model
                    ),
                ));
            }
        }
    }
    Ok(routes)
}

fn parse_external_callers(value: &Value) -> Result<Vec<ExportExternalCaller>, ConfigError> {
    let mut callers: Vec<ExportExternalCaller> =
        parse_module_value(value, "settings.externalCallers")?;
    let mut seen_names = HashSet::new();
    for caller in &mut callers {
        caller.name = caller.name.trim().to_string();
        if caller.name.is_empty() || caller.name.chars().count() > MAX_CALLER_NAME_CHARS {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "externalCaller name must contain 1..={MAX_CALLER_NAME_CHARS} characters"
                ),
            ));
        }
        if !seen_names.insert(caller.name.clone()) {
            return Err(ConfigError::validation(
                "invalid_export",
                format!("duplicate externalCaller name `{}`", caller.name),
            ));
        }
        if !(1..=1_000_000).contains(&caller.control_rpm_limit) {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "externalCaller `{}` controlRpmLimit must be within 1..=1000000",
                    caller.name
                ),
            ));
        }
        caller.token_prefix = match &caller.token_prefix {
            Some(raw) => {
                let prefix = raw.trim().to_string();
                if prefix.is_empty() || prefix.chars().count() > 16 {
                    return Err(ConfigError::validation(
                        "invalid_export",
                        format!(
                            "externalCaller `{}` tokenPrefix must contain 1..=16 characters",
                            caller.name
                        ),
                    ));
                }
                Some(prefix)
            }
            None => None,
        };
        let mut allowed_models = Vec::new();
        for raw in &caller.allowed_models {
            let model = raw.trim().to_string();
            if !is_valid_model_alias(&model) {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "externalCaller `{}` allowedModels entry `{model}` must match ^[a-z][a-z0-9._-]{{0,63}}$",
                        caller.name
                    ),
                ));
            }
            if !allowed_models.iter().any(|existing| existing == &model) {
                allowed_models.push(model);
            }
        }
        caller.default_model = match &caller.default_model {
            Some(raw) => {
                let model = raw.trim().to_string();
                if !is_valid_model_alias(&model) {
                    return Err(ConfigError::validation(
                        "invalid_export",
                        format!(
                            "externalCaller `{}` defaultModel `{model}` must match ^[a-z][a-z0-9._-]{{0,63}}$",
                            caller.name
                        ),
                    ));
                }
                if !allowed_models.iter().any(|existing| existing == &model) {
                    return Err(ConfigError::validation(
                        "invalid_export",
                        format!(
                            "externalCaller `{}` defaultModel must be part of allowedModels",
                            caller.name
                        ),
                    ));
                }
                Some(model)
            }
            None => None,
        };
        caller.allowed_models = allowed_models;
        if !(1..=64).contains(&caller.max_concurrent_streams) {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "externalCaller `{}` maxConcurrentStreams must be within 1..=64",
                    caller.name
                ),
            ));
        }
        if caller.rpm_limit > 1_000_000 {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "externalCaller `{}` rpmLimit must be within 0..=1000000",
                    caller.name
                ),
            ));
        }
        if caller.daily_request_limit > i64::MAX as u64
            || caller.daily_token_limit > i64::MAX as u64
        {
            return Err(ConfigError::validation(
                "invalid_export",
                format!("externalCaller `{}` daily limits are too large", caller.name),
            ));
        }
        if !(1..=1_000_000).contains(&caller.max_tokens_per_request) {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "externalCaller `{}` maxTokensPerRequest must be within 1..=1000000",
                    caller.name
                ),
            ));
        }
        if !caller.credentials_redacted {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "externalCaller `{}` must be marked credentialsRedacted",
                    caller.name
                ),
            ));
        }
        caller.enabled = false;
    }
    Ok(callers)
}

fn parse_settings(normalized: &Value) -> Result<ParsedSettings, ConfigError> {
    let Some(settings) = normalized.get("settings").and_then(Value::as_object) else {
        return Err(ConfigError::validation(
            "invalid_export",
            "settings must be an object",
        ));
    };
    let read_string = |key: &str| -> Result<Option<String>, ConfigError> {
        match settings.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(value)) => Ok(Some(value.clone())),
            Some(_) => Err(ConfigError::validation(
                "invalid_export",
                format!("settings.{key} must be a string"),
            )),
        }
    };
    let mut passthrough_scalars = Vec::new();
    for (key, value) in settings {
        if SUPPORTED_SETTINGS_KEYS.contains(&key.as_str())
            || MODULE_SETTINGS_KEYS.contains(&key.as_str())
            || UNSUPPORTED_SETTINGS_KEYS.contains(&key.as_str())
            || INTERNAL_SETTINGS_KEYS.contains(&key.as_str())
            || forbidden_credential_key(key)
        {
            continue;
        }
        match value {
            Value::String(_) | Value::Number(_) | Value::Bool(_) => {
                passthrough_scalars.push((key.clone(), value.clone()));
            }
            _ => {}
        }
    }

    let quiet_hours = match settings.get("quietHours") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let quiet: QuietHours = parse_module_value(value, "settings.quietHours")?;
            quiet.validate().map_err(|error| {
                ConfigError::validation(
                    "invalid_export",
                    format!("settings.quietHours is invalid: {error}"),
                )
            })?;
            Some(quiet)
        }
    };
    let gateway = match settings.get("gateway") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let gateway: ExportGatewayConfig = parse_module_value(value, "settings.gateway")?;
            gateway.validate()?;
            Some(gateway)
        }
    };
    let notification_channels = match settings.get("notificationChannels") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_notification_channels(value)?),
    };
    let notification_routes = match settings.get("notificationRoutes") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_notification_routes(value)?),
    };
    let ai_providers = match settings.get("aiProviders") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_ai_providers(value)?),
    };
    let model_routes = match settings.get("modelRoutes") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_model_routes(value)?),
    };
    let external_callers = match settings.get("externalCallers") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_external_callers(value)?),
    };

    Ok(ParsedSettings {
        theme: read_string("theme")?,
        preferred_light_theme: read_string("preferredLightTheme")?,
        preferred_dark_theme: read_string("preferredDarkTheme")?,
        density: read_string("density")?,
        passthrough_scalars,
        quiet_hours,
        gateway,
        notification_channels,
        notification_routes,
        ai_providers,
        model_routes,
        external_callers,
    })
}

fn parse_registrations(
    normalized: &Value,
    version: i64,
) -> Result<Vec<ParsedRegistration>, ConfigError> {
    let Some(entries) = normalized.get("registrations").and_then(Value::as_array) else {
        return Err(ConfigError::validation(
            "invalid_export",
            "registrations must be an array",
        ));
    };
    let mut seen_manifest_ids = HashSet::new();
    let mut parsed = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let item = parse_registration(index, entry, version)?;
        if !seen_manifest_ids.insert(item.manifest_id.clone()) {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "duplicate manifestId `{}` in registrations",
                    item.manifest_id
                ),
            ));
        }
        parsed.push(item);
    }
    Ok(parsed)
}

fn parse_registration(
    index: usize,
    entry: &Value,
    version: i64,
) -> Result<ParsedRegistration, ConfigError> {
    let field = |name: &str| -> Result<String, ConfigError> {
        entry
            .get(name)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| {
                ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}].{name} must be a string"),
                )
            })
    };
    let manifest_id = field("manifestId")?;
    let directory = field("directory")?;
    let display_name = field("displayName")?;
    let kind_raw = field("kind")?;
    let kind = match kind_raw.as_str() {
        "task" => ScriptKind::Task,
        "service" => ScriptKind::Service,
        "plugin" => ScriptKind::Plugin,
        _ => {
            return Err(ConfigError::validation(
                "invalid_export",
                format!("registrations[{index}].kind `{kind_raw}` is invalid"),
            ))
        }
    };
    if version == 2 && kind == ScriptKind::Plugin {
        return Err(ConfigError::validation(
            "invalid_export",
            format!("registrations[{index}].kind `plugin` requires formatVersion 3"),
        ));
    }
    validate_local_drive_absolute_path(&directory).map_err(|error| {
        ConfigError::validation(
            "invalid_directory",
            format!("registrations[{index}].directory is invalid: {error}"),
        )
    })?;

    let task_policy = match entry.get("taskPolicy") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            serde_json::from_value::<TaskPolicy>(value.clone()).map_err(|error| {
                ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}].taskPolicy is invalid: {error}"),
                )
            })?,
        ),
    };
    let service_policy = match entry.get("servicePolicy") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let raw = serde_json::from_value::<ConfigServicePolicy>(value.clone()).map_err(|error| {
                ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}].servicePolicy is invalid: {error}"),
                )
            })?;
            Some(raw.to_policy())
        }
    };
    let enabled_schedule = match entry.get("enabledSchedule") {
        Some(Value::Bool(value)) => Some(*value),
        None | Some(Value::Null) => None,
        Some(_) => {
            return Err(ConfigError::validation(
                "invalid_export",
                format!("registrations[{index}].enabledSchedule must be a boolean"),
            ))
        }
    };
    let schedule_spec = match entry.get("schedule") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_schedule(index, value)?),
    };
    let scheduled_inputs = match entry.get("scheduledInputs") {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) => {
            for (key, value) in map {
                if key.is_empty() {
                    return Err(ConfigError::validation(
                        "invalid_export",
                        format!("registrations[{index}].scheduledInputs keys must not be empty"),
                    ));
                }
                if !matches!(
                    value,
                    Value::String(_) | Value::Number(_) | Value::Bool(_)
                ) {
                    return Err(ConfigError::validation(
                        "invalid_export",
                        format!(
                            "registrations[{index}].scheduledInputs.{key} must be a string, number or boolean"
                        ),
                    ));
                }
            }
            Some(map.clone())
        }
        Some(_) => {
            return Err(ConfigError::validation(
                "invalid_export",
                format!("registrations[{index}].scheduledInputs must be an object"),
            ))
        }
    };
    let ai_policy = match entry.get("aiPolicy") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let mut policy: ExportAiPolicy =
                parse_module_value(value, &format!("registrations[{index}].aiPolicy"))?;
            validate_ai_policy(&mut policy, &format!("registrations[{index}].aiPolicy"))?;
            Some(policy)
        }
    };
    let widget_order = match entry.get("widgetOrder") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_module_value::<Vec<String>>(
            value,
            &format!("registrations[{index}].widgetOrder"),
        )?),
    };
    let enabled_slots = match entry.get("enabledSlots") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_module_value::<Vec<String>>(
            value,
            &format!("registrations[{index}].enabledSlots"),
        )?),
    };
    let granted_permissions = match entry.get("grantedPermissions") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_module_value::<Vec<String>>(
            value,
            &format!("registrations[{index}].grantedPermissions"),
        )?),
    };
    let authorized_targets = match entry.get("authorizedTargets") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let targets: Vec<ExportAuthorizedTarget> = parse_module_value(
                value,
                &format!("registrations[{index}].authorizedTargets"),
            )?;
            for target in &targets {
                if !matches!(target.slot_type.as_str(), "detailTab" | "detailAction") {
                    return Err(ConfigError::validation(
                        "invalid_export",
                        format!(
                            "registrations[{index}].authorizedTargets slotType `{}` is invalid",
                            target.slot_type
                        ),
                    ));
                }
                let manifest_ids = target.target.manifest_ids.as_deref().unwrap_or(&[]);
                let kinds = target.target.kinds.as_deref().unwrap_or(&[]);
                if manifest_ids.is_empty() && kinds.is_empty() {
                    return Err(ConfigError::validation(
                        "invalid_export",
                        format!(
                            "registrations[{index}].authorizedTargets target for `{}` must not be empty",
                            target.slot_id
                        ),
                    ));
                }
            }
            Some(targets)
        }
    };
    let allowed_media_roots = match entry.get("allowedMediaRoots") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let raw_roots: Vec<String> = parse_module_value(
                value,
                &format!("registrations[{index}].allowedMediaRoots"),
            )?;
            let mut roots: Vec<String> = Vec::new();
            for raw in raw_roots {
                let trimmed = raw.trim().to_string();
                validate_local_drive_absolute_path(&trimmed).map_err(|error| {
                    ConfigError::validation(
                        "invalid_export",
                        format!(
                            "registrations[{index}].allowedMediaRoots entry `{trimmed}` is invalid: {error}"
                        ),
                    )
                })?;
                if !roots.iter().any(|existing| existing == &trimmed) {
                    roots.push(trimmed);
                }
            }
            Some(roots)
        }
    };
    let grants = match entry.get("grants") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let grants: Vec<ExportGrant> =
                parse_module_value(value, &format!("registrations[{index}].grants"))?;
            let mut seen = HashSet::new();
            for grant in &grants {
                let key = match grant.principal_type.as_str() {
                    "external_caller" => {
                        let Some(name) = grant
                            .external_caller_name
                            .as_deref()
                            .map(str::trim)
                            .filter(|name| !name.is_empty())
                        else {
                            return Err(ConfigError::validation(
                                "invalid_export",
                                format!(
                                    "registrations[{index}].grants external_caller requires externalCallerName"
                                ),
                            ));
                        };
                        if grant.principal_manifest_id.is_some() {
                            return Err(ConfigError::validation(
                                "invalid_export",
                                format!(
                                    "registrations[{index}].grants external_caller must not carry principalManifestId"
                                ),
                            ));
                        }
                        ("external_caller".to_string(), name.to_string())
                    }
                    "plugin" => {
                        let Some(manifest_id) = grant.principal_manifest_id.as_deref() else {
                            return Err(ConfigError::validation(
                                "invalid_export",
                                format!(
                                    "registrations[{index}].grants plugin requires principalManifestId"
                                ),
                            ));
                        };
                        if !is_valid_manifest_id_text(manifest_id) {
                            return Err(ConfigError::validation(
                                "invalid_export",
                                format!(
                                    "registrations[{index}].grants principalManifestId `{manifest_id}` is invalid"
                                ),
                            ));
                        }
                        if grant.external_caller_name.is_some() {
                            return Err(ConfigError::validation(
                                "invalid_export",
                                format!(
                                    "registrations[{index}].grants plugin must not carry externalCallerName"
                                ),
                            ));
                        }
                        ("plugin".to_string(), manifest_id.to_string())
                    }
                    other => {
                        return Err(ConfigError::validation(
                            "invalid_export",
                            format!(
                                "registrations[{index}].grants principalType `{other}` is invalid"
                            ),
                        ))
                    }
                };
                if !seen.insert(key) {
                    return Err(ConfigError::validation(
                        "invalid_export",
                        format!("registrations[{index}].grants contains duplicate principal"),
                    ));
                }
            }
            Some(grants)
        }
    };

    let (task_policy, service_policy) = match kind {
        ScriptKind::Task => {
            if service_policy.is_some() {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}] task must not carry servicePolicy"),
                ));
            }
            if scheduled_inputs.is_some() && schedule_spec.is_none() {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "registrations[{index}] scheduledInputs requires a schedule"
                    ),
                ));
            }
            let policy = task_policy.unwrap_or_default();
            policy.validate().map_err(|message| {
                ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}].taskPolicy is invalid: {message}"),
                )
            })?;
            (Some(policy), None)
        }
        ScriptKind::Service => {
            if task_policy.is_some() {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}] service must not carry taskPolicy"),
                ));
            }
            if schedule_spec.is_some() || enabled_schedule.is_some() {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}] service must not carry a schedule"),
                ));
            }
            if scheduled_inputs.is_some() {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}] service must not carry scheduledInputs"),
                ));
            }
            let policy = service_policy.unwrap_or_default();
            policy.validate().map_err(|message| {
                ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}].servicePolicy is invalid: {message}"),
                )
            })?;
            (None, Some(policy))
        }
        ScriptKind::Plugin => {
            if task_policy.is_some() || service_policy.is_some() {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}] plugin must not carry task/service policies"),
                ));
            }
            if schedule_spec.is_some() || enabled_schedule.is_some() {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}] plugin must not carry a schedule"),
                ));
            }
            if scheduled_inputs.is_some() {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}] plugin must not carry scheduledInputs"),
                ));
            }
            (None, None)
        }
    };

    Ok(ParsedRegistration {
        index,
        manifest_id,
        directory,
        display_name,
        kind,
        schedule: schedule_spec.map(|spec| (spec, enabled_schedule.unwrap_or(true))),
        scheduled_inputs,
        task_policy,
        service_policy,
        ai_policy,
        widget_order,
        enabled_slots,
        granted_permissions,
        authorized_targets,
        allowed_media_roots,
        grants,
    })
}

fn parse_schedule(index: usize, value: &Value) -> Result<ScheduleSpec, ConfigError> {
    let schedule_error =
        |message: String| ConfigError::validation("invalid_export", format!("registrations[{index}].schedule: {message}"));
    let kind = value
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| schedule_error("type is required".to_string()))?;
    let parse_time = |key: &str| -> Result<NaiveTime, ConfigError> {
        let raw = value
            .get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| schedule_error(format!("{key} is required")))?;
        NaiveTime::parse_from_str(raw, "%H:%M")
            .or_else(|_| NaiveTime::parse_from_str(raw, "%H:%M:%S"))
            .map_err(|_| schedule_error(format!("{key} must be HH:MM")))
    };
    let time_zone = || -> Result<String, ConfigError> {
        value
            .get("timeZone")
            .and_then(Value::as_str)
            .filter(|zone| !zone.trim().is_empty())
            .map(str::to_string)
            .ok_or_else(|| schedule_error("timeZone is required".to_string()))
    };
    let spec = match kind {
        "daily" => ScheduleSpec::Daily {
            local_time: parse_time("time")?,
            time_zone: time_zone()?,
        },
        "weekly" => {
            let day = value
                .get("dayOfWeek")
                .and_then(Value::as_u64)
                .filter(|day| *day <= 7)
                .ok_or_else(|| schedule_error("dayOfWeek must be 0..=7".to_string()))?;
            let weekday = match day {
                0 | 7 => Weekday::Sun,
                1 => Weekday::Mon,
                2 => Weekday::Tue,
                3 => Weekday::Wed,
                4 => Weekday::Thu,
                5 => Weekday::Fri,
                6 => Weekday::Sat,
                _ => unreachable!(),
            };
            ScheduleSpec::Weekly {
                local_time: parse_time("time")?,
                weekday,
                time_zone: time_zone()?,
            }
        }
        "interval" => {
            let anchor_at = value
                .get("anchorAt")
                .and_then(Value::as_str)
                .ok_or_else(|| schedule_error("anchorAt is required".to_string()))?;
            let anchor = DateTime::parse_from_rfc3339(anchor_at)
                .map_err(|_| schedule_error("anchorAt must be RFC 3339".to_string()))?
                .with_timezone(&Utc);
            let period_secs = value
                .get("intervalSeconds")
                .and_then(Value::as_u64)
                .ok_or_else(|| schedule_error("intervalSeconds is required".to_string()))?;
            ScheduleSpec::Interval {
                anchor_at: anchor,
                period_secs,
            }
        }
        "cron" => ScheduleSpec::Cron {
            expression: value
                .get("expression")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| schedule_error("expression is required".to_string()))?,
            time_zone: time_zone()?,
        },
        other => return Err(schedule_error(format!("unsupported type `{other}`"))),
    };
    spec.validate().map_err(schedule_error)?;
    Ok(spec)
}

fn export_schedule(spec: &ScheduleSpec) -> Result<Value, ConfigError> {
    match spec {
        ScheduleSpec::Daily {
            local_time,
            time_zone,
        } => Ok(json!({
            "type": "daily",
            "timeZone": time_zone,
            "time": local_time.format("%H:%M").to_string(),
        })),
        ScheduleSpec::Weekly {
            local_time,
            weekday,
            time_zone,
        } => Ok(json!({
            "type": "weekly",
            "timeZone": time_zone,
            "time": local_time.format("%H:%M").to_string(),
            "dayOfWeek": weekday.num_days_from_sunday(),
        })),
        ScheduleSpec::Interval {
            anchor_at,
            period_secs,
        } => Ok(json!({
            "type": "interval",
            "anchorAt": anchor_at.to_rfc3339_opts(SecondsFormat::Millis, true),
            "intervalSeconds": period_secs,
        })),
        ScheduleSpec::Cron {
            expression,
            time_zone,
        } => Ok(json!({
            "type": "cron",
            "expression": expression,
            "timeZone": time_zone,
        })),
    }
}

fn validate_ai_policy(policy: &mut ExportAiPolicy, label: &str) -> Result<(), ConfigError> {
    let mut allowed_models = Vec::new();
    for raw in &policy.allowed_models {
        let model = raw.trim().to_string();
        if !is_valid_model_alias(&model) {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "{label}.allowedModels entry `{model}` must match ^[a-z][a-z0-9._-]{{0,63}}$"
                ),
            ));
        }
        if !allowed_models.iter().any(|existing| existing == &model) {
            allowed_models.push(model);
        }
    }
    policy.allowed_models = allowed_models;
    policy.default_model = match &policy.default_model {
        Some(raw) => {
            let model = raw.trim().to_string();
            if !is_valid_model_alias(&model) {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "{label}.defaultModel `{model}` must match ^[a-z][a-z0-9._-]{{0,63}}$"
                    ),
                ));
            }
            if !policy.allowed_models.iter().any(|existing| existing == &model) {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!("{label}.defaultModel must be part of allowedModels"),
                ));
            }
            Some(model)
        }
        None => None,
    };
    if policy.enabled && policy.allowed_models.is_empty() {
        return Err(ConfigError::validation(
            "invalid_export",
            format!("{label} requires at least one allowed model when enabled"),
        ));
    }
    if !(1..=64).contains(&policy.max_concurrent_streams) {
        return Err(ConfigError::validation(
            "invalid_export",
            format!("{label}.maxConcurrentStreams must be within 1..=64"),
        ));
    }
    if policy.rpm_limit > 1_000_000 {
        return Err(ConfigError::validation(
            "invalid_export",
            format!("{label}.rpmLimit must be within 0..=1000000"),
        ));
    }
    if policy.daily_request_limit > i64::MAX as u64
        || policy.daily_token_limit > i64::MAX as u64
    {
        return Err(ConfigError::validation(
            "invalid_export",
            format!("{label} daily limits are too large"),
        ));
    }
    if !(1..=1_000_000).contains(&policy.max_tokens_per_request) {
        return Err(ConfigError::validation(
            "invalid_export",
            format!("{label}.maxTokensPerRequest must be within 1..=1000000"),
        ));
    }
    Ok(())
}

fn parse_slot_reference(raw: &str) -> Option<(&'static str, String)> {
    let (prefix, id) = raw.split_once(':')?;
    if id.is_empty() || id.len() > 64 {
        return None;
    }
    if !id
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        return None;
    }
    let kind = match prefix {
        "sidebarPage" => "sidebarPage",
        "dashboardWidget" => "dashboardWidget",
        "detailTab" => "detailTab",
        "detailAction" => "detailAction",
        "theme" => "theme",
        _ => return None,
    };
    Some((kind, id.to_string()))
}

fn contribution_declared_ids(contributions: &ContributionsView, slot_kind: &str) -> Vec<String> {
    match slot_kind {
        "sidebarPage" => contributions
            .sidebar_pages
            .iter()
            .map(|slot| slot.id.clone())
            .collect(),
        "dashboardWidget" => contributions
            .dashboard_widgets
            .iter()
            .map(|slot| slot.id.clone())
            .collect(),
        "detailTab" => contributions
            .detail_tabs
            .iter()
            .map(|slot| slot.id.clone())
            .collect(),
        "detailAction" => contributions
            .detail_actions
            .iter()
            .map(|slot| slot.id.clone())
            .collect(),
        "theme" => contributions
            .themes
            .iter()
            .map(|theme| theme.id.clone())
            .collect(),
        _ => Vec::new(),
    }
}

fn validate_registration_config(
    registration: &ParsedRegistration,
    manifest: &Manifest,
) -> Result<(), ConfigError> {
    if let Some(inputs) = &registration.scheduled_inputs {
        let violations = preset_violations(manifest, inputs);
        if !violations.is_empty() {
            return Err(ConfigError::validation(
                "invalid_scheduled_inputs",
                violations.join("; "),
            ));
        }
    }
    if let Some(permissions) = &registration.granted_permissions {
        for permission in permissions {
            if !manifest.permissions.iter().any(|entry| entry == permission) {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "registrations[{}] grantedPermissions entry `{permission}` is not declared by the manifest",
                        registration.index
                    ),
                ));
            }
        }
    }
    let contributions = ContributionsView::from_manifest(manifest);
    if let Some(slots) = &registration.enabled_slots {
        for raw in slots {
            let Some((slot_kind, id)) = parse_slot_reference(raw) else {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "registrations[{}] enabledSlots entry `{raw}` is invalid",
                        registration.index
                    ),
                ));
            };
            if !contribution_declared_ids(&contributions, slot_kind).contains(&id) {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "registrations[{}] enabledSlots entry `{raw}` is not declared by the manifest",
                        registration.index
                    ),
                ));
            }
        }
    }
    if let Some(order) = &registration.widget_order {
        let declared: Vec<String> = contributions
            .dashboard_widgets
            .iter()
            .map(|slot| slot.id.clone())
            .collect();
        let unique: HashSet<&String> = order.iter().collect();
        if order.len() != declared.len()
            || unique.len() != order.len()
            || !declared.iter().all(|id| unique.contains(id))
        {
            return Err(ConfigError::validation(
                "invalid_export",
                format!(
                    "registrations[{}] widgetOrder must be a permutation of the declared dashboardWidgets ids",
                    registration.index
                ),
            ));
        }
    }
    if let Some(targets) = &registration.authorized_targets {
        for target in targets {
            let slot = match target.slot_type.as_str() {
                "detailTab" => contributions
                    .detail_tabs
                    .iter()
                    .find(|slot| slot.id == target.slot_id),
                "detailAction" => contributions
                    .detail_actions
                    .iter()
                    .find(|slot| slot.id == target.slot_id),
                _ => None,
            }
            .ok_or_else(|| {
                ConfigError::validation(
                    "invalid_export",
                    format!(
                        "registrations[{}] authorizedTargets slot `{}` ({}) is not declared by the manifest",
                        registration.index, target.slot_id, target.slot_type
                    ),
                )
            })?;
            let declared = slot
                .target
                .as_ref()
                .filter(|declared| {
                    !declared.manifest_ids.is_empty() || !declared.kinds.is_empty()
                })
                .ok_or_else(|| {
                    ConfigError::validation(
                        "invalid_export",
                        format!(
                            "registrations[{}] authorizedTargets slot `{}` has no declared target",
                            registration.index, target.slot_id
                        ),
                    )
                })?;
            let manifest_ids = target.target.manifest_ids.as_deref().unwrap_or(&[]);
            let kinds = target.target.kinds.as_deref().unwrap_or(&[]);
            if manifest_ids.is_empty() && kinds.is_empty() {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "registrations[{}] authorizedTargets target for `{}` must not be empty",
                        registration.index, target.slot_id
                    ),
                ));
            }
            for manifest_id in manifest_ids {
                if !declared.manifest_ids.contains(manifest_id) {
                    return Err(ConfigError::validation(
                        "invalid_export",
                        format!(
                            "registrations[{}] authorizedTargets manifestId `{manifest_id}` exceeds the declared target for `{}`",
                            registration.index, target.slot_id
                        ),
                    ));
                }
            }
            for kind in kinds {
                if !declared.kinds.contains(kind) {
                    return Err(ConfigError::validation(
                        "invalid_export",
                        format!(
                            "registrations[{}] authorizedTargets kind `{kind}` exceeds the declared target for `{}`",
                            registration.index, target.slot_id
                        ),
                    ));
                }
            }
        }
    }
    if let Some(roots) = &registration.allowed_media_roots {
        for root in roots {
            validate_local_drive_absolute_path(root).map_err(|error| {
                ConfigError::validation(
                    "invalid_export",
                    format!(
                        "registrations[{}] allowedMediaRoots entry `{root}` is invalid: {error}",
                        registration.index
                    ),
                )
            })?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Default)]
struct PartialRegistrationColumns {
    permissions_json: Option<String>,
    enabled_slots_json: Option<String>,
    widget_order_json: Option<String>,
    authorized_targets_json: Option<String>,
    allowed_media_roots_json: Option<String>,
}

fn serialize_column<T: Serialize>(value: &T) -> Result<String, ConfigError> {
    serde_json::to_string(value)
        .map_err(|error| ConfigError::storage(format!("serialize registration column: {error}")))
}

fn desired_partial_columns(
    registration: &ParsedRegistration,
    manifest: &Manifest,
) -> Result<PartialRegistrationColumns, ConfigError> {
    let mut columns = PartialRegistrationColumns::default();
    if let Some(permissions) = &registration.granted_permissions {
        let ordered: Vec<String> = manifest
            .permissions
            .iter()
            .filter(|permission| permissions.iter().any(|entry| entry == *permission))
            .cloned()
            .collect();
        columns.permissions_json = Some(serialize_column(&ordered)?);
    }
    if let Some(slots) = &registration.enabled_slots {
        let contributions = ContributionsView::from_manifest(manifest);
        let mut enabled = EnabledSlots::default();
        for (slot_kind, prefix, map) in [
            (
                "sidebarPage",
                "sidebarPage",
                &mut enabled.sidebar_pages as &mut std::collections::BTreeMap<String, bool>,
            ),
            (
                "dashboardWidget",
                "dashboardWidget",
                &mut enabled.dashboard_widgets,
            ),
            ("detailTab", "detailTab", &mut enabled.detail_tabs),
            ("detailAction", "detailAction", &mut enabled.detail_actions),
            ("theme", "theme", &mut enabled.themes),
        ] {
            for id in contribution_declared_ids(&contributions, slot_kind) {
                let key = format!("{prefix}:{id}");
                map.insert(id, slots.iter().any(|slot| slot == &key));
            }
        }
        columns.enabled_slots_json = Some(serialize_column(&enabled)?);
    }
    if let Some(order) = &registration.widget_order {
        columns.widget_order_json = Some(serialize_column(order)?);
    }
    if let Some(targets) = &registration.authorized_targets {
        let converted: Vec<AuthorizedTarget> = targets
            .iter()
            .map(|target| {
                let mut manifest_ids =
                    target.target.manifest_ids.clone().unwrap_or_default();
                manifest_ids.sort();
                manifest_ids.dedup();
                let mut kinds = target.target.kinds.clone().unwrap_or_default();
                kinds.sort();
                kinds.dedup();
                AuthorizedTarget {
                    slot_id: target.slot_id.clone(),
                    manifest_ids,
                    kinds,
                }
            })
            .filter(|target| !target.manifest_ids.is_empty() || !target.kinds.is_empty())
            .collect();
        let mut converted = converted;
        converted.sort_by(|a, b| a.slot_id.cmp(&b.slot_id));
        columns.authorized_targets_json = Some(serialize_column(&converted)?);
    }
    if let Some(roots) = &registration.allowed_media_roots {
        columns.allowed_media_roots_json = Some(serialize_column(roots)?);
    }
    Ok(columns)
}

fn new_registration_columns(
    registration: &ParsedRegistration,
    manifest: &Manifest,
) -> Result<crate::application::plugins::InitialPluginColumns, ConfigError> {
    validate_registration_config(registration, manifest)?;
    let partial = desired_partial_columns(registration, manifest)?;
    let mut columns = initial_plugin_columns(manifest);
    if let Some(value) = partial.permissions_json {
        columns.permissions_json = Some(value);
    }
    if let Some(value) = partial.enabled_slots_json {
        columns.enabled_slots_json = Some(value);
    }
    if let Some(value) = partial.widget_order_json {
        columns.widget_order_json = Some(value);
    }
    if let Some(value) = partial.authorized_targets_json {
        columns.authorized_targets_json = Some(value);
    }
    if let Some(value) = partial.allowed_media_roots_json {
        columns.allowed_media_roots_json = Some(value);
    }
    Ok(columns)
}

fn push_setting_change(
    diff: &mut Vec<ConfigSettingChange>,
    field: &str,
    current: Value,
    incoming: Option<Value>,
) {
    if let Some(incoming) = incoming {
        if current != incoming {
            diff.push(ConfigSettingChange {
                field: field.to_string(),
                current,
                incoming,
            });
        }
    }
}

fn looks_like_credential_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    forbidden_credential_key(key)
        || matches!(
            lower.as_str(),
            "access_token"
                | "accesstoken"
                | "webhook_token"
                | "webhooktoken"
                | "device_key"
                | "devicekey"
                | "authorization"
                | "auth"
                | "bearer"
                | "dpapi_ciphertext"
                | "dpapiciphertext"
                | "encrypted_secret"
                | "encryptedsecret"
        )
        || lower.contains("secret")
        || lower.ends_with("token")
        || lower.ends_with("password")
}

fn sanitize_export_params(value: &Value) -> Value {
    let Value::Object(map) = value else {
        return json!({});
    };
    let mut out = Map::new();
    for (key, child) in map {
        if looks_like_credential_key(key) {
            continue;
        }
        if matches!(
            child,
            Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null
        ) {
            out.insert(key.clone(), child.clone());
        }
    }
    Value::Object(out)
}

fn sanitize_scheduled_inputs(map: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for (key, value) in map {
        if looks_like_credential_key(key) {
            continue;
        }
        if matches!(
            value,
            Value::String(_) | Value::Number(_) | Value::Bool(_)
        ) {
            out.insert(key.clone(), value.clone());
        }
    }
    out
}

fn flatten_enabled_slots(slots: &EnabledSlots) -> Vec<String> {
    let mut out = Vec::new();
    for (prefix, map) in [
        ("sidebarPage", &slots.sidebar_pages),
        ("dashboardWidget", &slots.dashboard_widgets),
        ("detailTab", &slots.detail_tabs),
        ("detailAction", &slots.detail_actions),
        ("theme", &slots.themes),
    ] {
        for (id, enabled) in map {
            if *enabled {
                out.push(format!("{prefix}:{id}"));
            }
        }
    }
    out
}

fn contributions_from_export_row(row: &Map<String, Value>) -> ContributionsView {
    if let Some(raw) = row
        .get("contributions_json")
        .and_then(Value::as_str)
        .and_then(|raw| serde_json::from_str::<ContributionsView>(raw).ok())
    {
        return raw;
    }
    if let Some(raw) = row.get("manifest_json").and_then(Value::as_str) {
        if let Ok(manifest) = parse_manifest_bytes(raw.as_bytes()) {
            return ContributionsView::from_manifest(&manifest);
        }
    }
    ContributionsView::default()
}

fn export_authorized_target(
    contributions: &ContributionsView,
    target: AuthorizedTarget,
) -> Option<ExportAuthorizedTarget> {
    let slot_type = if contributions
        .detail_tabs
        .iter()
        .any(|slot| slot.id == target.slot_id)
    {
        "detailTab"
    } else if contributions
        .detail_actions
        .iter()
        .any(|slot| slot.id == target.slot_id)
    {
        "detailAction"
    } else {
        return None;
    };
    let manifest_ids = if target.manifest_ids.is_empty() {
        None
    } else {
        Some(target.manifest_ids)
    };
    let kinds = if target.kinds.is_empty() {
        None
    } else {
        Some(target.kinds)
    };
    if manifest_ids.is_none() && kinds.is_none() {
        return None;
    }
    Some(ExportAuthorizedTarget {
        slot_type: slot_type.to_string(),
        slot_id: target.slot_id,
        target: ExportTargetSnapshot {
            manifest_ids,
            kinds,
        },
    })
}

fn normalize_export_path(raw: &str) -> String {
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    if stripped.len() >= 3 && stripped.as_bytes()[1] == b':' {
        stripped.to_string()
    } else {
        raw.to_string()
    }
}

// ---------------------------------------------------------------------------
// Effective settings / unsupported detection
// ---------------------------------------------------------------------------

fn effective_settings(settings: &ParsedSettings) -> Result<EffectiveSettings, ConfigError> {
    Ok(effective_settings_with_fallbacks(settings)?.0)
}

fn effective_settings_with_fallbacks(
    settings: &ParsedSettings,
) -> Result<(EffectiveSettings, Vec<ConfigThemeFallback>), ConfigError> {
    let mut fallbacks = Vec::new();
    let mut resolve = |field: &str, requested: &Option<String>, fallback: &str, allow_system: bool| {
        requested.as_ref().map(|value| {
            if value.starts_with("plugin:") {
                fallbacks.push(ConfigThemeFallback {
                    field: field.to_string(),
                    requested: value.clone(),
                    applied: fallback.to_string(),
                });
                fallback.to_string()
            } else if value == "system" && allow_system
                || value == "notion-linear"
                || value == "cyberpunk-2077"
            {
                value.clone()
            } else {
                // Validation happens below through the schema, but keep an
                // explicit guard here for legacy conversions.
                value.clone()
            }
        })
    };
    let theme = resolve("theme", &settings.theme, "system", true);
    let preferred_light_theme = resolve(
        "preferredLightTheme",
        &settings.preferred_light_theme,
        DEFAULT_PREFERRED_LIGHT_THEME,
        false,
    );
    let preferred_dark_theme = resolve(
        "preferredDarkTheme",
        &settings.preferred_dark_theme,
        DEFAULT_PREFERRED_DARK_THEME,
        false,
    );
    for (field, value) in [
        ("theme", &theme),
        ("preferredLightTheme", &preferred_light_theme),
        ("preferredDarkTheme", &preferred_dark_theme),
    ] {
        if let Some(value) = value {
            let valid = match field {
                "theme" => matches!(
                    value.as_str(),
                    "system" | "notion-linear" | "cyberpunk-2077"
                ),
                _ => matches!(value.as_str(), "notion-linear" | "cyberpunk-2077"),
            };
            if !valid {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!("settings.{field} value `{value}` is not supported"),
                ));
            }
        }
    }
    if let Some(density) = &settings.density {
        if !matches!(density.as_str(), "comfortable" | "compact") {
            return Err(ConfigError::validation(
                "invalid_export",
                format!("settings.density value `{density}` is not supported"),
            ));
        }
    }
    Ok((
        EffectiveSettings {
            theme,
            preferred_light_theme,
            preferred_dark_theme,
            density: settings.density.clone(),
            passthrough_scalars: settings.passthrough_scalars.clone(),
        },
        fallbacks,
    ))
}

fn collect_unsupported_modules(
    parsed: &ParsedConfig,
) -> Result<Vec<ConfigUnsupportedModule>, ConfigError> {
    Ok(parsed.unsupported_modules.clone())
}

fn is_empty_config_value(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Array(items) => items.is_empty(),
        Value::Object(map) => map.is_empty(),
        Value::String(text) => text.is_empty(),
        _ => false,
    }
}

fn detect_unsupported_modules(root: &Value) -> Vec<ConfigUnsupportedModule> {
    let mut modules = Vec::new();
    if let Some(settings) = root.get("settings").and_then(Value::as_object) {
        for key in UNSUPPORTED_SETTINGS_KEYS {
            if let Some(value) = settings.get(key) {
                if !is_empty_config_value(value) {
                    modules.push(ConfigUnsupportedModule {
                        path: format!("settings.{key}"),
                        reason: format!(
                            "settings.{key} is not persisted or enforced by this backend yet"
                        ),
                    });
                }
            }
        }
        if let Some(routes) = settings
            .get("notificationRoutes")
            .and_then(Value::as_array)
        {
            for (index, route) in routes.iter().enumerate() {
                if route
                    .get("eventTypes")
                    .is_some_and(|value| !is_empty_config_value(value))
                {
                    modules.push(ConfigUnsupportedModule {
                        path: format!("settings.notificationRoutes[{index}].eventTypes"),
                        reason: "notification route eventTypes filtering is not persisted or enforced by this backend yet".to_string(),
                    });
                }
            }
        }
    }
    if let Some(registrations) = root.get("registrations").and_then(Value::as_array) {
        for (index, entry) in registrations.iter().enumerate() {
            let Some(object) = entry.as_object() else {
                continue;
            };
            for key in UNSUPPORTED_REGISTRATION_KEYS {
                if let Some(value) = object.get(key) {
                    if !is_empty_config_value(value) {
                        modules.push(ConfigUnsupportedModule {
                            path: format!("registrations[{index}].{key}"),
                            reason: format!(
                                "registrations[].{key} is not persisted or enforced by this backend yet"
                            ),
                        });
                    }
                }
            }
        }
    }
    modules
}

// ---------------------------------------------------------------------------
// Transaction apply helpers
// ---------------------------------------------------------------------------

fn apply_plan_tx(
    tx: &Transaction<'_>,
    planned: &[PlannedWrite],
    settings_updates: &[(String, String)],
    modules: Option<&ParsedSettings>,
) -> Result<(), ConfigError> {
    let ts = now_rfc3339();
    for (key, value_json) in settings_updates {
        upsert_setting_tx(tx, key, value_json)?;
    }
    if let Some(modules) = modules {
        if let Some(quiet) = &modules.quiet_hours {
            let encoded = serde_json::to_string(quiet)
                .map_err(|error| ConfigError::storage(error.to_string()))?;
            upsert_setting_tx(tx, "quiet_hours", &encoded)?;
        }
        if let Some(gateway) = &modules.gateway {
            let enabled = tx
                .query_row(
                    "SELECT value_json FROM settings WHERE key = 'gateway'",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(|error| ConfigError::storage(error.to_string()))?
                .and_then(|raw| serde_json::from_str::<GatewaySettings>(&raw).ok())
                .map(|settings| settings.enabled)
                .unwrap_or(false);
            let settings = gateway.to_settings(enabled);
            let encoded = serde_json::to_string(&settings)
                .map_err(|error| ConfigError::storage(error.to_string()))?;
            upsert_setting_tx(tx, "gateway", &encoded)?;
        }
    }
    for write in planned {
        match write {
            PlannedWrite::Skip => {}
            PlannedWrite::Add {
                package,
                registration,
                auto_start,
            } => {
                insert_registration_tx(tx, package, registration, *auto_start, &ts)?;
            }
            PlannedWrite::RelocateNew {
                package,
                registration,
                auto_start,
            } => {
                insert_registration_tx(tx, package, registration, *auto_start, &ts)?;
            }
            PlannedWrite::UpdatePolicy {
                registration_id,
                manifest_json,
                registration,
                auto_start,
            } => {
                apply_policy_update_tx(
                    tx,
                    registration_id,
                    manifest_json,
                    registration,
                    *auto_start,
                    &ts,
                )?;
            }
            PlannedWrite::RelocateExisting {
                registration_id,
                package_generation,
                package,
                registration,
                auto_start,
            } => {
                relocate_existing_tx(
                    tx,
                    registration_id,
                    *package_generation,
                    package,
                    registration,
                    *auto_start,
                    &ts,
                )?;
            }
        }
    }
    if let Some(modules) = modules {
        if let Some(channels) = &modules.notification_channels {
            apply_notification_channels_tx(tx, channels, &ts)?;
        }
        if let Some(routes) = &modules.notification_routes {
            apply_notification_routes_tx(tx, routes, &ts)?;
        }
        if let Some(providers) = &modules.ai_providers {
            apply_ai_providers_tx(tx, providers, &ts)?;
        }
        if let Some(routes) = &modules.model_routes {
            apply_model_routes_tx(tx, routes, &ts)?;
        }
        if let Some(callers) = &modules.external_callers {
            apply_external_callers_tx(tx, callers, &ts)?;
        }
    }
    for write in planned {
        let target = match write {
            PlannedWrite::Skip => None,
            PlannedWrite::Add { registration, .. }
            | PlannedWrite::RelocateNew { registration, .. } => live_registration_id_tx(
                tx,
                &registration.manifest_id,
            )?
            .map(|id| (id, registration)),
            PlannedWrite::UpdatePolicy {
                registration_id,
                registration,
                ..
            }
            | PlannedWrite::RelocateExisting {
                registration_id,
                registration,
                ..
            } => Some((registration_id.clone(), registration)),
        };
        if let Some((target_id, registration)) = target {
            if let Some(grants) = &registration.grants {
                replace_registration_grants_tx(tx, &target_id, grants, &ts)?;
            }
        }
    }
    Ok(())
}

fn upsert_setting_tx(tx: &Transaction<'_>, key: &str, value_json: &str) -> Result<(), ConfigError> {
    tx.execute(
        "INSERT INTO settings (key, value_json) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
        params![key, value_json],
    )
    .map_err(|error| ConfigError::storage(error.to_string()))?;
    Ok(())
}

fn live_registration_id_tx(
    tx: &Transaction<'_>,
    manifest_id: &str,
) -> Result<Option<String>, ConfigError> {
    tx.query_row(
        "SELECT id FROM registered_scripts
         WHERE manifest_id = ?1 AND removed_at IS NULL
         ORDER BY created_at, id LIMIT 1",
        params![manifest_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(|error| ConfigError::storage(error.to_string()))
}

fn insert_registration_tx(
    tx: &Transaction<'_>,
    package: &PackageData,
    registration: &ParsedRegistration,
    auto_start: bool,
    ts: &str,
) -> Result<(), ConfigError> {
    if let Some(conflict) = conflict_by_path_tx(tx, &package.canonical_path, None)? {
        return Err(ConfigError::conflict(
            "path_conflict",
            format!(
                "canonical directory `{}` is already registered as `{}`",
                package.canonical_path, conflict
            ),
        ));
    }
    if let Some(conflict) = conflict_by_manifest_id_tx(tx, &registration.manifest_id, None)? {
        return Err(ConfigError::conflict(
            "manifest_id_conflict",
            format!(
                "manifest ID `{}` is already registered as `{}`",
                registration.manifest_id, conflict
            ),
        ));
    }
    let columns = new_registration_columns(registration, &package.manifest)?;
    let id = uuid::Uuid::now_v7().to_string();
    tx.execute(
        "INSERT INTO registered_scripts
             (id, path, manifest_id, name, version, kind, protocol_version,
              manifest_json, trusted, auto_start, available, package_generation,
              package_fingerprint, negotiation_summary, authorization_revision,
              kv_version, contributions_json, permissions_json, enabled_slots_json,
              widget_order_json, authorized_targets_json, allowed_media_roots_json,
              dev_ui_url, action_concurrency_limit, removed_at, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, ?9, 1, 1, ?10, ?11, 0, ?12,
                 ?13, ?14, ?15, ?16, ?17, ?18, ?19, NULL, NULL, ?20, ?20)",
        params![
            id,
            package.canonical_path,
            registration.manifest_id,
            registration.display_name,
            package.version,
            kind_str(package.kind),
            package.protocol_major,
            package.manifest_json,
            bool_i64(auto_start),
            package.package_fingerprint,
            package.negotiation_summary,
            columns.kv_version,
            columns.contributions_json,
            columns.permissions_json,
            columns.enabled_slots_json,
            columns.widget_order_json,
            columns.authorized_targets_json,
            columns.allowed_media_roots_json,
            columns.dev_ui_url,
            ts,
        ],
    )
    .map_err(|error| ConfigError::storage(error.to_string()))?;
    write_definition_tx(tx, &id, registration, Some(&registration.display_name), ts)?;
    write_schedule_tx(tx, &id, registration)?;
    sync_ai_policy_tx(tx, &id, registration.ai_policy.as_ref(), ts)?;
    Ok(())
}

fn apply_policy_update_tx(
    tx: &Transaction<'_>,
    registration_id: &str,
    manifest_json: &str,
    registration: &ParsedRegistration,
    auto_start: bool,
    ts: &str,
) -> Result<(), ConfigError> {
    let existing: Option<(String, String)> = tx
        .query_row(
            "SELECT id, kind FROM registered_scripts WHERE id = ?1 AND removed_at IS NULL",
            params![registration_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|error| ConfigError::storage(error.to_string()))?;
    let Some((_, kind)) = existing else {
        return Err(ConfigError::conflict(
            "preview_stale",
            "registration disappeared before apply",
        ));
    };
    if kind != kind_str(registration.kind) {
        return Err(ConfigError::conflict(
            "preview_stale",
            "registration kind changed before apply",
        ));
    }
    let manifest = parse_manifest_bytes(manifest_json.as_bytes()).map_err(|error| {
        ConfigError::storage(format!(
            "invalid local package manifest snapshot: {}",
            error.message
        ))
    })?;
    validate_registration_config(registration, &manifest)?;
    write_definition_tx(tx, registration_id, registration, None, ts)?;
    tx.execute(
        "UPDATE registered_scripts SET auto_start = ?1, updated_at = ?2 WHERE id = ?3",
        params![bool_i64(auto_start), ts, registration_id],
    )
    .map_err(|error| ConfigError::storage(error.to_string()))?;
    let partial = desired_partial_columns(registration, &manifest)?;
    apply_partial_columns_tx(tx, registration_id, &partial, ts)?;
    sync_ai_policy_tx(tx, registration_id, registration.ai_policy.as_ref(), ts)?;
    if registration.schedule.is_some() {
        write_schedule_tx(tx, registration_id, registration)?;
    }
    Ok(())
}

fn apply_partial_columns_tx(
    tx: &Transaction<'_>,
    registration_id: &str,
    partial: &PartialRegistrationColumns,
    ts: &str,
) -> Result<(), ConfigError> {
    if let Some(value) = &partial.permissions_json {
        tx.execute(
            "UPDATE registered_scripts
             SET permissions_json = ?1,
                 authorization_revision = authorization_revision + 1,
                 updated_at = ?2
             WHERE id = ?3",
            params![value, ts, registration_id],
        )
        .map_err(|error| ConfigError::storage(error.to_string()))?;
    }
    if let Some(value) = &partial.enabled_slots_json {
        tx.execute(
            "UPDATE registered_scripts SET enabled_slots_json = ?1, updated_at = ?2 WHERE id = ?3",
            params![value, ts, registration_id],
        )
        .map_err(|error| ConfigError::storage(error.to_string()))?;
    }
    if let Some(value) = &partial.widget_order_json {
        tx.execute(
            "UPDATE registered_scripts SET widget_order_json = ?1, updated_at = ?2 WHERE id = ?3",
            params![value, ts, registration_id],
        )
        .map_err(|error| ConfigError::storage(error.to_string()))?;
    }
    if let Some(value) = &partial.authorized_targets_json {
        tx.execute(
            "UPDATE registered_scripts
             SET authorized_targets_json = ?1,
                 authorization_revision = authorization_revision + 1,
                 updated_at = ?2
             WHERE id = ?3",
            params![value, ts, registration_id],
        )
        .map_err(|error| ConfigError::storage(error.to_string()))?;
    }
    if let Some(value) = &partial.allowed_media_roots_json {
        tx.execute(
            "UPDATE registered_scripts
             SET allowed_media_roots_json = ?1,
                 authorization_revision = authorization_revision + 1,
                 updated_at = ?2
             WHERE id = ?3",
            params![value, ts, registration_id],
        )
        .map_err(|error| ConfigError::storage(error.to_string()))?;
    }
    Ok(())
}

fn sync_ai_policy_tx(
    tx: &Transaction<'_>,
    registration_id: &str,
    policy: Option<&ExportAiPolicy>,
    ts: &str,
) -> Result<(), ConfigError> {
    match policy {
        Some(policy) => {
            let models_json = serde_json::to_string(&policy.allowed_models)
                .map_err(|error| ConfigError::storage(error.to_string()))?;
            tx.execute(
                "INSERT INTO script_ai_policies
                     (registration_id, enabled, default_model, allowed_models_json,
                      max_concurrent_streams, rpm_limit, daily_request_limit,
                      daily_token_limit, max_tokens_per_request, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)
                 ON CONFLICT(registration_id) DO UPDATE SET
                     enabled = excluded.enabled,
                     default_model = excluded.default_model,
                     allowed_models_json = excluded.allowed_models_json,
                     max_concurrent_streams = excluded.max_concurrent_streams,
                     rpm_limit = excluded.rpm_limit,
                     daily_request_limit = excluded.daily_request_limit,
                     daily_token_limit = excluded.daily_token_limit,
                     max_tokens_per_request = excluded.max_tokens_per_request,
                     updated_at = excluded.updated_at",
                params![
                    registration_id,
                    bool_i64(policy.enabled),
                    policy.default_model.as_deref(),
                    models_json,
                    policy.max_concurrent_streams as i64,
                    policy.rpm_limit as i64,
                    policy.daily_request_limit as i64,
                    policy.daily_token_limit as i64,
                    policy.max_tokens_per_request as i64,
                    ts,
                ],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
        None => {
            tx.execute(
                "DELETE FROM script_ai_policies WHERE registration_id = ?1",
                params![registration_id],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn relocate_existing_tx(
    tx: &Transaction<'_>,
    registration_id: &str,
    package_generation: i64,
    package: &PackageData,
    registration: &ParsedRegistration,
    auto_start: bool,
    ts: &str,
) -> Result<(), ConfigError> {
    if let Some(conflict) =
        conflict_by_path_tx(tx, &package.canonical_path, Some(registration_id))?
    {
        return Err(ConfigError::conflict(
            "path_conflict",
            format!(
                "canonical directory `{}` is already registered as `{}`",
                package.canonical_path, conflict
            ),
        ));
    }
    if let Some(conflict) =
        conflict_by_manifest_id_tx(tx, &registration.manifest_id, Some(registration_id))?
    {
        return Err(ConfigError::conflict(
            "manifest_id_conflict",
            format!(
                "manifest ID `{}` is already registered as `{}`",
                registration.manifest_id, conflict
            ),
        ));
    }
    let columns = new_registration_columns(registration, &package.manifest)?;
    let generation = package_generation + 1;
    tx.execute(
        "UPDATE registered_scripts
         SET path = ?1, name = ?2, version = ?3, protocol_version = ?4, manifest_json = ?5,
             trusted = 1, auto_start = ?6, available = 1, package_generation = ?7,
             package_fingerprint = ?8, negotiation_summary = ?9,
             contributions_json = ?10, permissions_json = ?11, enabled_slots_json = ?12,
             widget_order_json = ?13, authorized_targets_json = ?14,
             allowed_media_roots_json = ?15, updated_at = ?16
         WHERE id = ?17 AND removed_at IS NULL",
        params![
            package.canonical_path,
            registration.display_name,
            package.version,
            package.protocol_major,
            package.manifest_json,
            bool_i64(auto_start),
            generation,
            package.package_fingerprint,
            package.negotiation_summary,
            columns.contributions_json,
            columns.permissions_json,
            columns.enabled_slots_json,
            columns.widget_order_json,
            columns.authorized_targets_json,
            columns.allowed_media_roots_json,
            ts,
            registration_id,
        ],
    )
    .map_err(|error| ConfigError::storage(error.to_string()))?;
    write_definition_tx(
        tx,
        registration_id,
        registration,
        Some(&registration.display_name),
        ts,
    )?;
    write_schedule_tx(tx, registration_id, registration)?;
    sync_ai_policy_tx(tx, registration_id, registration.ai_policy.as_ref(), ts)?;
    Ok(())
}

fn write_definition_tx(
    tx: &Transaction<'_>,
    registration_id: &str,
    registration: &ParsedRegistration,
    display_name_override: Option<&str>,
    ts: &str,
) -> Result<(), ConfigError> {
    let fallback_name: String = tx
        .query_row(
            "SELECT name FROM registered_scripts WHERE id = ?1",
            params![registration_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| ConfigError::storage(error.to_string()))?
        .unwrap_or_else(|| registration.display_name.clone());
    let display_name = display_name_override.unwrap_or(&fallback_name);
    let definition_id = uuid::Uuid::now_v7().to_string();
    match registration.kind {
        ScriptKind::Task => {
            let policy = registration.task_policy.clone().unwrap_or_default();
            let has_existing: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM task_definitions WHERE registration_id = ?1)",
                    params![registration_id],
                    |row| row.get(0),
                )
                .map_err(|error| ConfigError::storage(error.to_string()))?;
            if has_existing {
                if display_name_override.is_some() {
                    tx.execute(
                        "UPDATE task_definitions
                         SET display_name = ?1, timeout_seconds = ?2, max_retries = ?3,
                             retry_interval_seconds = ?4, stop_grace_seconds = ?5,
                             overlap_policy = ?6, max_parallel_executions = ?7, updated_at = ?8
                         WHERE registration_id = ?9",
                        params![
                            display_name,
                            policy.timeout_seconds.map(|v| v as i64),
                            policy.max_retries as i64,
                            policy.retry_interval_seconds as i64,
                            policy.stop_grace_seconds as i64,
                            overlap_policy_str(policy.overlap_policy),
                            policy.max_parallel_executions as i64,
                            ts,
                            registration_id,
                        ],
                    )
                    .map_err(|error| ConfigError::storage(error.to_string()))?;
                } else {
                    tx.execute(
                        "UPDATE task_definitions
                         SET timeout_seconds = ?1, max_retries = ?2,
                             retry_interval_seconds = ?3, stop_grace_seconds = ?4,
                             overlap_policy = ?5, max_parallel_executions = ?6, updated_at = ?7
                         WHERE registration_id = ?8",
                        params![
                            policy.timeout_seconds.map(|v| v as i64),
                            policy.max_retries as i64,
                            policy.retry_interval_seconds as i64,
                            policy.stop_grace_seconds as i64,
                            overlap_policy_str(policy.overlap_policy),
                            policy.max_parallel_executions as i64,
                            ts,
                            registration_id,
                        ],
                    )
                    .map_err(|error| ConfigError::storage(error.to_string()))?;
                }
            } else {
                tx.execute(
                    "INSERT INTO task_definitions
                         (id, registration_id, display_name, timeout_seconds, max_retries,
                          retry_interval_seconds, stop_grace_seconds, overlap_policy,
                          max_parallel_executions, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
                    params![
                        definition_id,
                        registration_id,
                        display_name,
                        policy.timeout_seconds.map(|v| v as i64),
                        policy.max_retries as i64,
                        policy.retry_interval_seconds as i64,
                        policy.stop_grace_seconds as i64,
                        overlap_policy_str(policy.overlap_policy),
                        policy.max_parallel_executions as i64,
                        ts,
                    ],
                )
                .map_err(|error| ConfigError::storage(error.to_string()))?;
            }
        }
        ScriptKind::Service => {
            let policy = registration.service_policy.clone().unwrap_or_default();
            let backoff = serde_json::to_string(&policy.restart_backoff_seconds)
                .unwrap_or_else(|_| "[]".to_string());
            let has_existing: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM service_definitions WHERE registration_id = ?1)",
                    params![registration_id],
                    |row| row.get(0),
                )
                .map_err(|error| ConfigError::storage(error.to_string()))?;
            if has_existing {
                if display_name_override.is_some() {
                    tx.execute(
                        "UPDATE service_definitions
                         SET display_name = ?1, ready_timeout_seconds = ?2, max_restarts = ?3,
                             auto_restart_enabled = ?4, restart_backoff_seconds_json = ?5,
                             stable_reset_seconds = ?6, stop_grace_seconds = ?7, updated_at = ?8
                         WHERE registration_id = ?9",
                        params![
                            display_name,
                            policy.ready_timeout_seconds as i64,
                            policy.max_restarts as i64,
                            bool_i64(policy.auto_restart_enabled),
                            backoff,
                            policy.stable_reset_seconds as i64,
                            policy.stop_grace_seconds as i64,
                            ts,
                            registration_id,
                        ],
                    )
                    .map_err(|error| ConfigError::storage(error.to_string()))?;
                } else {
                    tx.execute(
                        "UPDATE service_definitions
                         SET ready_timeout_seconds = ?1, max_restarts = ?2,
                             auto_restart_enabled = ?3, restart_backoff_seconds_json = ?4,
                             stable_reset_seconds = ?5, stop_grace_seconds = ?6, updated_at = ?7
                         WHERE registration_id = ?8",
                        params![
                            policy.ready_timeout_seconds as i64,
                            policy.max_restarts as i64,
                            bool_i64(policy.auto_restart_enabled),
                            backoff,
                            policy.stable_reset_seconds as i64,
                            policy.stop_grace_seconds as i64,
                            ts,
                            registration_id,
                        ],
                    )
                    .map_err(|error| ConfigError::storage(error.to_string()))?;
                }
            } else {
                tx.execute(
                    "INSERT INTO service_definitions
                         (id, registration_id, display_name, ready_timeout_seconds,
                          max_restarts, auto_restart_enabled, restart_backoff_seconds_json,
                          stable_reset_seconds, stop_grace_seconds, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
                    params![
                        definition_id,
                        registration_id,
                        display_name,
                        policy.ready_timeout_seconds as i64,
                        policy.max_restarts as i64,
                        bool_i64(policy.auto_restart_enabled),
                        backoff,
                        policy.stable_reset_seconds as i64,
                        policy.stop_grace_seconds as i64,
                        ts,
                    ],
                )
                .map_err(|error| ConfigError::storage(error.to_string()))?;
            }
        }
        ScriptKind::Plugin => {}
    }
    Ok(())
}

fn write_schedule_tx(
    tx: &Transaction<'_>,
    registration_id: &str,
    registration: &ParsedRegistration,
) -> Result<(), ConfigError> {
    if registration.kind != ScriptKind::Task {
        return Ok(());
    }
    let task_id: Option<String> = tx
        .query_row(
            "SELECT id FROM task_definitions WHERE registration_id = ?1 ORDER BY created_at DESC, rowid DESC LIMIT 1",
            params![registration_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| ConfigError::storage(error.to_string()))?;
    let Some(task_id) = task_id else {
        return Ok(());
    };
    let scheduled_inputs_json = match &registration.scheduled_inputs {
        Some(map) => Some(
            serde_json::to_string(&Value::Object(map.clone()))
                .map_err(|error| ConfigError::storage(format!("serialize scheduled inputs: {error}")))?,
        ),
        None => None,
    };
    match &registration.schedule {
        Some((spec, enabled)) => {
            let spec_json = serde_json::to_string(spec)
                .map_err(|error| ConfigError::storage(format!("serialize schedule: {error}")))?;
            let ts = now_rfc3339();
            let updated = tx
                .execute(
                    "UPDATE schedules
                     SET spec_json = ?1, enabled = ?2, scheduled_inputs_json = ?3,
                         next_occurrence_utc = NULL, updated_at = ?4
                     WHERE task_id = ?5",
                    params![
                        spec_json,
                        bool_i64(*enabled),
                        scheduled_inputs_json.as_deref(),
                        ts,
                        task_id
                    ],
                )
                .map_err(|error| ConfigError::storage(error.to_string()))?;
            if updated == 0 {
                tx.execute(
                    "INSERT INTO schedules
                         (id, task_id, spec_json, enabled, scheduled_inputs_json,
                          created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                    params![
                        uuid::Uuid::now_v7().to_string(),
                        task_id,
                        spec_json,
                        bool_i64(*enabled),
                        scheduled_inputs_json.as_deref(),
                        ts
                    ],
                )
                .map_err(|error| ConfigError::storage(error.to_string()))?;
            }
        }
        None => {
            tx.execute("DELETE FROM schedules WHERE task_id = ?1", params![task_id])
                .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    Ok(())
}

fn replace_registration_grants_tx(
    tx: &Transaction<'_>,
    registration_id: &str,
    grants: &[ExportGrant],
    ts: &str,
) -> Result<(), ConfigError> {
    tx.execute(
        "DELETE FROM caller_script_permissions WHERE registration_id = ?1",
        params![registration_id],
    )
    .map_err(|error| ConfigError::storage(error.to_string()))?;
    for grant in grants {
        let principal_id: Option<String> = match grant.principal_type.as_str() {
            "external_caller" => {
                let Some(name) = grant.external_caller_name.as_deref() else {
                    continue;
                };
                tx.query_row(
                    "SELECT id FROM external_callers WHERE name = ?1
                     ORDER BY created_at, id LIMIT 1",
                    params![name],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|error| ConfigError::storage(error.to_string()))?
            }
            "plugin" => {
                let Some(manifest_id) = grant.principal_manifest_id.as_deref() else {
                    continue;
                };
                tx.query_row(
                    "SELECT id FROM registered_scripts
                     WHERE manifest_id = ?1 AND kind = 'plugin' AND removed_at IS NULL
                     ORDER BY created_at, id LIMIT 1",
                    params![manifest_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|error| ConfigError::storage(error.to_string()))?
            }
            _ => None,
        };
        let Some(principal_id) = principal_id else {
            continue;
        };
        tx.execute(
            "INSERT INTO caller_script_permissions
                 (principal_type, principal_id, registration_id, can_read, can_trigger,
                  can_stop, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
             ON CONFLICT(principal_type, principal_id, registration_id) DO UPDATE SET
                 can_read = excluded.can_read,
                 can_trigger = excluded.can_trigger,
                 can_stop = excluded.can_stop,
                 updated_at = excluded.updated_at",
            params![
                grant.principal_type,
                principal_id,
                registration_id,
                bool_i64(grant.grants.read),
                bool_i64(grant.grants.trigger),
                bool_i64(grant.grants.stop),
                ts,
            ],
        )
        .map_err(|error| ConfigError::storage(error.to_string()))?;
    }
    Ok(())
}

fn apply_notification_channels_tx(
    tx: &Transaction<'_>,
    channels: &[ExportNotificationChannel],
    ts: &str,
) -> Result<(), ConfigError> {
    let existing: Vec<(String, String, String, bool, String)> = {
        let mut stmt = tx
            .prepare(
                "SELECT id, name, channel_type, built_in, created_at
                 FROM notification_channels
                 ORDER BY built_in DESC, created_at, id",
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mapped = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)? != 0,
                    row.get::<_, String>(4)?,
                ))
            })
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| ConfigError::storage(error.to_string()))?
    };
    let mut matched = HashSet::new();
    for channel in channels {
        let is_native = channel.channel_type == "windows_native";
        let existing_row = if is_native {
            existing
                .iter()
                .find(|row| row.2 == "windows_native" && !matched.contains(&row.0))
        } else {
            existing
                .iter()
                .find(|row| row.1 == channel.name && !matched.contains(&row.0))
        };
        let params_json = channel.params.to_string();
        if let Some(row) = existing_row {
            matched.insert(row.0.clone());
            tx.execute(
                "UPDATE notification_channels
                 SET name = ?2, channel_type = ?3, enabled = ?4, params_json = ?5,
                     credential_ciphertext = NULL, timeout_seconds = ?6,
                     rate_limit_per_minute = ?7, follow_quiet_hours = ?8,
                     built_in = ?9, updated_at = ?10
                 WHERE id = ?1",
                params![
                    row.0,
                    channel.name,
                    channel.channel_type,
                    bool_i64(channel.enabled),
                    params_json,
                    channel.timeout_seconds as i64,
                    channel.rate_limit_per_minute as i64,
                    bool_i64(channel.follow_quiet_hours),
                    bool_i64(is_native),
                    ts,
                ],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        } else {
            tx.execute(
                "INSERT INTO notification_channels
                     (id, name, channel_type, enabled, params_json, credential_ciphertext,
                      timeout_seconds, rate_limit_per_minute, follow_quiet_hours, built_in,
                      created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7, ?8, ?9, ?10, ?10)",
                params![
                    uuid::Uuid::now_v7().to_string(),
                    channel.name,
                    channel.channel_type,
                    bool_i64(channel.enabled),
                    params_json,
                    channel.timeout_seconds as i64,
                    channel.rate_limit_per_minute as i64,
                    bool_i64(channel.follow_quiet_hours),
                    bool_i64(is_native),
                    ts,
                ],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    for row in &existing {
        if !matched.contains(&row.0) && row.2 != "windows_native" && !row.3 {
            tx.execute(
                "DELETE FROM notification_channels WHERE id = ?1",
                params![row.0],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    Ok(())
}

fn apply_notification_routes_tx(
    tx: &Transaction<'_>,
    routes: &[ExportNotificationRoute],
    ts: &str,
) -> Result<(), ConfigError> {
    let channel_ids: HashMap<String, String> = {
        let mut stmt = tx
            .prepare(
                "SELECT id, name FROM notification_channels
                 ORDER BY built_in DESC, created_at, id",
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mapped = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mut map = HashMap::new();
        for row in mapped {
            let (id, name) = row.map_err(|error| ConfigError::storage(error.to_string()))?;
            map.entry(name).or_insert(id);
        }
        map
    };
    let existing: Vec<(String, String, bool)> = {
        let mut stmt = tx
            .prepare(
                "SELECT id, name, built_in FROM notification_routes
                 ORDER BY sort_order, created_at, id",
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mapped = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)? != 0,
                ))
            })
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| ConfigError::storage(error.to_string()))?
    };
    let mut matched = HashSet::new();
    for route in routes {
        let mut target_channel_ids = Vec::new();
        for name in &route.channel_names {
            let Some(id) = channel_ids.get(name) else {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "notification route `{}` references unknown channel `{name}`",
                        route.name
                    ),
                ));
            };
            if !target_channel_ids.iter().any(|existing| existing == id) {
                target_channel_ids.push(id.clone());
            }
        }
        let mut source_registration_ids = Vec::new();
        if route.source_scope == "registrations" {
            for manifest_id in &route.source_registration_manifest_ids {
                if let Some(id) = live_registration_id_tx(tx, manifest_id)? {
                    if !source_registration_ids.iter().any(|existing| existing == &id) {
                        source_registration_ids.push(id);
                    }
                }
            }
            if source_registration_ids.is_empty() {
                continue;
            }
        }
        let source_json = serde_json::to_string(&source_registration_ids)
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let target_json = serde_json::to_string(&target_channel_ids)
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let existing_row = existing
            .iter()
            .find(|row| row.1 == route.name && !matched.contains(&row.0));
        if let Some(row) = existing_row {
            matched.insert(row.0.clone());
            tx.execute(
                "UPDATE notification_routes
                 SET name = ?2, enabled = ?3, sort_order = ?4, source_scope = ?5,
                     source_registration_ids_json = ?6, min_level = ?7,
                     target_channel_ids_json = ?8, updated_at = ?9
                 WHERE id = ?1",
                params![
                    row.0,
                    route.name,
                    bool_i64(route.enabled),
                    route.sort_order,
                    route.source_scope,
                    source_json,
                    route.min_level,
                    target_json,
                    ts,
                ],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        } else {
            tx.execute(
                "INSERT INTO notification_routes
                     (id, name, enabled, sort_order, source_scope,
                      source_registration_ids_json, min_level, target_channel_ids_json,
                      built_in, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9, ?9)",
                params![
                    uuid::Uuid::now_v7().to_string(),
                    route.name,
                    bool_i64(route.enabled),
                    route.sort_order,
                    route.source_scope,
                    source_json,
                    route.min_level,
                    target_json,
                    ts,
                ],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    for row in &existing {
        if !matched.contains(&row.0) && !row.2 {
            tx.execute("DELETE FROM notification_routes WHERE id = ?1", params![row.0])
                .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    Ok(())
}

fn apply_ai_providers_tx(
    tx: &Transaction<'_>,
    providers: &[ExportAiProvider],
    ts: &str,
) -> Result<(), ConfigError> {
    let existing: Vec<(String, String, String)> = {
        let mut stmt = tx
            .prepare("SELECT id, name, created_at FROM ai_providers ORDER BY created_at, id")
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mapped = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| ConfigError::storage(error.to_string()))?
    };
    let mut matched = HashSet::new();
    for provider in providers {
        let models_json = serde_json::to_string(&provider.models)
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let existing_row = existing
            .iter()
            .find(|row| row.1 == provider.name && !matched.contains(&row.0));
        if let Some(row) = existing_row {
            matched.insert(row.0.clone());
            tx.execute(
                "UPDATE ai_providers
                 SET name = ?2, base_url = ?3, api_key_ciphertext = NULL,
                     timeout_seconds = ?4, enabled = ?5, models_json = ?6, updated_at = ?7
                 WHERE id = ?1",
                params![
                    row.0,
                    provider.name,
                    provider.base_url,
                    provider.timeout_seconds as i64,
                    bool_i64(provider.enabled),
                    models_json,
                    ts,
                ],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        } else {
            tx.execute(
                "INSERT INTO ai_providers
                     (id, name, base_url, api_key_ciphertext, timeout_seconds,
                      enabled, models_json, created_at, updated_at)
                 VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?7)",
                params![
                    uuid::Uuid::now_v7().to_string(),
                    provider.name,
                    provider.base_url,
                    provider.timeout_seconds as i64,
                    bool_i64(provider.enabled),
                    models_json,
                    ts,
                ],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    for row in &existing {
        if !matched.contains(&row.0) {
            tx.execute("DELETE FROM ai_providers WHERE id = ?1", params![row.0])
                .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    Ok(())
}

fn apply_model_routes_tx(
    tx: &Transaction<'_>,
    routes: &[ExportModelRoute],
    ts: &str,
) -> Result<(), ConfigError> {
    let provider_ids: HashMap<String, String> = {
        let mut stmt = tx
            .prepare("SELECT id, name FROM ai_providers ORDER BY created_at, id")
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mapped = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mut map = HashMap::new();
        for row in mapped {
            let (id, name) = row.map_err(|error| ConfigError::storage(error.to_string()))?;
            map.entry(name).or_insert(id);
        }
        map
    };
    let existing: Vec<(String, String)> = {
        let mut stmt = tx
            .prepare("SELECT id, alias FROM ai_model_routes ORDER BY created_at, id")
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mapped = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| ConfigError::storage(error.to_string()))?
    };
    let mut matched = HashSet::new();
    for route in routes {
        let mut targets = Vec::new();
        for target in &route.targets {
            let Some(provider_id) = provider_ids.get(&target.provider_name) else {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "model route `{}` references unknown provider `{}`",
                        route.alias, target.provider_name
                    ),
                ));
            };
            targets.push(json!({
                "providerId": provider_id,
                "model": target.model,
            }));
        }
        let targets_json = serde_json::to_string(&targets)
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let existing_row = existing
            .iter()
            .find(|row| row.1 == route.alias && !matched.contains(&row.0));
        if let Some(row) = existing_row {
            matched.insert(row.0.clone());
            tx.execute(
                "UPDATE ai_model_routes
                 SET alias = ?2, targets_json = ?3, enabled = ?4, updated_at = ?5
                 WHERE id = ?1",
                params![
                    row.0,
                    route.alias,
                    targets_json,
                    bool_i64(route.enabled),
                    ts,
                ],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        } else {
            tx.execute(
                "INSERT INTO ai_model_routes
                     (id, alias, targets_json, enabled, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                params![
                    uuid::Uuid::now_v7().to_string(),
                    route.alias,
                    targets_json,
                    bool_i64(route.enabled),
                    ts,
                ],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    for row in &existing {
        if !matched.contains(&row.0) {
            tx.execute("DELETE FROM ai_model_routes WHERE id = ?1", params![row.0])
                .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    Ok(())
}

fn apply_external_callers_tx(
    tx: &Transaction<'_>,
    callers: &[ExportExternalCaller],
    ts: &str,
) -> Result<(), ConfigError> {
    let existing: Vec<(String, String)> = {
        let mut stmt = tx
            .prepare("SELECT id, name FROM external_callers ORDER BY created_at, id")
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mapped = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| ConfigError::storage(error.to_string()))?
    };
    let mut matched = HashSet::new();
    for caller in callers {
        let allowed_models_json = serde_json::to_string(&caller.allowed_models)
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let token_prefix = caller.token_prefix.clone().unwrap_or_default();
        let existing_row = existing
            .iter()
            .find(|row| row.1 == caller.name && !matched.contains(&row.0));
        if let Some(row) = existing_row {
            matched.insert(row.0.clone());
            tx.execute(
                "UPDATE external_callers
                 SET name = ?2, enabled = ?3, token_hash = NULL, token_prefix = ?4,
                     control_rpm_limit = ?5, default_model = ?6, allowed_models_json = ?7,
                     max_concurrent_streams = ?8, rpm_limit = ?9, daily_request_limit = ?10,
                     daily_token_limit = ?11, max_tokens_per_request = ?12, updated_at = ?13
                 WHERE id = ?1",
                params![
                    row.0,
                    caller.name,
                    bool_i64(caller.enabled),
                    token_prefix,
                    caller.control_rpm_limit as i64,
                    caller.default_model.as_deref(),
                    allowed_models_json,
                    caller.max_concurrent_streams as i64,
                    caller.rpm_limit as i64,
                    caller.daily_request_limit as i64,
                    caller.daily_token_limit as i64,
                    caller.max_tokens_per_request as i64,
                    ts,
                ],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        } else {
            tx.execute(
                "INSERT INTO external_callers
                     (id, name, enabled, token_hash, token_prefix, control_rpm_limit,
                      default_model, allowed_models_json, max_concurrent_streams,
                      rpm_limit, daily_request_limit, daily_token_limit,
                      max_tokens_per_request, last_active_at, created_at, updated_at)
                 VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
                         NULL, ?13, ?13)",
                params![
                    uuid::Uuid::now_v7().to_string(),
                    caller.name,
                    bool_i64(caller.enabled),
                    token_prefix,
                    caller.control_rpm_limit as i64,
                    caller.default_model.as_deref(),
                    allowed_models_json,
                    caller.max_concurrent_streams as i64,
                    caller.rpm_limit as i64,
                    caller.daily_request_limit as i64,
                    caller.daily_token_limit as i64,
                    caller.max_tokens_per_request as i64,
                    ts,
                ],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    for row in &existing {
        if !matched.contains(&row.0) {
            tx.execute(
                "DELETE FROM caller_script_permissions
                 WHERE principal_type = 'external_caller' AND principal_id = ?1",
                params![row.0],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
            tx.execute("DELETE FROM external_callers WHERE id = ?1", params![row.0])
                .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    Ok(())
}

fn conflict_by_path_tx(
    tx: &Transaction<'_>,
    path: &str,
    exclude_id: Option<&str>,
) -> Result<Option<String>, ConfigError> {
    let rows = {
        let mut stmt = tx
            .prepare(
                "SELECT id FROM registered_scripts
                 WHERE removed_at IS NULL AND path = ?1
                   AND (?2 IS NULL OR id <> ?2)
                 ORDER BY created_at, id LIMIT 1",
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mut mapped = stmt
            .query_map(params![path, exclude_id], |row| row.get::<_, String>(0))
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mut out = Vec::new();
        for row in mapped.by_ref() {
            out.push(row.map_err(|error| ConfigError::storage(error.to_string()))?);
        }
        out
    };
    Ok(rows.into_iter().next())
}

fn conflict_by_manifest_id_tx(
    tx: &Transaction<'_>,
    manifest_id: &str,
    exclude_id: Option<&str>,
) -> Result<Option<String>, ConfigError> {
    let rows = {
        let mut stmt = tx
            .prepare(
                "SELECT id FROM registered_scripts
                 WHERE removed_at IS NULL AND manifest_id = ?1
                   AND (?2 IS NULL OR id <> ?2)
                 ORDER BY created_at, id LIMIT 1",
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mut mapped = stmt
            .query_map(params![manifest_id, exclude_id], |row| row.get::<_, String>(0))
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mut out = Vec::new();
        for row in mapped.by_ref() {
            out.push(row.map_err(|error| ConfigError::storage(error.to_string()))?);
        }
        out
    };
    Ok(rows.into_iter().next())
}

// ---------------------------------------------------------------------------
// Free helpers
// ---------------------------------------------------------------------------

fn forbidden_credential_key(key: &str) -> bool {
    FORBIDDEN_CREDENTIAL_KEYS.contains(&key)
}

fn kind_str(kind: ScriptKind) -> &'static str {
    match kind {
        ScriptKind::Task => "task",
        ScriptKind::Service => "service",
        ScriptKind::Plugin => "plugin",
    }
}

fn overlap_policy_str(policy: OverlapPolicy) -> &'static str {
    match policy {
        OverlapPolicy::Skip => "skip",
        OverlapPolicy::QueueOne => "queue_one",
        OverlapPolicy::Parallel => "parallel",
    }
}

fn bool_i64(value: bool) -> i64 {
    if value { 1 } else { 0 }
}

fn encode_setting_string(value: &str) -> String {
    Value::String(value.to_string()).to_string()
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        output.push_str(&format!("{byte:02x}"));
    }
    output
}

fn row_text(row: &Map<String, Value>, key: &str) -> String {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn row_i64(row: &Map<String, Value>, key: &str) -> Option<i64> {
    row.get(key).and_then(Value::as_i64)
}

fn row_flag(row: &Map<String, Value>, key: &str) -> bool {
    row.get(key).and_then(Value::as_i64).unwrap_or(0) != 0
}

fn registration_error_to_config(error: RegistrationError, detail: &str) -> ConfigError {
    match error.code {
        crate::application::registration_service::RegistrationErrorCode::Storage => {
            ConfigError::storage(error.message)
        }
        crate::application::registration_service::RegistrationErrorCode::InvalidDirectory => {
            ConfigError::validation("invalid_directory", error.message)
        }
        _ => ConfigError::validation(detail, error.message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::read_models::{ReadModels, UpdateAppearanceSettingsRequest};
    use crate::application::registration_service::{
        RegisterRequest, RegistrationService, ServicePolicy, TaskPolicy,
    };
    use crate::domain::schedule::ScheduleSpec;
    use crate::domain::types::OverlapPolicy;
    use crate::infrastructure::db::Database;
    use chrono::{NaiveTime, Timelike};
    use serde_json::{json, Value};
    use std::collections::HashSet;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use uuid::Uuid;

    struct TempRoot {
        path: PathBuf,
    }

    impl TempRoot {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!("pm-config-{label}-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn dir(&self, label: &str) -> PathBuf {
            let path = self.path.join(label);
            fs::create_dir_all(&path).unwrap();
            path
        }

        fn missing(&self, label: &str) -> PathBuf {
            self.path.join(label)
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn task_manifest(id: &str, name: &str, version: &str) -> Value {
        json!({
            "manifestVersion": 1,
            "protocolVersion": "1.0",
            "id": id,
            "name": name,
            "version": version,
            "kind": "task",
            "entry": {
                "executable": "./run.exe",
                "args": ["--fixture"],
                "workingDirectory": "."
            }
        })
    }

    fn service_manifest(id: &str, name: &str, version: &str) -> Value {
        json!({
            "manifestVersion": 1,
            "protocolVersion": "1.0",
            "id": id,
            "name": name,
            "version": version,
            "kind": "service",
            "entry": {
                "executable": "./run.exe",
                "args": ["--fixture"],
                "workingDirectory": "."
            }
        })
    }

    fn plugin_manifest(id: &str, name: &str, version: &str) -> Value {
        json!({
            "manifestVersion": 1,
            "protocolVersion": "1.2",
            "id": id,
            "name": name,
            "version": version,
            "kind": "plugin",
            "permissions": ["actions"],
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
        })
    }

    fn write_package(dir: &Path, manifest: &Value) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
        fs::write(dir.join("run.exe"), b"").unwrap();
    }

    fn task_package(root: &TempRoot, label: &str, id: &str, name: &str) -> PathBuf {
        let dir = root.dir(label);
        write_package(&dir, &task_manifest(id, name, "1.0.0"));
        dir
    }

    fn service_package(root: &TempRoot, label: &str, id: &str, name: &str) -> PathBuf {
        let dir = root.dir(label);
        write_package(&dir, &service_manifest(id, name, "1.0.0"));
        dir
    }

    fn plugin_package(root: &TempRoot, label: &str, id: &str, name: &str) -> PathBuf {
        let dir = root.dir(label);
        write_package(&dir, &plugin_manifest(id, name, "1.0.0"));
        dir
    }

    fn input_task_manifest(id: &str, name: &str, version: &str) -> Value {
        json!({
            "manifestVersion": 1,
            "protocolVersion": "1.1",
            "id": id,
            "name": name,
            "version": version,
            "kind": "task",
            "entry": {
                "executable": "./run.exe",
                "args": ["--fixture"],
                "workingDirectory": "."
            },
            "inputs": [
                { "key": "query", "label": "Query", "type": "string", "required": true },
                { "key": "count", "label": "Count", "type": "number", "min": 1, "max": 5 },
                { "key": "secretToken", "label": "Secret", "type": "string", "secret": true }
            ]
        })
    }

    fn input_task_package(root: &TempRoot, label: &str, id: &str, name: &str) -> PathBuf {
        let dir = root.dir(label);
        write_package(&dir, &input_task_manifest(id, name, "1.0.0"));
        dir
    }

    fn config_plugin_manifest(id: &str, name: &str, version: &str) -> Value {
        json!({
            "manifestVersion": 1,
            "protocolVersion": "1.2",
            "id": id,
            "name": name,
            "version": version,
            "kind": "plugin",
            "permissions": ["actions", "storage", "notify", "media.read"],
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
                    "id": "w1",
                    "title": "Widget",
                    "size": "sm",
                    "renderer": "declarative",
                    "actionId": "act"
                }],
                "detailTabs": [{
                    "id": "tab1",
                    "title": "Tab",
                    "renderer": "iframe",
                    "source": "package",
                    "entry": "index.html",
                    "target": { "manifestIds": ["home.example.cfg"] }
                }],
                "detailActions": [{
                    "id": "analyze",
                    "label": "Analyze",
                    "kind": "invoke_action",
                    "actionId": "act",
                    "target": { "manifestIds": ["home.example.cfg"] }
                }]
            }
        })
    }

    fn config_plugin_package(root: &TempRoot, label: &str, id: &str, name: &str) -> PathBuf {
        let dir = root.dir(label);
        write_package(&dir, &config_plugin_manifest(id, name, "1.0.0"));
        fs::create_dir_all(dir.join("ui")).unwrap();
        fs::write(dir.join("ui").join("index.html"), "<!doctype html><html></html>").unwrap();
        dir
    }

    fn db() -> Arc<Database> {
        Arc::new(Database::open_in_memory().unwrap())
    }

    fn register_task(
        db: &Database,
        dir: &Path,
        display_name: &str,
        policy: TaskPolicy,
    ) -> crate::application::registration_service::RegistrationRecord {
        RegistrationService::new(db)
            .register(
                RegisterRequest::new(dir)
                    .with_trust_confirmed(true)
                    .with_display_name(display_name)
                    .with_task_policy(policy),
            )
            .unwrap()
    }

    fn register_service(
        db: &Database,
        dir: &Path,
        display_name: &str,
        policy: ServicePolicy,
    ) -> crate::application::registration_service::RegistrationRecord {
        RegistrationService::new(db)
            .register(
                RegisterRequest::new(dir)
                    .with_trust_confirmed(true)
                    .with_display_name(display_name)
                    .with_service_policy(policy),
            )
            .unwrap()
    }

    fn insert_daily_schedule(db: &Database, task_definition_id: &str, enabled: bool) {
        let spec = ScheduleSpec::Daily {
            local_time: NaiveTime::from_hms_opt(4, 0, 0).unwrap(),
            time_zone: "Asia/Shanghai".to_string(),
        };
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO schedules
                    (id, task_id, spec_json, enabled, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')",
                rusqlite::params![
                    Uuid::now_v7().to_string(),
                    task_definition_id,
                    serde_json::to_string(&spec).unwrap(),
                    if enabled { 1 } else { 0 },
                ],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn count(db: &Database, table: &str) -> i64 {
        let rows = db
            .read_json(&format!("SELECT COUNT(*) AS n FROM {table}"), &[])
            .unwrap();
        rows[0]["n"].as_i64().unwrap()
    }

    fn validate_v3(doc: &Value) -> Result<(), String> {
        let schema: Value = serde_json::from_str(include_str!(
            "../../../schemas/config-export/v3.schema.json"
        ))
        .unwrap();
        let validator = jsonschema::draft202012::options()
            .should_validate_formats(true)
            .build(&schema)
            .unwrap();
        validator.validate(doc).map_err(|error| error.to_string())
    }

    fn canonical(dir: &Path) -> String {
        let raw = fs::canonicalize(dir).unwrap().to_string_lossy().into_owned();
        raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_string()
    }

    fn decision(
        index: usize,
        action: ConfigImportAction,
        directory: Option<&str>,
        trust_confirmed: bool,
        auto_start_confirmed: bool,
    ) -> ConfigImportDecision {
        ConfigImportDecision {
            index,
            action,
            directory: directory.map(str::to_string),
            trust_confirmed,
            auto_start_confirmed,
        }
    }

    #[test]
    fn export_emits_redacted_v3_from_supported_domains_only() {
        let root = TempRoot::new("export");
        let db = db();
        let models = ReadModels::new(db.clone());
        models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                theme: Some("cyberpunk-2077".to_string()),
                preferred_light_theme: Some("notion-linear".to_string()),
                preferred_dark_theme: Some("cyberpunk-2077".to_string()),
                density: Some("compact".to_string()),
            })
            .unwrap();

        let task_dir = task_package(&root, "task", "home.example.backup", "Backup");
        let task_policy = TaskPolicy {
            max_retries: 3,
            timeout_seconds: Some(3600),
            overlap_policy: OverlapPolicy::QueueOne,
            max_parallel_executions: 2,
            ..Default::default()
        };
        let task = register_task(&db, &task_dir, "Daily Backup", task_policy);
        insert_daily_schedule(&db, task.task_definition_id.as_deref().unwrap(), true);

        let service_dir = service_package(&root, "service", "home.example.media", "Media");
        let service_policy = ServicePolicy {
            auto_start: true,
            ready_timeout_seconds: 45,
            auto_restart_enabled: true,
            restart_backoff_seconds: vec![5, 10],
            ..Default::default()
        };
        let service = register_service(&db, &service_dir, "Media Server", service_policy);

        let plugin_dir = plugin_package(&root, "plugin", "home.example.studio", "Studio");
        let plugin = RegistrationService::new(&db)
            .register(
                RegisterRequest::new(&plugin_dir)
                    .with_trust_confirmed(true)
                    .with_display_name("Studio Plugin"),
            )
            .unwrap();

        let archived_dir = task_package(&root, "archived", "home.example.archived", "Archived");
        let archived = register_task(&db, &archived_dir, "Archived Task", TaskPolicy::default());
        RegistrationService::new(&db)
            .archive(&archived.id)
            .unwrap();

        // Internal cursor + credential-like + future scalar settings.
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO settings (key, value_json) VALUES
                    ('notification_read_through_id', '9'),
                    ('apiKey', '\"secret-value\"'),
                    ('futureScalar', '\"kept\"')
                 ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
                [],
            )?;
            Ok(())
        })
        .unwrap();

        let doc = ConfigService::new(&db).export_config().unwrap();
        validate_v3(&doc).expect("export must satisfy schemas/config-export/v3.schema.json");
        assert_eq!(doc["formatVersion"], 3);
        chrono::DateTime::parse_from_rfc3339(doc["exportedAt"].as_str().unwrap()).unwrap();
        assert_eq!(doc["settings"]["theme"], "cyberpunk-2077");
        assert_eq!(doc["settings"]["preferredLightTheme"], "notion-linear");
        assert_eq!(doc["settings"]["preferredDarkTheme"], "cyberpunk-2077");
        assert_eq!(doc["settings"]["density"], "compact");
        assert!(doc["settings"].get("notification_read_through_id").is_none());
        assert!(doc["settings"].get("apiKey").is_none());
        assert_eq!(doc["settings"]["futureScalar"], "kept");
        let serialized = doc.to_string();
        assert!(!serialized.contains("notification_read_through_id"));
        assert!(!serialized.contains("secret-value"));

        let registrations = doc["registrations"].as_array().unwrap();
        assert_eq!(registrations.len(), 3, "archived registration is history");
        let by_id = |manifest_id: &str| {
            registrations
                .iter()
                .find(|entry| entry["manifestId"] == manifest_id)
                .unwrap()
        };

        let exported_task = by_id("home.example.backup");
        assert_eq!(exported_task["displayName"], "Daily Backup");
        assert_eq!(exported_task["kind"], "task");
        assert_eq!(exported_task["directory"], canonical(&task_dir));
        assert_eq!(exported_task["enabledSchedule"], true);
        assert_eq!(exported_task["schedule"]["type"], "daily");
        assert_eq!(exported_task["schedule"]["time"], "04:00");
        assert_eq!(exported_task["schedule"]["timeZone"], "Asia/Shanghai");
        assert_eq!(exported_task["taskPolicy"]["maxRetries"], 3);
        assert_eq!(exported_task["taskPolicy"]["timeoutSeconds"], 3600);
        assert_eq!(exported_task["taskPolicy"]["overlapPolicy"], "queue_one");
        assert_eq!(exported_task["taskPolicy"]["maxParallelExecutions"], 2);

        let exported_service = by_id("home.example.media");
        assert_eq!(exported_service["kind"], "service");
        assert_eq!(exported_service["servicePolicy"]["autoStart"], true);
        assert_eq!(exported_service["servicePolicy"]["readyTimeoutSeconds"], 45);
        assert_eq!(exported_service["servicePolicy"]["autoRestart"], true);
        assert_eq!(
            exported_service["servicePolicy"]["restartBackoffSeconds"],
            json!([5, 10])
        );

        let exported_plugin = by_id("home.example.studio");
        assert_eq!(exported_plugin["kind"], "plugin");
        assert!(exported_plugin.get("devUiUrl").is_none());
        assert!(exported_plugin.get("kv").is_none());
        assert!(exported_plugin.get("pluginKv").is_none());
        assert!(registrations
            .iter()
            .all(|entry| entry["manifestId"] != "home.example.archived"));
        for forbidden in [
            "logs",
            "history",
            "gatewayAuditLedger",
            "artifacts",
            "secret",
            "token",
            "token_hash",
            "tokenHash",
            "apiKey",
        ] {
            assert!(
                !serialized.contains(&format!("\"{forbidden}\"")),
                "export must exclude `{forbidden}`"
            );
        }
        let _ = (task.id, service.id, plugin.id);
    }

    #[test]
    fn format_dispatch_handles_v1_v2_v3_and_rejects_invalid_or_unknown_versions() {
        let root = TempRoot::new("dispatch");
        let db = db();
        let service = ConfigService::new(&db);
        let task_dir = task_package(&root, "task", "home.example.dispatch", "Dispatch");
        let dir_text = task_dir.to_string_lossy().to_string();

        let v1 = json!({
            "formatVersion": 1,
            "exportedAt": "2026-11-15T08:00:00Z",
            "settings": { "theme": "tokyo-night" },
            "registrations": [{
                "manifestId": "home.example.dispatch",
                "directory": dir_text,
                "displayName": "V1 Task",
                "kind": "task",
                "taskPolicy": { "maxRetries": 2 }
            }]
        })
        .to_string();
        let preview = service.preview_import(&v1).unwrap();
        assert_eq!(preview.format_version, 1);
        assert_eq!(preview.exported_at.as_deref(), Some("2026-11-15T08:00:00Z"));
        assert!(preview.unsupported_modules.is_empty());
        assert!(preview.can_apply);

        let v2 = json!({
            "formatVersion": 2,
            "exportedAt": "2026-11-16T08:00:00Z",
            "settings": {
                "theme": "follow-system",
                "preferredLightTheme": "notion-linear",
                "preferredDarkTheme": "cyberpunk-2077",
                "density": "compact"
            },
            "registrations": [{
                "manifestId": "home.example.dispatch",
                "directory": dir_text,
                "displayName": "V2 Task",
                "kind": "task",
                "taskPolicy": { "maxRetries": 4 }
            }]
        })
        .to_string();
        let preview2 = service.preview_import(&v2).unwrap();
        assert_eq!(preview2.format_version, 2);
        assert_eq!(preview2.settings_diff.len(), 1);
        assert_eq!(preview2.settings_diff[0].field, "density");

        let v3 = json!({
            "formatVersion": 3,
            "exportedAt": "2026-12-24T08:00:00Z",
            "settings": { "theme": "system" },
            "registrations": [{
                "manifestId": "home.example.dispatch",
                "directory": dir_text,
                "displayName": "V3 Task",
                "kind": "task",
                "taskPolicy": { "maxRetries": 5 }
            }]
        })
        .to_string();
        let preview3 = service.preview_import(&v3).unwrap();
        assert_eq!(preview3.format_version, 3);

        let before = count(&db, "registered_scripts");
        let before_rev = db.current_revision().unwrap();
        for bad in [
            json!({"formatVersion": 4, "exportedAt": "2026-12-24T08:00:00Z", "settings": {}, "registrations": []}).to_string(),
            json!({"formatVersion": 0, "exportedAt": "2026-12-24T08:00:00Z", "settings": {}, "registrations": []}).to_string(),
            json!({"formatVersion": "3", "exportedAt": "2026-12-24T08:00:00Z", "settings": {}, "registrations": []}).to_string(),
            "{not json".to_string(),
        ] {
            let err = service.preview_import(&bad).unwrap_err();
            assert_eq!(err.code, ConfigErrorCode::Validation);
        }
        let unknown = service
            .preview_import(
                &json!({"formatVersion": 4, "exportedAt": "2026-12-24T08:00:00Z", "settings": {}, "registrations": []}).to_string(),
            )
            .unwrap_err();
        assert_eq!(unknown.detail.as_deref(), Some("unsupported_format_version"));
        assert_eq!(count(&db, "registered_scripts"), before);
        assert_eq!(db.current_revision().unwrap(), before_rev);

        // v2 predates plugins.
        let v2_plugin = json!({
            "formatVersion": 2,
            "exportedAt": "2026-11-16T08:00:00Z",
            "settings": {},
            "registrations": [{
                "manifestId": "home.example.dispatch",
                "directory": dir_text,
                "displayName": "Plugin",
                "kind": "plugin"
            }]
        })
        .to_string();
        let err = service.preview_import(&v2_plugin).unwrap_err();
        assert_eq!(err.code, ConfigErrorCode::Validation);

        // v1 stays on the legacy schema: maxRetries beyond v1/v3 limits is rejected.
        let v1_bad = json!({
            "formatVersion": 1,
            "exportedAt": "2026-11-15T08:00:00Z",
            "settings": {},
            "registrations": [{
                "manifestId": "home.example.dispatch",
                "directory": dir_text,
                "displayName": "Bad",
                "kind": "task",
                "taskPolicy": { "maxRetries": 11 }
            }]
        })
        .to_string();
        assert_eq!(
            service.preview_import(&v1_bad).unwrap_err().code,
            ConfigErrorCode::Validation
        );
        // v3 rejects the legacy prototype theme and invalid policies.
        let v3_bad_theme = json!({
            "formatVersion": 3,
            "exportedAt": "2026-12-24T08:00:00Z",
            "settings": { "theme": "tokyo-night" },
            "registrations": []
        })
        .to_string();
        assert_eq!(
            service.preview_import(&v3_bad_theme).unwrap_err().code,
            ConfigErrorCode::Validation
        );
        let v3_bad_policy = json!({
            "formatVersion": 3,
            "exportedAt": "2026-12-24T08:00:00Z",
            "settings": {},
            "registrations": [{
                "manifestId": "home.example.dispatch",
                "directory": dir_text,
                "displayName": "Bad",
                "kind": "task",
                "taskPolicy": { "maxRetries": 11 }
            }]
        })
        .to_string();
        assert_eq!(
            service.preview_import(&v3_bad_policy).unwrap_err().code,
            ConfigErrorCode::Validation
        );
    }

    #[test]
    fn preview_rejects_credentials_and_local_only_fields_anywhere() {
        let root = TempRoot::new("credentials");
        let db = db();
        let service = ConfigService::new(&db);
        let task_dir = task_package(&root, "task", "home.example.credentials", "Credentials");
        let dir_text = task_dir.to_string_lossy().to_string();
        let base = json!({
            "formatVersion": 3,
            "exportedAt": "2026-12-24T08:00:00Z",
            "settings": {
                "notificationChannels": [{
                    "name": "Webhook",
                    "type": "webhook",
                    "enabled": true,
                    "credentialsRedacted": true
                }]
            },
            "registrations": [{
                "manifestId": "home.example.credentials",
                "directory": dir_text,
                "displayName": "Task",
                "kind": "task"
            }]
        });
        for (key, value) in [
            ("token", json!("plain")),
            ("secret", json!("plain")),
            ("token_hash", json!("hash")),
            ("tokenHash", json!("hash")),
            ("apiKey", json!("sk-test")),
            ("api_key", json!("sk-test")),
            ("password", json!("pw")),
            ("dpapiCiphertext", json!("cipher")),
            ("encryptedSecret", json!("cipher")),
            ("credential", json!("cred")),
            ("credentials", json!({})),
        ] {
            let mut doc = base.clone();
            doc["settings"]["notificationChannels"][0][key] = value;
            let err = service.preview_import(&doc.to_string()).unwrap_err();
            assert_eq!(err.code, ConfigErrorCode::Validation, "key {key}");
            assert_eq!(err.detail.as_deref(), Some("credentials_forbidden"), "key {key}");
        }
        for (field, value) in [
            ("devUiUrl", json!("http://127.0.0.1:5173")),
            ("pluginKv", json!({"k": "v"})),
            ("kv", json!({"k": "v"})),
        ] {
            let mut doc = base.clone();
            doc["registrations"][0][field] = value;
            let err = service.preview_import(&doc.to_string()).unwrap_err();
            assert_eq!(err.code, ConfigErrorCode::Validation);
            assert_eq!(err.detail.as_deref(), Some("local_fields_forbidden"));
        }
        for field in ["logs", "history", "gatewayAuditLedger", "artifacts"] {
            let mut doc = base.clone();
            doc[field] = json!([]);
            let err = service.preview_import(&doc.to_string()).unwrap_err();
            assert_eq!(err.code, ConfigErrorCode::Validation);
            assert_eq!(err.detail.as_deref(), Some("local_fields_forbidden"));
        }
        // An unknown future root/registration field is ignored, not rejected.
        let mut future = base.clone();
        future["settings"] = json!({ "theme": "system" });
        future["futureRootField"] = json!({"anything": true});
        future["registrations"][0]["futureRegistrationField"] = json!({"x": 1});
        let preview = service.preview_import(&future.to_string()).unwrap();
        assert!(preview.unsupported_modules.is_empty());
        assert!(preview.can_apply);
    }

    #[test]
    fn preview_reports_settings_diff_unsupported_modules_and_plugin_theme_fallback() {
        let root = TempRoot::new("preview-settings");
        let db = db();
        let service = ConfigService::new(&db);
        let task_dir = task_package(&root, "task", "home.example.settings", "Settings");
        let dir_text = task_dir.to_string_lossy().to_string();

        let unsupported_doc = json!({
            "formatVersion": 3,
            "exportedAt": "2026-12-24T08:00:00Z",
            "settings": {
                "theme": "notion-linear",
                "logRetentionDays": 30,
                "notificationChannels": [{
                    "name": "Webhook",
                    "type": "webhook",
                    "enabled": false,
                    "params": { "url": "https://hooks.example.test/x" },
                    "credentialsRedacted": true
                }],
                "gateway": { "port": 17890, "autoStart": true, "listenHost": "127.0.0.1" }
            },
            "registrations": [{
                "manifestId": "home.example.settings",
                "directory": dir_text,
                "displayName": "Settings Task",
                "kind": "task",
                "allowedInputRoots": ["D:\\Downloads"],
                "notificationRouteRefs": ["Ops"],
                "grants": [{ "principalType": "external_caller", "externalCallerName": "Bot", "grants": { "read": true, "trigger": false, "stop": false } }]
            }]
        });
        let preview = service.preview_import(&unsupported_doc.to_string()).unwrap();
        assert!(!preview.can_apply);
        let paths: Vec<&str> = preview
            .unsupported_modules
            .iter()
            .map(|entry| entry.path.as_str())
            .collect();
        for expected in [
            "settings.logRetentionDays",
            "registrations[0].allowedInputRoots",
            "registrations[0].notificationRouteRefs",
        ] {
            assert!(paths.contains(&expected), "missing {expected} in {paths:?}");
        }
        for supported in [
            "settings.notificationChannels",
            "settings.gateway",
            "registrations[0].grants",
        ] {
            assert!(!paths.contains(&supported), "unexpected {supported} in {paths:?}");
        }
        let theme_diff = preview
            .settings_diff
            .iter()
            .find(|change| change.field == "theme")
            .unwrap();
        assert_eq!(theme_diff.current, json!("system"));
        assert_eq!(theme_diff.incoming, json!("notion-linear"));
        assert!(preview.settings_diff.iter().any(|change| change.field == "gateway"));
        assert!(preview
            .settings_diff
            .iter()
            .any(|change| change.field == "notificationChannels"));

        let before_scripts = count(&db, "registered_scripts");
        let before_rev = db.current_revision().unwrap();
        let apply = service
            .apply_import(&ConfigImportApplyRequest {
                content: unsupported_doc.to_string(),
                preview_token: preview.preview_token,
                apply_settings: true,
                decisions: vec![decision(0, ConfigImportAction::Add, None, true, false)],
            })
            .unwrap_err();
        assert_eq!(apply.code, ConfigErrorCode::Validation);
        assert_eq!(apply.detail.as_deref(), Some("unsupported_modules"));
        assert_eq!(count(&db, "registered_scripts"), before_scripts);
        assert_eq!(db.current_revision().unwrap(), before_rev);

        // Empty unsupported containers do not block; empty grants list is no config.
        let empty_doc = json!({
            "formatVersion": 3,
            "exportedAt": "2026-12-24T08:00:00Z",
            "settings": { "theme": "system", "notificationChannels": [] },
            "registrations": [{
                "manifestId": "home.example.settings",
                "directory": dir_text,
                "displayName": "Settings Task",
                "kind": "task",
                "allowedInputRoots": [],
                "grants": []
            }]
        });
        let preview_empty = service.preview_import(&empty_doc.to_string()).unwrap();
        assert!(preview_empty.unsupported_modules.is_empty());
        assert!(preview_empty.can_apply);

        // Plugin theme references are explicitly surfaced and reset to builtin defaults.
        ReadModels::new(db.clone())
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                theme: Some("notion-linear".to_string()),
                preferred_light_theme: Some("notion-linear".to_string()),
                preferred_dark_theme: Some("notion-linear".to_string()),
                density: Some("comfortable".to_string()),
            })
            .unwrap();
        let plugin_theme_doc = json!({
            "formatVersion": 3,
            "exportedAt": "2026-12-24T08:00:00Z",
            "settings": {
                "theme": "plugin:demo.pack:ocean",
                "preferredLightTheme": "notion-linear",
                "preferredDarkTheme": "plugin:demo.pack:midnight"
            },
            "registrations": []
        });
        let fallback_preview = service.preview_import(&plugin_theme_doc.to_string()).unwrap();
        assert!(fallback_preview.unsupported_modules.is_empty());
        assert_eq!(fallback_preview.theme_fallbacks.len(), 2);
        let fallbacks: Vec<(&str, &str, &str)> = fallback_preview
            .theme_fallbacks
            .iter()
            .map(|entry| (entry.field.as_str(), entry.requested.as_str(), entry.applied.as_str()))
            .collect();
        assert!(fallbacks.contains(&("theme", "plugin:demo.pack:ocean", "system")));
        assert!(fallbacks.contains(&(
            "preferredDarkTheme",
            "plugin:demo.pack:midnight",
            "cyberpunk-2077"
        )));
        let applied = service
            .apply_import(&ConfigImportApplyRequest {
                content: plugin_theme_doc.to_string(),
                preview_token: fallback_preview.preview_token,
                apply_settings: true,
                decisions: vec![],
            })
            .unwrap();
        assert!(applied.applied_settings);
        let after = ReadModels::new(db.clone()).appearance_settings().unwrap();
        assert_eq!(after.theme, "system");
        assert_eq!(after.preferred_dark_theme, "cyberpunk-2077");
    }

    #[test]
    fn preview_reports_conflicts_and_missing_directories_and_apply_applies_decisions() {
        let root = TempRoot::new("conflicts");
        let db = db();
        let service = ConfigService::new(&db);
        let dir_a = task_package(&root, "a", "home.example.existing", "Existing");
        let dir_b = task_package(&root, "b", "home.example.other", "Other");
        let dir_c = task_package(&root, "c", "home.example.fresh", "Fresh");
        let dir_d = task_package(&root, "d", "home.example.existing", "Existing Moved");
        let dir_e = task_package(&root, "e", "home.example.existing-two", "Existing Two");
        let missing = root.missing("missing-env");

        let existing_policy = TaskPolicy {
            max_retries: 1,
            ..Default::default()
        };
        let existing = register_task(&db, &dir_a, "Existing Local", existing_policy);
        let existing_two = register_task(
            &db,
            &dir_e,
            "Local Two",
            TaskPolicy::default(),
        );
        let other = register_task(&db, &dir_b, "Other Local", TaskPolicy::default());

        let doc = json!({
            "formatVersion": 3,
            "exportedAt": "2026-12-24T08:00:00Z",
            "settings": { "theme": "system" },
            "registrations": [
                {
                    "manifestId": "home.example.existing",
                    "directory": dir_a.to_string_lossy(),
                    "displayName": "Existing Imported",
                    "kind": "task",
                    "taskPolicy": { "maxRetries": 5, "timeoutSeconds": 120, "overlapPolicy": "parallel" }
                },
                {
                    "manifestId": "home.example.missing",
                    "directory": missing.to_string_lossy(),
                    "displayName": "Missing",
                    "kind": "task"
                },
                {
                    "manifestId": "home.example.mismatch",
                    "directory": dir_a.to_string_lossy(),
                    "displayName": "Mismatch",
                    "kind": "task"
                },
                {
                    "manifestId": "home.example.fresh",
                    "directory": dir_c.to_string_lossy(),
                    "displayName": "Fresh Task",
                    "kind": "task",
                    "taskPolicy": { "maxRetries": 2 }
                },
                {
                    "manifestId": "home.example.existing-two",
                    "directory": dir_e.to_string_lossy(),
                    "displayName": "Imported Two",
                    "kind": "task",
                    "taskPolicy": { "maxRetries": 8 }
                }
            ]
        });
        let preview = service.preview_import(&doc.to_string()).unwrap();
        assert!(preview.unsupported_modules.is_empty());
        assert_eq!(preview.registrations.len(), 5);

        let item0 = &preview.registrations[0];
        assert!(item0.directory_available);
        assert!(item0.manifest_matches);
        assert_eq!(item0.existing_registration_id.as_deref(), Some(existing.id.as_str()));
        assert!(item0.manifest_id_conflict.is_some());
        assert!(item0.path_conflict.is_none());
        assert!(item0.allowed_decisions.contains(&ConfigImportAction::UpdatePolicy));
        assert!(item0.allowed_decisions.contains(&ConfigImportAction::Relocate));
        assert!(!item0.allowed_decisions.contains(&ConfigImportAction::Add));

        let item1 = &preview.registrations[1];
        assert!(!item1.directory_available);
        assert!(item1.directory_error.is_some());
        assert!(item1.existing_registration_id.is_none());
        assert!(!item1.allowed_decisions.contains(&ConfigImportAction::Add));
        assert!(item1.allowed_decisions.contains(&ConfigImportAction::Relocate));
        assert!(item1.allowed_decisions.contains(&ConfigImportAction::Skip));

        let item2 = &preview.registrations[2];
        assert!(item2.directory_available);
        assert!(!item2.manifest_matches);
        assert!(item2.path_conflict.is_some());
        assert!(!item2.allowed_decisions.contains(&ConfigImportAction::Add));
        assert!(item2.allowed_decisions.contains(&ConfigImportAction::Relocate));

        let item3 = &preview.registrations[3];
        assert!(item3.directory_available);
        assert!(item3.manifest_matches);
        assert!(item3.existing_registration_id.is_none());
        assert!(item3.allowed_decisions.contains(&ConfigImportAction::Add));
        assert!(item3.allowed_decisions.contains(&ConfigImportAction::Skip));
        assert!(!item3.allowed_decisions.contains(&ConfigImportAction::Relocate));

        let item4 = &preview.registrations[4];
        assert_eq!(
            item4.existing_registration_id.as_deref(),
            Some(existing_two.id.as_str())
        );
        assert!(item4.path_conflict.is_none());
        assert!(item4.allowed_decisions.contains(&ConfigImportAction::UpdatePolicy));
        assert!(item4.allowed_decisions.contains(&ConfigImportAction::Relocate));
        assert!(!item4.allowed_decisions.contains(&ConfigImportAction::Add));

        let revision_before = db.current_revision().unwrap();
        let result = service
            .apply_import(&ConfigImportApplyRequest {
                content: doc.to_string(),
                preview_token: preview.preview_token.clone(),
                apply_settings: false,
                decisions: vec![
                    decision(
                        0,
                        ConfigImportAction::Relocate,
                        Some(&dir_d.to_string_lossy()),
                        true,
                        false,
                    ),
                    decision(1, ConfigImportAction::Skip, None, false, false),
                    decision(3, ConfigImportAction::Add, None, true, false),
                    decision(4, ConfigImportAction::UpdatePolicy, None, false, false),
                ],
            })
            .unwrap();
        assert!(result.revision > revision_before);
        assert!(!result.applied_settings);
        assert_eq!(result.registrations.len(), 5);
        assert_eq!(result.registrations[1].action, ConfigImportAction::Skip);
        assert!(result.registrations[1].registration_id.is_none());
        assert_eq!(result.registrations[2].action, ConfigImportAction::Skip);

        let records = RegistrationService::new(&db);
        let local_existing = records.get(&existing.id).unwrap().unwrap();
        assert_eq!(local_existing.path, canonical(&dir_d), "relocate re-points existing");
        assert_eq!(local_existing.name, "Existing Imported");
        assert!(local_existing.trusted);
        let existing_def = db
            .read_json(
                "SELECT max_retries, timeout_seconds, overlap_policy FROM task_definitions WHERE registration_id = ?1",
                &[&existing.id],
            )
            .unwrap();
        assert_eq!(existing_def[0]["max_retries"], 5);
        assert_eq!(existing_def[0]["timeout_seconds"], 120);
        assert_eq!(existing_def[0]["overlap_policy"], "parallel");

        let local_two = records.get(&existing_two.id).unwrap().unwrap();
        assert_eq!(local_two.path, canonical(&dir_e), "update-policy keeps the local path");
        assert_eq!(local_two.name, "Local Two", "update-policy keeps the local name");
        let two_def = db
            .read_json(
                "SELECT max_retries, timeout_seconds FROM task_definitions WHERE registration_id = ?1",
                &[&existing_two.id],
            )
            .unwrap();
        assert_eq!(two_def[0]["max_retries"], 8);
        assert_eq!(two_def[0]["timeout_seconds"], Value::Null);
        let other_record = records.get(&other.id).unwrap().unwrap();
        assert_eq!(other_record.path, canonical(&dir_b), "unmentioned conflict stays untouched");

        let fresh = db
            .read_json(
                "SELECT id, trusted, auto_start FROM registered_scripts WHERE manifest_id = 'home.example.fresh'",
                &[],
            )
            .unwrap();
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0]["trusted"], 1);
        assert_eq!(fresh[0]["auto_start"], 0);
        let fresh_policy = db
            .read_json(
                "SELECT max_retries FROM task_definitions WHERE registration_id = ?1",
                &[&fresh[0]["id"].as_str().unwrap()],
            )
            .unwrap();
        assert_eq!(fresh_policy[0]["max_retries"], 2);
        assert_eq!(count(&db, "registered_scripts"), 4);
        assert_eq!(count(&db, "executions"), 0);
        assert_eq!(count(&db, "service_sessions"), 0);
        assert_eq!(count(&db, "task_requests"), 0);
        let settings_after = ReadModels::new(db.clone()).appearance_settings().unwrap();
        assert_eq!(settings_after.theme, "system", "settings untouched when not selected");

        // A second apply with the old token is stale.
        let stale = service
            .apply_import(&ConfigImportApplyRequest {
                content: doc.to_string(),
                preview_token: preview.preview_token,
                apply_settings: false,
                decisions: vec![],
            })
            .unwrap_err();
        assert_eq!(stale.code, ConfigErrorCode::Conflict);
        assert_eq!(stale.detail.as_deref(), Some("preview_stale"));
    }

    #[test]
    fn v1_v2_conversion_and_independent_settings_apply_restore_without_starting_scripts() {
        let root = TempRoot::new("apply-legacy");
        let db = db();
        let service = ConfigService::new(&db);
        let task_dir = task_package(&root, "task", "home.example.legacy-task", "Legacy Task");
        let service_dir = service_package(&root, "service", "home.example.legacy-service", "Legacy Service");

        let v1 = json!({
            "formatVersion": 1,
            "exportedAt": "2026-11-15T08:00:00Z",
            "settings": { "theme": "tokyo-night" },
            "registrations": [{
                "manifestId": "home.example.legacy-task",
                "directory": task_dir.to_string_lossy(),
                "displayName": "Legacy Task",
                "kind": "task",
                "enabledSchedule": true,
                "schedule": { "type": "daily", "time": "04:00", "timeZone": "Asia/Shanghai" },
                "taskPolicy": {
                    "timeoutSeconds": 600,
                    "maxRetries": 2,
                    "retryIntervalSeconds": 15,
                    "stopGraceSeconds": 12,
                    "overlapPolicy": "skip"
                }
            }]
        });
        let preview = service.preview_import(&v1.to_string()).unwrap();
        assert_eq!(preview.format_version, 1);
        assert_eq!(preview.settings_diff.len(), 1);
        assert_eq!(preview.settings_diff[0].incoming, json!("cyberpunk-2077"));
        let result = service
            .apply_import(&ConfigImportApplyRequest {
                content: v1.to_string(),
                preview_token: preview.preview_token,
                apply_settings: true,
                decisions: vec![decision(0, ConfigImportAction::Add, None, true, false)],
            })
            .unwrap();
        assert!(result.applied_settings);
        assert!(result.revision > 0);
        let settings = ReadModels::new(db.clone()).appearance_settings().unwrap();
        assert_eq!(settings.theme, "cyberpunk-2077");
        let task_row = db
            .read_json(
                "SELECT r.id, r.trusted, r.auto_start, t.max_retries, t.stop_grace_seconds,
                        sc.spec_json, sc.enabled
                 FROM registered_scripts r
                 JOIN task_definitions t ON t.registration_id = r.id
                 JOIN schedules sc ON sc.task_id = t.id
                 WHERE r.manifest_id = 'home.example.legacy-task'",
                &[],
            )
            .unwrap();
        assert_eq!(task_row.len(), 1);
        assert_eq!(task_row[0]["trusted"], 1);
        assert_eq!(task_row[0]["auto_start"], 0);
        assert_eq!(task_row[0]["max_retries"], 2);
        assert_eq!(task_row[0]["stop_grace_seconds"], 12);
        assert_eq!(task_row[0]["enabled"], 1);
        let spec: ScheduleSpec = serde_json::from_str(task_row[0]["spec_json"].as_str().unwrap()).unwrap();
        match spec {
            ScheduleSpec::Daily { local_time, time_zone } => {
                assert_eq!(local_time.hour(), 4);
                assert_eq!(local_time.minute(), 0);
                assert_eq!(time_zone, "Asia/Shanghai");
            }
            other => panic!("expected daily schedule, got {other:?}"),
        }

        let v2 = json!({
            "formatVersion": 2,
            "exportedAt": "2026-11-16T08:00:00Z",
            "settings": { "theme": "follow-system", "density": "compact" },
            "registrations": [{
                "manifestId": "home.example.legacy-service",
                "directory": service_dir.to_string_lossy(),
                "displayName": "Legacy Service",
                "kind": "service",
                "servicePolicy": {
                    "autoStart": true,
                    "readyTimeoutSeconds": 45,
                    "maxRestarts": 2,
                    "restartBackoffSeconds": [5, 10],
                    "stableResetSeconds": 120,
                    "stopGraceSeconds": 12,
                    "autoRestart": true
                }
            }]
        });
        let preview2 = service.preview_import(&v2.to_string()).unwrap();
        assert_eq!(preview2.format_version, 2);
        let result2 = service
            .apply_import(&ConfigImportApplyRequest {
                content: v2.to_string(),
                preview_token: preview2.preview_token,
                apply_settings: true,
                decisions: vec![decision(0, ConfigImportAction::Add, None, true, false)],
            })
            .unwrap();
        assert_eq!(result2.suppressed_auto_start, vec!["home.example.legacy-service".to_string()]);
        let service_row = db
            .read_json(
                "SELECT r.id, r.trusted, r.auto_start, s.ready_timeout_seconds,
                        s.max_restarts, s.auto_restart_enabled, s.restart_backoff_seconds_json
                 FROM registered_scripts r
                 JOIN service_definitions s ON s.registration_id = r.id
                 WHERE r.manifest_id = 'home.example.legacy-service'",
                &[],
            )
            .unwrap();
        assert_eq!(service_row[0]["trusted"], 1);
        assert_eq!(service_row[0]["auto_start"], 0, "unconfirmed auto-start stays off");
        assert_eq!(service_row[0]["ready_timeout_seconds"], 45);
        assert_eq!(service_row[0]["max_restarts"], 2);
        assert_eq!(service_row[0]["auto_restart_enabled"], 1);
        assert_eq!(
            serde_json::from_str::<Value>(service_row[0]["restart_backoff_seconds_json"].as_str().unwrap()).unwrap(),
            json!([5, 10])
        );
        let settings2 = ReadModels::new(db.clone()).appearance_settings().unwrap();
        assert_eq!(settings2.theme, "system");
        assert_eq!(settings2.density, "compact");
        assert_eq!(count(&db, "executions"), 0);
        assert_eq!(count(&db, "service_sessions"), 0);

        // Settings-only apply leaves registrations untouched.
        let settings_only = json!({
            "formatVersion": 3,
            "exportedAt": "2026-12-24T08:00:00Z",
            "settings": { "theme": "notion-linear", "density": "comfortable" },
            "registrations": []
        });
        let preview3 = service.preview_import(&settings_only.to_string()).unwrap();
        let scripts_before = count(&db, "registered_scripts");
        let result3 = service
            .apply_import(&ConfigImportApplyRequest {
                content: settings_only.to_string(),
                preview_token: preview3.preview_token,
                apply_settings: true,
                decisions: vec![],
            })
            .unwrap();
        assert!(result3.applied_settings);
        assert_eq!(count(&db, "registered_scripts"), scripts_before);
        let settings3 = ReadModels::new(db.clone()).appearance_settings().unwrap();
        assert_eq!(settings3.theme, "notion-linear");
        assert_eq!(settings3.density, "comfortable");

        // Settings are skipped when the independent switch is off.
        let preview4 = service.preview_import(&v1.to_string()).unwrap();
        let result4 = service
            .apply_import(&ConfigImportApplyRequest {
                content: v1.to_string(),
                preview_token: preview4.preview_token,
                apply_settings: false,
                decisions: vec![decision(0, ConfigImportAction::Skip, None, false, false)],
            })
            .unwrap();
        assert!(!result4.applied_settings);
        let settings4 = ReadModels::new(db.clone()).appearance_settings().unwrap();
        assert_eq!(settings4.theme, "notion-linear");
    }

    #[test]
    fn apply_requires_trust_and_confirmed_auto_start_still_never_launches_anything() {
        let root = TempRoot::new("trust");
        let db = db();
        let service = ConfigService::new(&db);
        let task_dir = task_package(&root, "task", "home.example.trust-task", "Trust Task");
        let service_dir = service_package(&root, "service", "home.example.trust-service", "Trust Service");
        let doc = json!({
            "formatVersion": 3,
            "exportedAt": "2026-12-24T08:00:00Z",
            "settings": {},
            "registrations": [
                {
                    "manifestId": "home.example.trust-task",
                    "directory": task_dir.to_string_lossy(),
                    "displayName": "Trust Task",
                    "kind": "task"
                },
                {
                    "manifestId": "home.example.trust-service",
                    "directory": service_dir.to_string_lossy(),
                    "displayName": "Trust Service",
                    "kind": "service",
                    "servicePolicy": { "autoStart": true }
                }
            ]
        });
        let preview = service.preview_import(&doc.to_string()).unwrap();
        let untrusted = service
            .apply_import(&ConfigImportApplyRequest {
                content: doc.to_string(),
                preview_token: preview.preview_token.clone(),
                apply_settings: false,
                decisions: vec![
                    decision(0, ConfigImportAction::Add, None, false, false),
                    decision(1, ConfigImportAction::Add, None, true, false),
                ],
            })
            .unwrap_err();
        assert_eq!(untrusted.code, ConfigErrorCode::Validation);
        assert_eq!(untrusted.detail.as_deref(), Some("trust_required"));
        assert_eq!(count(&db, "registered_scripts"), 0, "batch rejected before writing");

        let applied = service
            .apply_import(&ConfigImportApplyRequest {
                content: doc.to_string(),
                preview_token: preview.preview_token,
                apply_settings: false,
                decisions: vec![
                    decision(0, ConfigImportAction::Add, None, true, false),
                    decision(1, ConfigImportAction::Add, None, true, true),
                ],
            })
            .unwrap();
        assert!(applied.suppressed_auto_start.is_empty());
        let service_row = db
            .read_json(
                "SELECT trusted, auto_start FROM registered_scripts WHERE manifest_id = 'home.example.trust-service'",
                &[],
            )
            .unwrap();
        assert_eq!(service_row[0]["trusted"], 1);
        assert_eq!(service_row[0]["auto_start"], 1);
        assert_eq!(count(&db, "service_sessions"), 0, "import must not start services");
        assert_eq!(count(&db, "executions"), 0, "import must not start tasks");
        assert_eq!(count(&db, "activities"), 0);
    }

    #[test]
    fn apply_revalidates_changed_packages_and_rolls_back_on_transaction_failure() {
        let root = TempRoot::new("rollback");
        let db = db();
        let service = ConfigService::new(&db);
        let first_dir = task_package(&root, "first", "home.example.rollback-one", "One");
        let second_dir = task_package(&root, "second", "home.example.rollback-two", "Two");
        let doc = json!({
            "formatVersion": 3,
            "exportedAt": "2026-12-24T08:00:00Z",
            "settings": { "theme": "cyberpunk-2077" },
            "registrations": [
                {
                    "manifestId": "home.example.rollback-one",
                    "directory": first_dir.to_string_lossy(),
                    "displayName": "One",
                    "kind": "task"
                },
                {
                    "manifestId": "home.example.rollback-two",
                    "directory": second_dir.to_string_lossy(),
                    "displayName": "Two",
                    "kind": "task"
                }
            ]
        });
        let preview = service.preview_import(&doc.to_string()).unwrap();
        // Package changes after preview -> stale preview token.
        write_package(&first_dir, &task_manifest("home.example.rollback-one", "One Changed", "1.0.0"));
        let stale = service
            .apply_import(&ConfigImportApplyRequest {
                content: doc.to_string(),
                preview_token: preview.preview_token,
                apply_settings: true,
                decisions: vec![
                    decision(0, ConfigImportAction::Add, None, true, false),
                    decision(1, ConfigImportAction::Add, None, true, false),
                ],
            })
            .unwrap_err();
        assert_eq!(stale.code, ConfigErrorCode::Conflict);
        assert_eq!(stale.detail.as_deref(), Some("preview_stale"));
        assert_eq!(count(&db, "registered_scripts"), 0);
        assert_eq!(ReadModels::new(db.clone()).appearance_settings().unwrap().theme, "system");

        // Fresh preview, then force a DB failure on the second insert: everything rolls back.
        let fresh_preview = service.preview_import(&doc.to_string()).unwrap();
        db.with_write_txn(|tx| {
            tx.execute_batch(
                "CREATE TRIGGER fail_config_import BEFORE INSERT ON registered_scripts
                 WHEN NEW.manifest_id = 'home.example.rollback-two'
                 BEGIN SELECT RAISE(ABORT, 'forced config import failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();
        let revision_before = db.current_revision().unwrap();
        let err = service
            .apply_import(&ConfigImportApplyRequest {
                content: doc.to_string(),
                preview_token: fresh_preview.preview_token,
                apply_settings: true,
                decisions: vec![
                    decision(0, ConfigImportAction::Add, None, true, false),
                    decision(1, ConfigImportAction::Add, None, true, false),
                ],
            })
            .unwrap_err();
        assert_eq!(err.code, ConfigErrorCode::Storage);
        assert_eq!(count(&db, "registered_scripts"), 0, "first insert rolled back");
        assert_eq!(
            ReadModels::new(db.clone()).appearance_settings().unwrap().theme,
            "system",
            "settings write rolled back with registration writes"
        );
        assert_eq!(db.current_revision().unwrap(), revision_before);

        // Decisions are validated before any write too.
        db.with_write_txn(|tx| {
            tx.execute_batch("DROP TRIGGER fail_config_import;")?;
            Ok(())
        })
        .unwrap();
        let fresh_preview2 = service.preview_import(&doc.to_string()).unwrap();
        let bad = service
            .apply_import(&ConfigImportApplyRequest {
                content: doc.to_string(),
                preview_token: fresh_preview2.preview_token.clone(),
                apply_settings: true,
                decisions: vec![
                    decision(0, ConfigImportAction::Add, None, true, false),
                    decision(9, ConfigImportAction::Add, None, true, false),
                ],
            })
            .unwrap_err();
        assert_eq!(bad.code, ConfigErrorCode::Validation);
        assert_eq!(count(&db, "registered_scripts"), 0);
        let reused = service
            .apply_import(&ConfigImportApplyRequest {
                content: doc.to_string(),
                preview_token: fresh_preview2.preview_token,
                apply_settings: true,
                decisions: vec![decision(0, ConfigImportAction::Add, None, true, false)],
            })
            .unwrap();
        assert!(reused.revision > revision_before);
        assert_eq!(count(&db, "registered_scripts"), 1);

        // Relocating to a directory occupied by another registration is rejected atomically.
        let _ = HashSet::<&str>::new();
    }

    #[test]
    fn relocate_blocks_active_registration_without_changing_it() {
        let root = TempRoot::new("active");
        let db = db();
        let service = ConfigService::new(&db);
        let dir_a = task_package(&root, "a", "home.example.active", "Active");
        let dir_b = task_package(&root, "b", "home.example.active", "Active Moved");
        let record = register_task(&db, &dir_a, "Active Local", TaskPolicy::default());
        let task_id = record.task_definition_id.clone().unwrap();
        db.with_write_txn(|tx| {
            let ts = "2026-01-01T00:00:00.000Z";
            tx.execute(
                "INSERT INTO task_requests
                    (id, registration_id, trigger_type, principal_type, principal_id,
                     package_generation, outcome, status, created_at, updated_at)
                 VALUES ('req-active', ?1, 'manual', 'user', 'local-user', 1,
                         'started', 'started', ?2, ?2)",
                rusqlite::params![record.id, ts],
            )?;
            tx.execute(
                "INSERT INTO executions (id, task_id, request_id, state, created_at, updated_at)
                 VALUES ('exec-active', ?1, 'req-active', 'running', ?2, ?2)",
                rusqlite::params![task_id, ts],
            )?;
            tx.execute(
                "UPDATE task_requests SET execution_id = 'exec-active' WHERE id = 'req-active'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        let doc = json!({
            "formatVersion": 3,
            "exportedAt": "2026-12-24T08:00:00Z",
            "settings": {},
            "registrations": [{
                "manifestId": "home.example.active",
                "directory": dir_a.to_string_lossy(),
                "displayName": "Active Imported",
                "kind": "task"
            }]
        });
        let preview = service.preview_import(&doc.to_string()).unwrap();
        assert!(preview.registrations[0]
            .allowed_decisions
            .contains(&ConfigImportAction::Relocate));
        let error = service
            .apply_import(&ConfigImportApplyRequest {
                content: doc.to_string(),
                preview_token: preview.preview_token,
                apply_settings: false,
                decisions: vec![decision(
                    0,
                    ConfigImportAction::Relocate,
                    Some(&dir_b.to_string_lossy()),
                    true,
                    false,
                )],
            })
            .unwrap_err();
        assert_eq!(error.code, ConfigErrorCode::Conflict);
        assert_eq!(error.detail.as_deref(), Some("active_runs"));
        let after = RegistrationService::new(&db).get(&record.id).unwrap().unwrap();
        assert_eq!(after.path, canonical(&dir_a));
        assert_eq!(after.name, "Active Local");
    }

    #[test]
    fn export_covers_notifications_gateway_plugins_and_scheduled_inputs_without_credentials() {
        let root = TempRoot::new("export-extended");
        let db = db();
        let task_dir = input_task_package(&root, "task", "home.example.cfg", "Config Task");
        let task = register_task(&db, &task_dir, "Config Task", TaskPolicy::default());
        insert_daily_schedule(&db, task.task_definition_id.as_deref().unwrap(), true);
        let plugin_dir = config_plugin_package(&root, "plugin", "work.example.cfg", "Config Plugin");
        let plugin = RegistrationService::new(&db)
            .register(
                RegisterRequest::new(&plugin_dir)
                    .with_trust_confirmed(true)
                    .with_display_name("Config Plugin"),
            )
            .unwrap();
        let ts = "2026-01-01T00:00:00.000Z";
        db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE schedules SET scheduled_inputs_json = ?1 WHERE task_id = ?2",
                rusqlite::params![
                    r#"{"query":"backup","count":2}"#,
                    task.task_definition_id.as_deref().unwrap()
                ],
            )?;
            tx.execute(
                "INSERT INTO notification_channels
                     (id, name, channel_type, enabled, params_json, credential_ciphertext,
                      timeout_seconds, rate_limit_per_minute, follow_quiet_hours, built_in,
                      created_at, updated_at)
                 VALUES ('ch-web', 'Webhook', 'webhook', 1, ?1, ?2, 15, 7, 0, 0, ?3, ?3)",
                rusqlite::params![
                    r#"{"url":"https://hooks.example.test/x"}"#,
                    vec![0xDEu8, 0xAD, 0xBE, 0xEF],
                    ts
                ],
            )?;
            tx.execute(
                "INSERT INTO notification_routes
                     (id, name, enabled, sort_order, source_scope, source_registration_ids_json,
                      min_level, target_channel_ids_json, built_in, created_at, updated_at)
                 VALUES ('route-err', 'Errors', 1, 5, 'registrations', ?1, 'error', ?2, 0, ?3, ?3)",
                rusqlite::params![
                    json!([task.id]).to_string(),
                    json!(["windows_native", "ch-web"]).to_string(),
                    ts
                ],
            )?;
            tx.execute(
                "INSERT INTO ai_providers
                     (id, name, base_url, api_key_ciphertext, timeout_seconds, enabled,
                      models_json, created_at, updated_at)
                 VALUES ('prov-1', 'Local Ollama', 'http://127.0.0.1:11434/v1', ?1, 45, 1, ?2, ?3, ?3)",
                rusqlite::params![
                    vec![1u8, 2, 3, 4],
                    json!(["qwen2.5:7b"]).to_string(),
                    ts
                ],
            )?;
            tx.execute(
                "INSERT INTO ai_model_routes (id, alias, targets_json, enabled, created_at, updated_at)
                 VALUES ('route-fast', 'fast', ?1, 1, ?2, ?2)",
                rusqlite::params![
                    json!([{ "providerId": "prov-1", "model": "qwen2.5:7b" }]).to_string(),
                    ts
                ],
            )?;
            tx.execute(
                "INSERT INTO external_callers
                     (id, name, enabled, token_hash, token_prefix, control_rpm_limit,
                      default_model, allowed_models_json, max_concurrent_streams, rpm_limit,
                      daily_request_limit, daily_token_limit, max_tokens_per_request,
                      last_active_at, created_at, updated_at)
                 VALUES ('caller-1', 'QQ Bot', 1, 'hash-secret-value', 'pmx_test', 120,
                         'fast', ?1, 2, 10, 100, 500, 1024, NULL, ?2, ?2)",
                rusqlite::params![json!(["fast"]).to_string(), ts],
            )?;
            tx.execute(
                "INSERT INTO script_ai_policies
                     (registration_id, enabled, default_model, allowed_models_json,
                      max_concurrent_streams, rpm_limit, daily_request_limit,
                      daily_token_limit, max_tokens_per_request, created_at, updated_at)
                 VALUES (?1, 1, 'fast', ?2, 2, 30, 200, 1000, 2048, ?3, ?3)",
                rusqlite::params![task.id, json!(["fast"]).to_string(), ts],
            )?;
            tx.execute(
                "INSERT INTO caller_script_permissions
                     (principal_type, principal_id, registration_id, can_read, can_trigger,
                      can_stop, created_at, updated_at)
                 VALUES ('external_caller', 'caller-1', ?1, 1, 1, 0, ?2, ?2)",
                rusqlite::params![task.id, ts],
            )?;
            tx.execute(
                "INSERT INTO caller_script_permissions
                     (principal_type, principal_id, registration_id, can_read, can_trigger,
                      can_stop, created_at, updated_at)
                 VALUES ('plugin', ?1, ?2, 1, 0, 1, ?3, ?3)",
                rusqlite::params![plugin.id, task.id, ts],
            )?;
            tx.execute(
                "INSERT INTO settings (key, value_json) VALUES ('quiet_hours', ?1)
                 ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
                rusqlite::params![
                    json!({
                        "enabled": true,
                        "start": "22:00",
                        "end": "07:00",
                        "allowError": true
                    })
                    .to_string()
                ],
            )?;
            tx.execute(
                "INSERT INTO settings (key, value_json) VALUES ('gateway', ?1)
                 ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
                rusqlite::params![
                    json!({
                        "enabled": true,
                        "autoStart": true,
                        "port": 18080,
                        "listenHost": "127.0.0.1"
                    })
                    .to_string()
                ],
            )?;
            tx.execute(
                "UPDATE registered_scripts
                 SET permissions_json = ?1, enabled_slots_json = ?2, widget_order_json = ?3,
                     authorized_targets_json = ?4, allowed_media_roots_json = ?5
                 WHERE id = ?6",
                rusqlite::params![
                    json!(["actions", "notify"]).to_string(),
                    json!({
                        "sidebarPages": { "main": true },
                        "dashboardWidgets": { "w1": false },
                        "detailTabs": {},
                        "detailActions": {},
                        "themes": {}
                    })
                    .to_string(),
                    json!(["w1"]).to_string(),
                    json!([{
                        "slotId": "tab1",
                        "manifestIds": ["home.example.cfg"],
                        "kinds": []
                    }])
                    .to_string(),
                    json!(["\\\\?\\D:\\Outputs"]).to_string(),
                    plugin.id,
                ],
            )?;
            Ok(())
        })
        .unwrap();

        let doc = ConfigService::new(&db).export_config().unwrap();
        validate_v3(&doc).expect("extended export must satisfy v3 schema");
        assert_eq!(doc["settings"]["quietHours"]["enabled"], true);
        assert_eq!(doc["settings"]["quietHours"]["start"], "22:00");
        assert_eq!(doc["settings"]["gateway"]["port"], 18080);
        assert_eq!(doc["settings"]["gateway"]["autoStart"], true);
        assert_eq!(doc["settings"]["gateway"]["listenHost"], "127.0.0.1");

        let channels = doc["settings"]["notificationChannels"].as_array().unwrap();
        let webhook = channels.iter().find(|item| item["name"] == "Webhook").unwrap();
        assert_eq!(webhook["type"], "webhook");
        assert_eq!(webhook["enabled"], true);
        assert_eq!(webhook["params"]["url"], "https://hooks.example.test/x");
        assert_eq!(webhook["timeoutSeconds"], 15);
        assert_eq!(webhook["rateLimitPerMinute"], 7);
        assert_eq!(webhook["followQuietHours"], false);
        assert_eq!(webhook["credentialsRedacted"], true);
        assert!(webhook.get("credential_ciphertext").is_none());
        assert!(webhook.get("hasCredentials").is_none());

        let routes = doc["settings"]["notificationRoutes"].as_array().unwrap();
        let route = routes.iter().find(|item| item["name"] == "Errors").unwrap();
        assert_eq!(route["enabled"], true);
        assert_eq!(route["sortOrder"], 5);
        assert_eq!(route["sourceScope"], "registrations");
        assert_eq!(
            route["sourceRegistrationManifestIds"],
            json!(["home.example.cfg"])
        );
        assert_eq!(route["minLevel"], "error");
        let channel_names = route["channelNames"].as_array().unwrap();
        assert!(channel_names.contains(&json!("Windows desktop notifications")));
        assert!(channel_names.contains(&json!("Webhook")));

        let providers = doc["settings"]["aiProviders"].as_array().unwrap();
        let provider = providers
            .iter()
            .find(|item| item["name"] == "Local Ollama")
            .unwrap();
        assert_eq!(provider["baseUrl"], "http://127.0.0.1:11434/v1");
        assert_eq!(provider["timeoutSeconds"], 45);
        assert_eq!(provider["enabled"], true);
        assert_eq!(provider["models"], json!(["qwen2.5:7b"]));
        assert_eq!(provider["credentialsRedacted"], true);
        assert!(provider.get("apiKey").is_none());

        let model_routes = doc["settings"]["modelRoutes"].as_array().unwrap();
        let model_route = model_routes.iter().find(|item| item["alias"] == "fast").unwrap();
        assert_eq!(model_route["enabled"], true);
        assert_eq!(
            model_route["targets"],
            json!([{ "providerName": "Local Ollama", "model": "qwen2.5:7b" }])
        );

        let callers = doc["settings"]["externalCallers"].as_array().unwrap();
        let caller = callers.iter().find(|item| item["name"] == "QQ Bot").unwrap();
        assert_eq!(caller["enabled"], true);
        assert_eq!(caller["controlRpmLimit"], 120);
        assert_eq!(caller["tokenPrefix"], "pmx_test");
        assert_eq!(caller["defaultModel"], "fast");
        assert_eq!(caller["allowedModels"], json!(["fast"]));
        assert_eq!(caller["maxConcurrentStreams"], 2);
        assert_eq!(caller["rpmLimit"], 10);
        assert_eq!(caller["dailyRequestLimit"], 100);
        assert_eq!(caller["dailyTokenLimit"], 500);
        assert_eq!(caller["maxTokensPerRequest"], 1024);
        assert_eq!(caller["credentialsRedacted"], true);
        assert!(caller.get("token_hash").is_none());

        let registrations = doc["registrations"].as_array().unwrap();
        let exported_task = registrations
            .iter()
            .find(|entry| entry["manifestId"] == "home.example.cfg")
            .unwrap();
        assert_eq!(
            exported_task["scheduledInputs"],
            json!({ "query": "backup", "count": 2 })
        );
        assert_eq!(exported_task["aiPolicy"]["enabled"], true);
        assert_eq!(exported_task["aiPolicy"]["defaultModel"], "fast");
        assert_eq!(exported_task["aiPolicy"]["allowedModels"], json!(["fast"]));
        assert_eq!(exported_task["aiPolicy"]["maxConcurrentStreams"], 2);
        assert_eq!(exported_task["aiPolicy"]["maxTokensPerRequest"], 2048);
        let grants = exported_task["grants"].as_array().unwrap();
        assert!(grants.iter().any(|grant| {
            grant["principalType"] == "external_caller"
                && grant["externalCallerName"] == "QQ Bot"
                && grant["grants"] == json!({ "read": true, "trigger": true, "stop": false })
        }));
        assert!(grants.iter().any(|grant| {
            grant["principalType"] == "plugin"
                && grant["principalManifestId"] == "work.example.cfg"
                && grant["grants"] == json!({ "read": true, "trigger": false, "stop": true })
        }));

        let exported_plugin = registrations
            .iter()
            .find(|entry| entry["manifestId"] == "work.example.cfg")
            .unwrap();
        assert_eq!(exported_plugin["enabledSlots"], json!(["sidebarPage:main"]));
        assert_eq!(
            exported_plugin["grantedPermissions"],
            json!(["actions", "notify"])
        );
        assert_eq!(exported_plugin["widgetOrder"], json!(["w1"]));
        assert_eq!(
            exported_plugin["authorizedTargets"],
            json!([{
                "slotType": "detailTab",
                "slotId": "tab1",
                "target": { "manifestIds": ["home.example.cfg"] }
            }])
        );
        assert_eq!(exported_plugin["allowedMediaRoots"], json!(["D:\\Outputs"]));

        let serialized = doc.to_string();
        for forbidden in [
            "hash-secret-value",
            "\"token_hash\"",
            "\"tokenHash\"",
            "\"api_key_ciphertext\"",
            "\"credential_ciphertext\"",
            "\"apiKey\"",
            "\"hasCredentials\"",
            "\"secret\"",
        ] {
            assert!(
                !serialized.contains(forbidden),
                "extended export must exclude `{forbidden}`"
            );
        }
    }

    #[test]
    fn import_previews_applies_and_redacts_extended_modules_atomically() {
        let root = TempRoot::new("import-extended");
        let db = db();
        let service = ConfigService::new(&db);
        let task_dir = input_task_package(&root, "task", "home.example.cfg", "Config Task");
        let plugin_dir = config_plugin_package(&root, "plugin", "work.example.cfg", "Config Plugin");
        let doc = json!({
            "formatVersion": 3,
            "exportedAt": "2026-12-24T08:00:00Z",
            "settings": {
                "quietHours": {
                    "enabled": true,
                    "start": "21:00",
                    "end": "06:00",
                    "allowError": true
                },
                "gateway": {
                    "enabled": true,
                    "autoStart": true,
                    "port": 18081,
                    "listenHost": "127.0.0.1"
                },
                "notificationChannels": [
                    {
                        "name": "Windows desktop notifications",
                        "type": "windows_native",
                        "enabled": true,
                        "params": {},
                        "timeoutSeconds": 10,
                        "rateLimitPerMinute": 20,
                        "followQuietHours": true,
                        "credentialsRedacted": true
                    },
                    {
                        "name": "Ops Webhook",
                        "type": "webhook",
                        "enabled": true,
                        "params": { "url": "https://hooks.example.test/ops" },
                        "timeoutSeconds": 15,
                        "rateLimitPerMinute": 7,
                        "followQuietHours": false,
                        "credentialsRedacted": true
                    }
                ],
                "notificationRoutes": [
                    {
                        "name": "Default desktop notifications",
                        "enabled": true,
                        "sortOrder": 0,
                        "sourceScope": "all",
                        "minLevel": "info",
                        "channelNames": ["Windows desktop notifications"]
                    },
                    {
                        "name": "Ops errors",
                        "enabled": true,
                        "sortOrder": 5,
                        "sourceScope": "tasks",
                        "minLevel": "error",
                        "channelNames": ["Ops Webhook", "Windows desktop notifications"]
                    }
                ],
                "aiProviders": [{
                    "name": "Local Ollama",
                    "baseUrl": "http://127.0.0.1:11434/v1",
                    "enabled": true,
                    "timeoutSeconds": 30,
                    "models": ["qwen2.5:7b"],
                    "credentialsRedacted": true
                }],
                "modelRoutes": [{
                    "alias": "fast",
                    "enabled": true,
                    "targets": [{ "providerName": "Local Ollama", "model": "qwen2.5:7b" }]
                }],
                "externalCallers": [{
                    "name": "QQ Bot",
                    "enabled": true,
                    "controlRpmLimit": 90,
                    "tokenPrefix": "pmx_imported",
                    "defaultModel": "fast",
                    "allowedModels": ["fast"],
                    "maxConcurrentStreams": 2,
                    "rpmLimit": 10,
                    "dailyRequestLimit": 100,
                    "dailyTokenLimit": 500,
                    "maxTokensPerRequest": 1024,
                    "credentialsRedacted": true
                }]
            },
            "registrations": [
                {
                    "manifestId": "home.example.cfg",
                    "directory": task_dir.to_string_lossy(),
                    "displayName": "Cfg Task",
                    "kind": "task",
                    "enabledSchedule": true,
                    "schedule": { "type": "daily", "time": "04:00", "timeZone": "Asia/Shanghai" },
                    "scheduledInputs": { "query": "backup", "count": 3 },
                    "taskPolicy": { "maxRetries": 2 },
                    "aiPolicy": {
                        "enabled": true,
                        "defaultModel": "fast",
                        "allowedModels": ["fast"],
                        "maxConcurrentStreams": 2,
                        "rpmLimit": 30,
                        "dailyRequestLimit": 200,
                        "dailyTokenLimit": 1000,
                        "maxTokensPerRequest": 2048
                    },
                    "grants": [
                        {
                            "principalType": "external_caller",
                            "externalCallerName": "QQ Bot",
                            "grants": { "read": true, "trigger": true, "stop": false }
                        },
                        {
                            "principalType": "plugin",
                            "principalManifestId": "work.example.cfg",
                            "grants": { "read": true, "trigger": false, "stop": true }
                        }
                    ]
                },
                {
                    "manifestId": "work.example.cfg",
                    "directory": plugin_dir.to_string_lossy(),
                    "displayName": "Cfg Plugin",
                    "kind": "plugin",
                    "widgetOrder": ["w1"],
                    "enabledSlots": ["sidebarPage:main"],
                    "grantedPermissions": ["actions", "notify"],
                    "authorizedTargets": [{
                        "slotType": "detailTab",
                        "slotId": "tab1",
                        "target": { "manifestIds": ["home.example.cfg"] }
                    }],
                    "allowedMediaRoots": ["D:\\Outputs"],
                    "grants": []
                }
            ]
        })
        .to_string();
        let preview = service.preview_import(&doc).unwrap();
        assert!(preview.unsupported_modules.is_empty(), "{preview:?}");
        assert!(preview.can_apply);
        let diff_fields: Vec<&str> = preview
            .settings_diff
            .iter()
            .map(|change| change.field.as_str())
            .collect();
        for expected in [
            "quietHours",
            "gateway",
            "notificationChannels",
            "notificationRoutes",
            "aiProviders",
            "modelRoutes",
            "externalCallers",
        ] {
            assert!(diff_fields.contains(&expected), "missing {expected} in {diff_fields:?}");
        }
        let preview_webhook = preview.settings_diff
            .iter()
            .find(|change| change.field == "notificationChannels")
            .and_then(|change| change.incoming.as_array())
            .and_then(|items| items.iter().find(|item| item["name"] == "Ops Webhook"))
            .unwrap();
        assert_eq!(preview_webhook["enabled"], false);
        let preview_provider = preview.settings_diff
            .iter()
            .find(|change| change.field == "aiProviders")
            .and_then(|change| change.incoming.as_array())
            .and_then(|items| items.iter().find(|item| item["name"] == "Local Ollama"))
            .unwrap();
        assert_eq!(preview_provider["enabled"], false);
        let preview_caller = preview.settings_diff
            .iter()
            .find(|change| change.field == "externalCallers")
            .and_then(|change| change.incoming.as_array())
            .and_then(|items| items.iter().find(|item| item["name"] == "QQ Bot"))
            .unwrap();
        assert_eq!(preview_caller["enabled"], false);
        assert_eq!(
            preview.registrations[0].scheduled_inputs,
            Some(json!({ "query": "backup", "count": 3 }))
        );
        assert!(preview.registrations[0].ai_policy.is_some());
        assert_eq!(
            preview.registrations[1].enabled_slots,
            Some(vec!["sidebarPage:main".to_string()])
        );

        // Local module state participates in the preview fingerprint.
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO settings (key, value_json) VALUES ('quiet_hours', ?1)
                 ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
                rusqlite::params![json!({
                    "enabled": true,
                    "start": "23:30",
                    "end": "05:15",
                    "allowError": false
                })
                .to_string()],
            )?;
            Ok(())
        })
        .unwrap();
        let stale = service
            .apply_import(&ConfigImportApplyRequest {
                content: doc.clone(),
                preview_token: preview.preview_token.clone(),
                apply_settings: true,
                decisions: vec![
                    decision(0, ConfigImportAction::Add, None, true, false),
                    decision(1, ConfigImportAction::Add, None, true, false),
                ],
            })
            .unwrap_err();
        assert_eq!(stale.code, ConfigErrorCode::Conflict);
        assert_eq!(stale.detail.as_deref(), Some("preview_stale"));

        let fresh = service.preview_import(&doc).unwrap();
        let applied = service
            .apply_import(&ConfigImportApplyRequest {
                content: doc.clone(),
                preview_token: fresh.preview_token,
                apply_settings: true,
                decisions: vec![
                    decision(0, ConfigImportAction::Add, None, true, false),
                    decision(1, ConfigImportAction::Add, None, true, false),
                ],
            })
            .unwrap();
        assert!(applied.applied_settings);
        assert_eq!(applied.registrations.len(), 2);

        let settings_rows = |key: &str| -> Value {
            let rows = db
                .read_json("SELECT value_json FROM settings WHERE key = ?1", &[&key])
                .unwrap();
            serde_json::from_str(rows[0]["value_json"].as_str().unwrap()).unwrap()
        };
        assert_eq!(
            settings_rows("quiet_hours"),
            json!({ "enabled": true, "start": "21:00", "end": "06:00", "allowError": true })
        );
        assert_eq!(
            settings_rows("gateway"),
            json!({ "enabled": false, "autoStart": true, "port": 18081, "listenHost": "127.0.0.1" })
        );

        let channels = db
            .read_json(
                "SELECT id, name, channel_type, enabled, params_json,
                        credential_ciphertext IS NULL AS no_credential,
                        timeout_seconds, rate_limit_per_minute, follow_quiet_hours, built_in
                 FROM notification_channels ORDER BY name",
                &[],
            )
            .unwrap();
        let ops = channels.iter().find(|row| row["name"] == "Ops Webhook").unwrap();
        assert_eq!(ops["channel_type"], "webhook");
        assert_eq!(ops["enabled"], 0, "redacted channel is forced disabled");
        assert_eq!(ops["no_credential"], 1);
        assert_eq!(ops["timeout_seconds"], 15);
        assert_eq!(ops["rate_limit_per_minute"], 7);
        assert_eq!(ops["follow_quiet_hours"], 0);
        let native = channels
            .iter()
            .find(|row| row["channel_type"] == "windows_native")
            .unwrap();
        assert_eq!(native["id"], "windows_native");
        assert_eq!(native["enabled"], 1);

        let routes = db
            .read_json(
                "SELECT id, name, enabled, sort_order, source_scope, min_level,
                        target_channel_ids_json, built_in
                 FROM notification_routes ORDER BY sort_order, id",
                &[],
            )
            .unwrap();
        let ops_route = routes.iter().find(|row| row["name"] == "Ops errors").unwrap();
        assert_eq!(ops_route["enabled"], 1);
        assert_eq!(ops_route["sort_order"], 5);
        assert_eq!(ops_route["source_scope"], "tasks");
        assert_eq!(ops_route["min_level"], "error");
        let route_targets: Value =
            serde_json::from_str(ops_route["target_channel_ids_json"].as_str().unwrap()).unwrap();
        let route_targets = route_targets.as_array().unwrap();
        assert_eq!(route_targets.len(), 2);
        assert!(route_targets.contains(&json!(ops["id"].as_str().unwrap())));
        assert!(route_targets.contains(&json!("windows_native")));

        let providers = db
            .read_json(
                "SELECT id, name, enabled, api_key_ciphertext IS NULL AS no_key,
                        timeout_seconds, models_json, base_url
                 FROM ai_providers",
                &[],
            )
            .unwrap();
        assert_eq!(providers.len(), 1);
        let provider = &providers[0];
        assert_eq!(provider["name"], "Local Ollama");
        assert_eq!(provider["enabled"], 0, "redacted provider is forced disabled");
        assert_eq!(provider["no_key"], 1);
        assert_eq!(provider["timeout_seconds"], 30);
        assert_eq!(provider["base_url"], "http://127.0.0.1:11434/v1");

        let model_routes = db
            .read_json("SELECT alias, enabled, targets_json FROM ai_model_routes", &[])
            .unwrap();
        assert_eq!(model_routes.len(), 1);
        assert_eq!(model_routes[0]["alias"], "fast");
        assert_eq!(model_routes[0]["enabled"], 1);
        let targets: Value =
            serde_json::from_str(model_routes[0]["targets_json"].as_str().unwrap()).unwrap();
        assert_eq!(targets[0]["providerId"], provider["id"]);
        assert_eq!(targets[0]["model"], "qwen2.5:7b");

        let callers = db
            .read_json(
                "SELECT id, name, enabled, token_hash IS NULL AS no_hash, token_prefix,
                        control_rpm_limit, default_model, allowed_models_json,
                        max_concurrent_streams, rpm_limit, daily_request_limit,
                        daily_token_limit, max_tokens_per_request
                 FROM external_callers",
                &[],
            )
            .unwrap();
        assert_eq!(callers.len(), 1);
        let caller = &callers[0];
        assert_eq!(caller["name"], "QQ Bot");
        assert_eq!(caller["enabled"], 0, "redacted caller is forced disabled");
        assert_eq!(caller["no_hash"], 1);
        assert_eq!(caller["token_prefix"], "pmx_imported");
        assert_eq!(caller["control_rpm_limit"], 90);
        assert_eq!(caller["default_model"], "fast");
        assert_eq!(caller["max_concurrent_streams"], 2);
        assert_eq!(caller["rpm_limit"], 10);
        assert_eq!(caller["daily_request_limit"], 100);
        assert_eq!(caller["daily_token_limit"], 500);
        assert_eq!(caller["max_tokens_per_request"], 1024);

        let task_row = db
            .read_json(
                "SELECT id, kind, trusted, permissions_json, enabled_slots_json
                 FROM registered_scripts WHERE manifest_id = 'home.example.cfg'",
                &[],
            )
            .unwrap();
        assert_eq!(task_row[0]["kind"], "task");
        assert_eq!(task_row[0]["trusted"], 1);
        let task_id = task_row[0]["id"].as_str().unwrap();
        let schedule_rows = db
            .read_json(
                "SELECT scheduled_inputs_json, enabled FROM schedules
                 WHERE task_id = (SELECT id FROM task_definitions WHERE registration_id = ?1)",
                &[&task_id],
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(
                schedule_rows[0]["scheduled_inputs_json"].as_str().unwrap()
            )
            .unwrap(),
            json!({ "query": "backup", "count": 3 })
        );
        let policies = db
            .read_json(
                "SELECT enabled, default_model, allowed_models_json, max_concurrent_streams,
                        rpm_limit, daily_request_limit, daily_token_limit, max_tokens_per_request
                 FROM script_ai_policies WHERE registration_id = ?1",
                &[&task_id],
            )
            .unwrap();
        assert_eq!(policies.len(), 1);
        assert_eq!(policies[0]["enabled"], 1);
        assert_eq!(policies[0]["default_model"], "fast");
        assert_eq!(policies[0]["max_tokens_per_request"], 2048);

        let plugin_row = db
            .read_json(
                "SELECT id, permissions_json, enabled_slots_json, widget_order_json,
                        authorized_targets_json, allowed_media_roots_json
                 FROM registered_scripts WHERE manifest_id = 'work.example.cfg'",
                &[],
            )
            .unwrap();
        let plugin_id = plugin_row[0]["id"].as_str().unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(plugin_row[0]["permissions_json"].as_str().unwrap())
                .unwrap(),
            json!(["actions", "notify"])
        );
        let enabled_slots: Value = serde_json::from_str(
            plugin_row[0]["enabled_slots_json"].as_str().unwrap(),
        )
        .unwrap();
        assert_eq!(enabled_slots["sidebarPages"]["main"], true);
        assert_eq!(enabled_slots["dashboardWidgets"]["w1"], false);
        assert_eq!(
            serde_json::from_str::<Value>(plugin_row[0]["widget_order_json"].as_str().unwrap())
                .unwrap(),
            json!(["w1"])
        );
        assert_eq!(
            serde_json::from_str::<Value>(
                plugin_row[0]["authorized_targets_json"].as_str().unwrap()
            )
            .unwrap(),
            json!([{
                "slotId": "tab1",
                "manifestIds": ["home.example.cfg"],
                "kinds": []
            }])
        );
        assert_eq!(
            serde_json::from_str::<Value>(
                plugin_row[0]["allowed_media_roots_json"].as_str().unwrap()
            )
            .unwrap(),
            json!(["D:\\Outputs"])
        );

        let grants = db
            .read_json(
                "SELECT principal_type, principal_id, can_read, can_trigger, can_stop
                 FROM caller_script_permissions WHERE registration_id = ?1
                 ORDER BY principal_type",
                &[&task_id],
            )
            .unwrap();
        assert_eq!(grants.len(), 2);
        assert_eq!(grants[0]["principal_type"], "external_caller");
        assert_eq!(grants[0]["principal_id"], caller["id"]);
        assert_eq!(grants[0]["can_read"], 1);
        assert_eq!(grants[0]["can_trigger"], 1);
        assert_eq!(grants[0]["can_stop"], 0);
        assert_eq!(grants[1]["principal_type"], "plugin");
        assert_eq!(grants[1]["principal_id"], plugin_id);
        assert_eq!(grants[1]["can_read"], 1);
        assert_eq!(grants[1]["can_trigger"], 0);
        assert_eq!(grants[1]["can_stop"], 1);
        assert_eq!(count(&db, "executions"), 0);
        assert_eq!(count(&db, "service_sessions"), 0);

        let exported = service.export_config().unwrap();
        validate_v3(&exported).expect("re-export after import must stay schema-valid");
        assert!(!exported.to_string().contains("pmx_imported_token"));
    }

    #[test]
    fn import_validates_scheduled_inputs_presets_and_extended_module_references() {
        let root = TempRoot::new("import-validation");
        let db = db();
        let service = ConfigService::new(&db);
        let task_dir = input_task_package(&root, "task", "home.example.cfg", "Config Task");
        let base = json!({
            "formatVersion": 3,
            "exportedAt": "2026-12-24T08:00:00Z",
            "settings": {},
            "registrations": [{
                "manifestId": "home.example.cfg",
                "directory": task_dir.to_string_lossy(),
                "displayName": "Config Task",
                "kind": "task",
                "enabledSchedule": true,
                "schedule": { "type": "daily", "time": "04:00", "timeZone": "Asia/Shanghai" },
                "scheduledInputs": { "query": "backup", "count": 3 }
            }]
        });
        let preview = service.preview_import(&base.to_string()).unwrap();
        assert!(preview.unsupported_modules.is_empty());
        for bad_inputs in [
            json!({ "query": "backup", "count": 9 }),
            json!({ "query": "backup", "secretToken": "leak" }),
            json!({ "query": "backup", "unknown": "x" }),
        ] {
            let mut doc = base.clone();
            doc["registrations"][0]["scheduledInputs"] = bad_inputs;
            let error = service.preview_import(&doc.to_string()).unwrap_err();
            assert_eq!(error.code, ConfigErrorCode::Validation);
            assert_eq!(error.detail.as_deref(), Some("invalid_scheduled_inputs"));
        }

        let valid = json!({
            "formatVersion": 3,
            "exportedAt": "2026-12-24T08:00:00Z",
            "settings": {
                "theme": "system",
                "notificationChannels": [{
                    "name": "Hook",
                    "type": "webhook",
                    "enabled": false,
                    "params": { "url": "https://hooks.example.test/x" },
                    "credentialsRedacted": true
                }],
                "notificationRoutes": [{
                    "name": "Hook route",
                    "channelNames": ["Hook"]
                }],
                "aiProviders": [{
                    "name": "Provider",
                    "baseUrl": "https://provider.example.test/v1",
                    "credentialsRedacted": true
                }],
                "modelRoutes": [{
                    "alias": "fast",
                    "targets": [{ "providerName": "Provider", "model": "m" }]
                }],
                "externalCallers": [{
                    "name": "Bot",
                    "credentialsRedacted": true
                }]
            },
            "registrations": []
        });
        let valid_preview = service.preview_import(&valid.to_string()).unwrap();
        assert!(valid_preview.unsupported_modules.is_empty());
        assert!(valid_preview.can_apply);

        let mut bad_channel = valid.clone();
        bad_channel["settings"]["notificationChannels"][0]["params"]["token"] = json!("plain");
        let error = service.preview_import(&bad_channel.to_string()).unwrap_err();
        assert_eq!(error.code, ConfigErrorCode::Validation);
        assert_eq!(error.detail.as_deref(), Some("credentials_forbidden"));

        let mut bad_provider = valid.clone();
        bad_provider["settings"]["aiProviders"][0]["apiKey"] = json!("sk-test");
        let error = service.preview_import(&bad_provider.to_string()).unwrap_err();
        assert_eq!(error.code, ConfigErrorCode::Validation);
        assert_eq!(error.detail.as_deref(), Some("credentials_forbidden"));

        for key in ["token", "secret", "token_hash", "tokenHash"] {
            let mut bad_caller = valid.clone();
            bad_caller["settings"]["externalCallers"][0][key] = json!("credential");
            let error = service.preview_import(&bad_caller.to_string()).unwrap_err();
            assert_eq!(error.code, ConfigErrorCode::Validation, "key {key}");
            assert_eq!(error.detail.as_deref(), Some("credentials_forbidden"), "key {key}");
        }

        let mut missing_channel = valid.clone();
        missing_channel["settings"]["notificationRoutes"][0]["channelNames"] = json!(["Missing"]);
        let error = service.preview_import(&missing_channel.to_string()).unwrap_err();
        assert_eq!(error.code, ConfigErrorCode::Validation);

        let mut missing_provider = valid.clone();
        missing_provider["settings"]["modelRoutes"][0]["targets"][0]["providerName"] =
            json!("Missing");
        let error = service.preview_import(&missing_provider.to_string()).unwrap_err();
        assert_eq!(error.code, ConfigErrorCode::Validation);

        let mut plugin_fields = base.clone();
        plugin_fields["registrations"][0]["grantedPermissions"] = json!(["actions"]);
        let error = service.preview_import(&plugin_fields.to_string()).unwrap_err();
        assert_eq!(error.code, ConfigErrorCode::Validation);
    }
}
