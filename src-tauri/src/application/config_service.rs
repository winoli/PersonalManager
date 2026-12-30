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


use crate::application::ai_gateway::{
    GatewaySettings, DEFAULT_CONTROL_RPM_LIMIT, DEFAULT_MAX_CONCURRENT_STREAMS,
    DEFAULT_MAX_TOKENS_PER_REQUEST, DEFAULT_PROVIDER_TIMEOUT_SECONDS, MAX_CALLER_NAME_CHARS,
    MAX_PROVIDER_NAME_CHARS,
};
use crate::application::inputs::preset_violations;
use crate::application::notification_router::{QuietHours, MAX_ROUTE_NAME_CHARS};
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
use crate::infrastructure::channels::{
    validate_channel_params, ChannelType, DEFAULT_RATE_LIMIT_PER_MINUTE as DEFAULT_CHANNEL_RATE_LIMIT,
    DEFAULT_TIMEOUT_SECONDS as DEFAULT_CHANNEL_TIMEOUT_SECONDS, MAX_CHANNEL_NAME_CHARS,
};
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

mod apply_plan;
mod error;
mod gateway;
mod gateway_tx;
mod notifications;
mod plugins;
mod preview;
mod registration_tx;
mod registrations;
mod schema_v1_v3;
mod theme;
mod util;

#[cfg(test)]
mod tests;

pub use error::*;

use apply_plan::*;
use gateway::*;
use gateway_tx::*;
use notifications::*;
use plugins::*;
use registration_tx::*;
use registrations::*;
use schema_v1_v3::*;
use theme::*;
use util::*;

const SUPPORTED_SETTINGS_KEYS: [&str; 4] = [
    "theme",
    "preferredLightTheme",
    "preferredDarkTheme",
    "density",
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


const INTERNAL_SETTINGS_KEYS: [&str; 1] = ["notification_read_through_id"];


/// Service policy as serialized in config-export v3 (`autoRestart`, not the
/// registration command's `autoRestartEnabled`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum ConfigImportAction {
    Skip,
    Add,
    UpdatePolicy,
    Relocate,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ConfigImportApplyRequest {
    pub content: String,
    pub preview_token: String,
    #[serde(default)]
    pub apply_settings: bool,
    #[serde(default)]
    pub decisions: Vec<ConfigImportDecision>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ConfigImportResult {
    pub revision: i64,
    pub applied_settings: bool,
    pub registrations: Vec<ConfigImportAppliedItem>,
    pub suppressed_auto_start: Vec<String>,
}


/// Unified contract implemented by each configuration section codec.
///
/// `export` takes `&Database` because the infrastructure layer deliberately
/// keeps its raw `Connection` private (`read_json` is the only exposed read
/// entry point, preserving the revision and query-only invariants).
pub trait ConfigSectionCodec: Send + Sync {
    /// Stable identifier of the section (used for registration lookup).
    fn section(&self) -> &'static str;

    /// Settings keys owned by this codec (empty for registration-only codecs).
    fn keys(&self) -> &'static [&'static str];

    /// Export the section payload from storage.
    fn export(&self, db: &Database) -> Result<Value, ConfigError>;

    /// Validate an incoming section payload and compute its preview diffs.
    fn validate_and_diff(
        &self,
        db: &Database,
        incoming: &Value,
    ) -> Result<Vec<ConfigSettingChange>, ConfigError>;

    /// Apply a previously validated section inside the caller's transaction.
    fn apply(
        &self,
        tx: &Transaction<'_>,
        ctx: &SectionApplyContext<'_>,
    ) -> Result<(), ConfigError>;
}

/// Shared per-transaction context handed to every registered section codec.
pub struct SectionApplyContext<'a> {
    pub(crate) settings: Option<&'a ParsedSettings>,
    pub(crate) planned: &'a [PlannedWrite],
    pub(crate) ts: &'a str,
}

static NOTIFICATIONS_CODEC: NotificationsCodec = NotificationsCodec;
static GATEWAY_CODEC: GatewayCodec = GatewayCodec;
static REGISTRATIONS_CODEC: RegistrationsCodec = RegistrationsCodec;
static PLUGINS_CODEC: PluginsCodec = PluginsCodec;

/// Registered section codecs in apply order.
pub(crate) fn section_codecs() -> [&'static dyn ConfigSectionCodec; 4] {
    [
        &NOTIFICATIONS_CODEC,
        &GATEWAY_CODEC,
        &REGISTRATIONS_CODEC,
        &PLUGINS_CODEC,
    ]
}

// ---------------------------------------------------------------------------
// ConfigService
// ---------------------------------------------------------------------------

pub struct ConfigService<'a> {
    db: &'a Database,
}

impl<'a> ConfigService<'a> {
    fn codecs(&self) -> [&'static dyn ConfigSectionCodec; 4] {
        section_codecs()
    }

    pub fn new(db: &'a Database) -> Self {
        Self { db }
    }

    /// Exports the supported configuration domains as a redacted
    /// `formatVersion: 3` document. Credentials, local-only fields, history,
    /// logs/artifacts, plugin KV, devUiUrl and the internal notification read
    /// cursor are never included.
    pub fn export_config(&self) -> Result<Value, ConfigError> {
        let appearance = local_appearance(self.db)?;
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

        let mut module_values = Map::new();
        for codec in self.codecs() {
            if codec.keys().is_empty() {
                continue;
            }
            if let Value::Object(map) = codec.export(self.db)? {
                module_values.extend(map);
            }
        }
        for key in MODULE_SETTINGS_KEYS {
            if let Some(value) = module_values.remove(key) {
                settings.insert(key.to_string(), value);
            }
        }

        let registrations = match self
            .codecs()
            .into_iter()
            .find(|codec| codec.section() == "registrations")
            .ok_or_else(|| ConfigError::storage("registrations codec is not registered"))?
            .export(self.db)?
        {
            Value::Array(items) => items,
            _ => Vec::new(),
        };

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
        let local = local_appearance(self.db)?;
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
}
