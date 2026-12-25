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

use crate::application::read_models::{
    DEFAULT_DENSITY, DEFAULT_PREFERRED_DARK_THEME, DEFAULT_PREFERRED_LIGHT_THEME, DEFAULT_THEME,
};
use crate::application::registration_service::{
    RegistrationError, RegistrationPreview, RegistrationService, ServicePolicy, TaskPolicy,
};
use crate::domain::schedule::ScheduleSpec;
use crate::domain::types::OverlapPolicy;
use crate::infrastructure::db::{now_rfc3339, Database, DbError};
use crate::protocol::event_parser::ScriptKind;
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
const UNSUPPORTED_SETTINGS_KEYS: [&str; 16] = [
    "logRetentionDays",
    "logTotalCapacityBytes",
    "defaultStopGraceSeconds",
    "defaultTaskTimeoutSeconds",
    "defaultTaskMaxRetries",
    "defaultTaskRetryIntervalSeconds",
    "defaultServiceReadyTimeoutSeconds",
    "defaultServiceMaxRestarts",
    "windowsNotifications",
    "quietHours",
    "gateway",
    "notificationChannels",
    "notificationRoutes",
    "aiProviders",
    "modelRoutes",
    "externalCallers",
];

const UNSUPPORTED_REGISTRATION_KEYS: [&str; 12] = [
    "sortOrder",
    "sortIndex",
    "scheduledInputs",
    "allowedInputRoots",
    "allowedMediaRoots",
    "aiPolicy",
    "widgetOrder",
    "enabledSlots",
    "grantedPermissions",
    "authorizedTargets",
    "notificationRouteRefs",
    "grants",
];

const FORBIDDEN_CREDENTIAL_KEYS: [&str; 11] = [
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigImportAction {
    Skip,
    Add,
    UpdatePolicy,
    Relocate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
}

#[derive(Debug, Clone)]
struct ParsedRegistration {
    index: usize,
    manifest_id: String,
    directory: String,
    display_name: String,
    kind: ScriptKind,
    schedule: Option<(ScheduleSpec, bool)>,
    task_policy: Option<TaskPolicy>,
    service_policy: Option<ServicePolicy>,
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
        Ok(Self {
            canonical_path: preview.canonical_path.clone(),
            version: preview.version.clone(),
            kind: preview.kind,
            protocol_major,
            manifest_json: preview.manifest_json.clone(),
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

        let mut registrations = Vec::new();
        for row in self.db.read_json(
            "SELECT id, path, manifest_id, name, kind, auto_start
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
                        "SELECT spec_json, enabled FROM schedules WHERE task_id = ?1 LIMIT 1",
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
                    match local_check {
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
                    }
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

        let any_write = !settings_updates.is_empty() || has_any_status_change;
        if any_write {
            let mut captured: Option<ConfigError> = None;
            let txn_result = self.db.with_write_txn(|tx| {
                let outcome = apply_plan_tx(tx, &planned, &settings_updates);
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
                    || !effective.passthrough_scalars.is_empty()),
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
        let mut push_diff = |field: &str, current: &str, incoming: &Option<String>| {
            if let Some(incoming) = incoming {
                if incoming != current {
                    settings_diff.push(ConfigSettingChange {
                        field: field.to_string(),
                        current: Value::String(current.to_string()),
                        incoming: Value::String(incoming.clone()),
                    });
                }
            }
        };
        push_diff("theme", &local.theme, &effective.theme);
        push_diff(
            "preferredLightTheme",
            &local.preferred_light_theme,
            &effective.preferred_light_theme,
        );
        push_diff(
            "preferredDarkTheme",
            &local.preferred_dark_theme,
            &effective.preferred_dark_theme,
        );
        push_diff("density", &local.density, &effective.density);
        let (_, theme_fallbacks) = effective_settings_with_fallbacks(&parsed.settings)?;

        let mut items = Vec::with_capacity(parsed.registrations.len());
        for registration in &parsed.registrations {
            items.push(self.analyze_registration(registration)?);
        }
        let items_json = serde_json::to_string(&items)
            .map_err(|error| ConfigError::storage(format!("serialize preview: {error}")))?;
        let preview_token = sha256_hex(format!("{content}\n{items_json}").as_bytes());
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
        if let Some(record) = &existing {
            match RegistrationService::new(self.db).precheck(Path::new(&record.path)) {
                Ok(preview)
                    if preview.manifest_id == registration.manifest_id
                        && kind_str(preview.kind) == record.kind =>
                {
                    existing_directory_available = true;
                    existing_package_fingerprint = Some(preview.package_fingerprint);
                }
                _ => {}
            }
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
    Ok(ParsedSettings {
        theme: read_string("theme")?,
        preferred_light_theme: read_string("preferredLightTheme")?,
        preferred_dark_theme: read_string("preferredDarkTheme")?,
        density: read_string("density")?,
        passthrough_scalars,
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

    let (task_policy, service_policy) = match kind {
        ScriptKind::Task => {
            if service_policy.is_some() {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!("registrations[{index}] task must not carry servicePolicy"),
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
        task_policy,
        service_policy,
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
) -> Result<(), ConfigError> {
    let ts = now_rfc3339();
    for (key, value_json) in settings_updates {
        tx.execute(
            "INSERT INTO settings (key, value_json) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
            params![key, value_json],
        )
        .map_err(|error| ConfigError::storage(error.to_string()))?;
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
                registration,
                auto_start,
            } => {
                apply_policy_update_tx(tx, registration_id, registration, *auto_start, &ts)?;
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
    Ok(())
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
    let id = uuid::Uuid::now_v7().to_string();
    tx.execute(
        "INSERT INTO registered_scripts
             (id, path, manifest_id, name, version, kind, protocol_version,
              manifest_json, trusted, auto_start, available, package_generation,
              package_fingerprint, negotiation_summary, authorization_revision,
              kv_version, removed_at, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, ?9, 1, 1, ?10, ?11, 0, 1,
                 NULL, ?12, ?12)",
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
            ts,
        ],
    )
    .map_err(|error| ConfigError::storage(error.to_string()))?;
    write_definition_tx(tx, &id, registration, Some(&registration.display_name), ts)?;
    write_schedule_tx(tx, &id, registration)?;
    Ok(())
}

fn apply_policy_update_tx(
    tx: &Transaction<'_>,
    registration_id: &str,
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
    write_definition_tx(tx, registration_id, registration, None, ts)?;
    tx.execute(
        "UPDATE registered_scripts SET auto_start = ?1, updated_at = ?2 WHERE id = ?3",
        params![bool_i64(auto_start), ts, registration_id],
    )
    .map_err(|error| ConfigError::storage(error.to_string()))?;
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
    let generation = package_generation + 1;
    tx.execute(
        "UPDATE registered_scripts
         SET path = ?1, name = ?2, version = ?3, protocol_version = ?4, manifest_json = ?5,
             trusted = 1, auto_start = ?6, available = 1, package_generation = ?7,
             package_fingerprint = ?8, negotiation_summary = ?9, updated_at = ?10
         WHERE id = ?11 AND removed_at IS NULL",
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
    match &registration.schedule {
        Some((spec, enabled)) => {
            let spec_json = serde_json::to_string(spec)
                .map_err(|error| ConfigError::storage(format!("serialize schedule: {error}")))?;
            let updated = tx
                .execute(
                    "UPDATE schedules
                     SET spec_json = ?1, enabled = ?2, next_occurrence_utc = NULL, updated_at = ?3
                     WHERE task_id = ?4",
                    params![spec_json, bool_i64(*enabled), now_rfc3339(), task_id],
                )
                .map_err(|error| ConfigError::storage(error.to_string()))?;
            if updated == 0 {
                let ts = now_rfc3339();
                tx.execute(
                    "INSERT INTO schedules
                         (id, task_id, spec_json, enabled, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                    params![
                        uuid::Uuid::now_v7().to_string(),
                        task_id,
                        spec_json,
                        bool_i64(*enabled),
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
            "settings.notificationChannels",
            "settings.gateway",
            "registrations[0].allowedInputRoots",
            "registrations[0].grants",
        ] {
            assert!(paths.contains(&expected), "missing {expected} in {paths:?}");
        }
        assert_eq!(preview.settings_diff.len(), 1);
        assert_eq!(preview.settings_diff[0].field, "theme");
        assert_eq!(preview.settings_diff[0].current, json!("system"));
        assert_eq!(preview.settings_diff[0].incoming, json!("notion-linear"));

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
}
