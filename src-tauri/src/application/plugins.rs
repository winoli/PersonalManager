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
#![allow(dead_code)]

use crate::application::ai_gateway::AiGateway;
use crate::application::plugin_kv::{self, KvUsage, PluginKvError, PluginKvErrorCode, PluginKvStore};
use crate::application::registration_service::{
    insert_activity, now_rfc3339, RegistrationError, RegistrationErrorCode, RegistrationService,
};
use crate::application::service_service::{ServiceError, ServiceErrorCode};
use crate::domain::service_state::ServiceState;
use crate::infrastructure::db::{Database, DbError, ReadRow};
use crate::protocol::context_builder::{
    build_environment, build_plugin_action_context, ActionInput, ContextBase, ContextPaths,
};
use crate::protocol::event_parser::{
    ArtifactKind, EventContext, EventKind, EventParser, LineOutcome, ProtocolVersion, ScriptKind,
};
use crate::protocol::framer::FramedLine;
use crate::protocol::manifest_loader::{
    parse_manifest_bytes, ContributionSlot, Contributions, Manifest,
};
use crate::protocol::path_resolver::{
    resolve_executable, resolve_working_directory, WindowsPathEnv,
};
use crate::runtime::log_writer::{LogQuota, LogWriter};
use crate::runtime::process_supervisor::{self, CancelReason, LaunchSpec};
use crate::runtime::service_supervisor::{ServiceSnapshot, ServiceTrigger};
use chrono::{SecondsFormat, Utc};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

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
// Contribution views (serializable snapshots stored in registered_scripts)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct SlotTargetView {
    pub manifest_ids: Vec<String>,
    pub kinds: Vec<String>,
}

impl SlotTargetView {
    fn is_empty(&self) -> bool {
        self.manifest_ids.is_empty() && self.kinds.is_empty()
    }

    fn matches(&self, target_manifest_id: &str, target_kind: &str) -> bool {
        self.manifest_ids.iter().any(|id| id == target_manifest_id)
            || self.kinds.iter().any(|kind| kind == target_kind)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ContributionSlotView {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub renderer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_seconds: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<SlotTargetView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ContributionsView {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui_root: Option<String>,
    pub sidebar_pages: Vec<ContributionSlotView>,
    pub dashboard_widgets: Vec<ContributionSlotView>,
    pub detail_tabs: Vec<ContributionSlotView>,
    pub detail_actions: Vec<ContributionSlotView>,
    pub themes: Vec<ThemeSpecView>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ThemeSpecView {
    pub id: String,
    pub name: String,
    pub appearance: String,
    pub extends: String,
    pub file: String,
}

fn slot_view(slot: &ContributionSlot) -> ContributionSlotView {
    ContributionSlotView {
        id: slot.id.clone(),
        title: slot.title.clone(),
        label: slot.label.clone(),
        icon: slot.icon.clone(),
        order: slot.order,
        size: slot.size.clone(),
        renderer: slot.renderer.clone(),
        source: slot.source.clone(),
        entry: slot.entry.clone(),
        action_id: slot.action_id.clone(),
        refresh_seconds: slot.refresh_seconds,
        path: slot.path.clone(),
        kind: slot.kind.clone(),
        view_id: slot.view_id.clone(),
        target: slot.target.as_ref().map(|target| SlotTargetView {
            manifest_ids: target.manifest_ids.clone().unwrap_or_default(),
            kinds: target.kinds.clone().unwrap_or_default(),
        }),
    }
}

impl ContributionsView {
    pub fn from_manifest(manifest: &Manifest) -> Self {
        let Some(contributions) = &manifest.contributions else {
            return Self::default();
        };
        contributions_view(contributions)
    }
}

fn contributions_view(contributions: &Contributions) -> ContributionsView {
    ContributionsView {
        ui_root: contributions.ui_root.clone(),
        sidebar_pages: contributions.sidebar_pages.iter().map(slot_view).collect(),
        dashboard_widgets: contributions
            .dashboard_widgets
            .iter()
            .map(slot_view)
            .collect(),
        detail_tabs: contributions.detail_tabs.iter().map(slot_view).collect(),
        detail_actions: contributions
            .detail_actions
            .iter()
            .map(slot_view)
            .collect(),
        themes: contributions
            .themes
            .iter()
            .map(|theme| ThemeSpecView {
                id: theme.id.clone(),
                name: theme.name.clone(),
                appearance: theme.appearance.clone(),
                extends: theme.extends.clone(),
                file: theme.file.clone(),
            })
            .collect(),
    }
}

/// The five contribution slot families.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PluginSlotKind {
    SidebarPages,
    DashboardWidgets,
    DetailTabs,
    DetailActions,
    Themes,
}

impl PluginSlotKind {
    pub fn all() -> [PluginSlotKind; 5] {
        [
            Self::SidebarPages,
            Self::DashboardWidgets,
            Self::DetailTabs,
            Self::DetailActions,
            Self::Themes,
        ]
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::SidebarPages => "sidebarPages",
            Self::DashboardWidgets => "dashboardWidgets",
            Self::DetailTabs => "detailTabs",
            Self::DetailActions => "detailActions",
            Self::Themes => "themes",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct EnabledSlots {
    pub sidebar_pages: BTreeMap<String, bool>,
    pub dashboard_widgets: BTreeMap<String, bool>,
    pub detail_tabs: BTreeMap<String, bool>,
    pub detail_actions: BTreeMap<String, bool>,
    pub themes: BTreeMap<String, bool>,
}

impl EnabledSlots {
    fn map(&self, kind: PluginSlotKind) -> &BTreeMap<String, bool> {
        match kind {
            PluginSlotKind::SidebarPages => &self.sidebar_pages,
            PluginSlotKind::DashboardWidgets => &self.dashboard_widgets,
            PluginSlotKind::DetailTabs => &self.detail_tabs,
            PluginSlotKind::DetailActions => &self.detail_actions,
            PluginSlotKind::Themes => &self.themes,
        }
    }

    fn map_mut(&mut self, kind: PluginSlotKind) -> &mut BTreeMap<String, bool> {
        match kind {
            PluginSlotKind::SidebarPages => &mut self.sidebar_pages,
            PluginSlotKind::DashboardWidgets => &mut self.dashboard_widgets,
            PluginSlotKind::DetailTabs => &mut self.detail_tabs,
            PluginSlotKind::DetailActions => &mut self.detail_actions,
            PluginSlotKind::Themes => &mut self.themes,
        }
    }

    pub fn is_enabled(&self, kind: PluginSlotKind, id: &str) -> bool {
        self.map(kind).get(id).copied().unwrap_or(false)
    }

    fn initial(contributions: &ContributionsView) -> Self {
        let mut slots = Self::default();
        for (kind, ids) in [
            (
                PluginSlotKind::SidebarPages,
                contributions
                    .sidebar_pages
                    .iter()
                    .map(|s| s.id.clone())
                    .collect::<Vec<_>>(),
            ),
            (
                PluginSlotKind::DashboardWidgets,
                contributions
                    .dashboard_widgets
                    .iter()
                    .map(|s| s.id.clone())
                    .collect::<Vec<_>>(),
            ),
            (
                PluginSlotKind::DetailTabs,
                contributions
                    .detail_tabs
                    .iter()
                    .map(|s| s.id.clone())
                    .collect::<Vec<_>>(),
            ),
            (
                PluginSlotKind::DetailActions,
                contributions
                    .detail_actions
                    .iter()
                    .map(|s| s.id.clone())
                    .collect::<Vec<_>>(),
            ),
            (
                PluginSlotKind::Themes,
                contributions.themes.iter().map(|t| t.id.clone()).collect(),
            ),
        ] {
            for id in ids {
                slots.map_mut(kind).insert(id, true);
            }
        }
        slots
    }

    fn declared_ids(&self, kind: PluginSlotKind) -> Vec<String> {
        self.map(kind).keys().cloned().collect()
    }
}

/// User-confirmed cross-registration target snapshot for one detail slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct AuthorizedTarget {
    pub slot_id: String,
    pub manifest_ids: Vec<String>,
    pub kinds: Vec<String>,
}

impl AuthorizedTarget {
    fn normalized(mut self) -> Self {
        self.manifest_ids.sort();
        self.manifest_ids.dedup();
        self.kinds.sort();
        self.kinds.dedup();
        self
    }

    fn matches(&self, target_manifest_id: &str, target_kind: &str) -> bool {
        self.manifest_ids.iter().any(|id| id == target_manifest_id)
            || self.kinds.iter().any(|kind| kind == target_kind)
    }
}

fn initial_authorized_targets(contributions: &ContributionsView) -> Vec<AuthorizedTarget> {
    let mut targets = Vec::new();
    for slot in contributions
        .detail_tabs
        .iter()
        .chain(contributions.detail_actions.iter())
    {
        if let Some(target) = &slot.target {
            targets.push(
                AuthorizedTarget {
                    slot_id: slot.id.clone(),
                    manifest_ids: target.manifest_ids.clone(),
                    kinds: target.kinds.clone(),
                }
                .normalized(),
            );
        }
    }
    targets.sort_by(|a, b| a.slot_id.cmp(&b.slot_id));
    targets
}

fn declared_targets(contributions: &ContributionsView) -> BTreeMap<String, SlotTargetView> {
    let mut map = BTreeMap::new();
    for slot in contributions
        .detail_tabs
        .iter()
        .chain(contributions.detail_actions.iter())
    {
        if let Some(target) = &slot.target {
            if !target.is_empty() {
                map.insert(slot.id.clone(), target.clone());
            }
        }
    }
    map
}

// ---------------------------------------------------------------------------
// Initial columns for new registrations
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitialPluginColumns {
    pub contributions_json: Option<String>,
    pub permissions_json: Option<String>,
    pub enabled_slots_json: Option<String>,
    pub widget_order_json: Option<String>,
    pub authorized_targets_json: Option<String>,
    pub allowed_media_roots_json: Option<String>,
    pub dev_ui_url: Option<String>,
    pub action_concurrency_limit: Option<i64>,
    pub kv_version: i64,
}

/// Columns written by `RegistrationService::register` for every package kind.
/// Task/service packages without `contributions` keep NULL contribution JSON
/// so existing behavior is unchanged.
pub fn initial_plugin_columns(manifest: &Manifest) -> InitialPluginColumns {
    let contributions = ContributionsView::from_manifest(manifest);
    let has_contributions = manifest.contributions.is_some();
    let enabled = EnabledSlots::initial(&contributions);
    let widget_order: Vec<String> = contributions
        .dashboard_widgets
        .iter()
        .map(|slot| slot.id.clone())
        .collect();
    let targets = initial_authorized_targets(&contributions);
    let kv_version = if manifest
        .permissions
        .iter()
        .any(|permission| permission == "storage")
    {
        manifest.storage_version.map(i64::from).unwrap_or(1)
    } else {
        1
    };
    InitialPluginColumns {
        contributions_json: has_contributions
            .then(|| serde_json::to_string(&contributions).unwrap_or_else(|_| "{}".to_string())),
        permissions_json: Some(
            serde_json::to_string(&manifest.permissions).unwrap_or_else(|_| "[]".to_string()),
        ),
        enabled_slots_json: has_contributions
            .then(|| serde_json::to_string(&enabled).unwrap_or_else(|_| "{}".to_string())),
        widget_order_json: has_contributions
            .then(|| serde_json::to_string(&widget_order).unwrap_or_else(|_| "[]".to_string())),
        authorized_targets_json: has_contributions
            .then(|| serde_json::to_string(&targets).unwrap_or_else(|_| "[]".to_string())),
        allowed_media_roots_json: has_contributions.then(|| "[]".to_string()),
        dev_ui_url: None,
        action_concurrency_limit: None,
        kv_version,
    }
}

// ---------------------------------------------------------------------------
// Manifest extension validation (themes, permissions, slot references)
// ---------------------------------------------------------------------------

/// Extra validation beyond manifest schema/loader checks: permission names,
/// kind-specific action/slot rules, and strict offline theme document parsing.
pub fn validate_manifest_extensions(
    manifest: &Manifest,
    package_dir: &Path,
) -> Result<(), String> {
    for permission in &manifest.permissions {
        if !PLUGIN_PERMISSIONS.contains(&permission.as_str()) {
            return Err(format!("unknown permission `{permission}`"));
        }
    }
    if manifest.kind != ScriptKind::Plugin && !manifest.actions.is_empty() {
        return Err("actions are only allowed for kind: plugin".to_string());
    }
    if manifest.kind != ScriptKind::Plugin
        && manifest
            .permissions
            .iter()
            .any(|permission| permission == "actions" || permission == "storage")
    {
        return Err(
            "the `actions` and `storage` permissions are only allowed for kind: plugin".to_string(),
        );
    }
    if manifest.kind == ScriptKind::Plugin
        && manifest
            .contributions
            .as_ref()
            .is_some_and(|contributions| contributions.themes.len() > 8)
    {
        return Err("contributions.themes exceed 8 themes".to_string());
    }
    if let Some(contributions) = &manifest.contributions {
        for theme in &contributions.themes {
            let resolved = resolve_theme_path(package_dir, &theme.file)?;
            let bytes = fs::read(&resolved)
                .map_err(|error| format!("cannot read theme `{}`: {error}", theme.id))?;
            if bytes.len() > MAX_THEME_BYTES {
                return Err(format!("theme `{}` exceeds 128 KiB", theme.id));
            }
            if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
                return Err(format!("theme `{}` must be UTF-8 without BOM", theme.id));
            }
            let text = std::str::from_utf8(&bytes)
                .map_err(|error| format!("theme `{}` is not UTF-8: {error}", theme.id))?;
            let value: Value = serde_json::from_str(text)
                .map_err(|error| format!("theme `{}` is not strict JSON: {error}", theme.id))?;
            let spec = ThemeSpecView {
                id: theme.id.clone(),
                name: theme.name.clone(),
                appearance: theme.appearance.clone(),
                extends: theme.extends.clone(),
                file: theme.file.clone(),
            };
            parse_theme_document(&spec, &value)?;
        }
    }
    Ok(())
}

fn resolve_theme_path(package_dir: &Path, file: &str) -> Result<PathBuf, String> {
    let relative = Path::new(file);
    if relative.is_absolute() || file.contains(':') {
        return Err(format!("theme file `{file}` must be a package-relative path"));
    }
    let candidate = package_dir.join(relative);
    let canonical = fs::canonicalize(&candidate)
        .map_err(|error| format!("cannot resolve theme file `{file}`: {error}"))?;
    let root = fs::canonicalize(package_dir)
        .map_err(|error| format!("cannot resolve package directory: {error}"))?;
    if !canonical.starts_with(&root) {
        return Err(format!("theme file `{file}` escapes the package directory"));
    }
    Ok(canonical)
}

// ---------------------------------------------------------------------------
// Plugin theme documents and WCAG diagnostics
// ---------------------------------------------------------------------------

const THEME_COLOR_KEYS: [&str; 56] = [
    "bg.canvas",
    "bg.sidebar",
    "bg.surface",
    "bg.surfaceHover",
    "bg.elevated",
    "bg.input",
    "bg.log",
    "border.subtle",
    "border.default",
    "border.strong",
    "border.control",
    "text.primary",
    "text.secondary",
    "text.muted",
    "text.disabled",
    "accent.primary",
    "accent.hover",
    "accent.pressed",
    "accent.foreground",
    "accent.soft",
    "selection",
    "focus.ringInner",
    "focus.ringOuter",
    "focus.ring",
    "focus.inputGlow",
    "status.running",
    "status.running.text",
    "status.running.soft",
    "status.ready",
    "status.ready.text",
    "status.ready.soft",
    "status.success",
    "status.success.text",
    "status.success.soft",
    "status.waiting",
    "status.waiting.text",
    "status.waiting.soft",
    "status.warning",
    "status.warning.text",
    "status.warning.soft",
    "status.stopping",
    "status.stopping.text",
    "status.stopping.soft",
    "status.error",
    "status.error.text",
    "status.error.soft",
    "status.unavailable",
    "status.unavailable.text",
    "status.unavailable.soft",
    "status.info",
    "status.info.text",
    "status.info.soft",
    "log.stdout",
    "log.stderr",
    "log.timestamp",
    "log.protocol",
];

fn is_valid_theme_color_key(key: &str) -> bool {
    if THEME_COLOR_KEYS.contains(&key) {
        return true;
    }
    // Remaining documented log/status token families permitted by doc/03 §27.5.
    let log_keys = [
        "log.warning",
        "log.rowHover",
        "log.rowCurrent",
        "log.searchHit",
    ];
    if log_keys.contains(&key) {
        return true;
    }
    for state in [
        "running",
        "ready",
        "success",
        "waiting",
        "warning",
        "stopping",
        "error",
        "unavailable",
        "info",
    ] {
        for suffix in ["", ".text", ".soft"] {
            if key == format!("status.{state}{suffix}") {
                return true;
            }
        }
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThemeContrastCheck {
    pub foreground: String,
    pub background: String,
    pub ratio: String,
    pub passes_aa: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ThemeDiagnostics {
    pub warnings: Vec<String>,
    pub contrast: Vec<ThemeContrastCheck>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidatedTheme {
    pub spec: ThemeSpecView,
    pub colors: BTreeMap<String, String>,
    pub shadows: BTreeMap<String, String>,
    pub decorations: BTreeMap<String, Value>,
    pub diagnostics: ThemeDiagnostics,
}

fn parse_theme_document(spec: &ThemeSpecView, value: &Value) -> Result<ValidatedTheme, String> {
    let object = value
        .as_object()
        .ok_or_else(|| "theme document must be a JSON object".to_string())?;
    let schema_version = object
        .get("schemaVersion")
        .and_then(Value::as_u64)
        .ok_or_else(|| "theme schemaVersion must be the integer 1".to_string())?;
    if schema_version != 1 {
        return Err("theme schemaVersion must be 1".to_string());
    }
    if object.get("name").and_then(Value::as_str) != Some(spec.name.as_str()) {
        return Err("theme name must match the manifest declaration".to_string());
    }
    if object.get("appearance").and_then(Value::as_str) != Some(spec.appearance.as_str()) {
        return Err("theme appearance must match the manifest declaration".to_string());
    }
    if object.get("extends").and_then(Value::as_str) != Some(spec.extends.as_str()) {
        return Err("theme extends must match the manifest declaration".to_string());
    }
    let colors_object = object
        .get("colors")
        .and_then(Value::as_object)
        .ok_or_else(|| "theme colors must be an object".to_string())?;
    let mut warnings = Vec::new();
    let mut colors = BTreeMap::new();
    for (key, value) in colors_object {
        let Some(raw) = value.as_str() else {
            return Err(format!("theme color `{key}` must be a string"));
        };
        if !is_valid_theme_color_key(key) {
            warnings.push(format!("unknown theme color key `{key}` ignored"));
            continue;
        }
        validate_color_literal(raw).map_err(|message| format!("theme color `{key}`: {message}"))?;
        colors.insert(key.clone(), raw.trim().to_string());
    }
    let mut shadows = BTreeMap::new();
    if let Some(shadow_value) = object.get("shadows") {
        let shadow_object = shadow_value
            .as_object()
            .ok_or_else(|| "theme shadows must be an object".to_string())?;
        for (key, value) in shadow_object {
            if !["popover", "dialog", "buttonSecondary"].contains(&key.as_str()) {
                warnings.push(format!("unknown theme shadow key `{key}` ignored"));
                continue;
            }
            let raw = value
                .as_str()
                .ok_or_else(|| format!("theme shadow `{key}` must be a string"))?;
            validate_shadow(raw)
                .map_err(|message| format!("theme shadow `{key}`: {message}"))?;
            shadows.insert(key.clone(), raw.trim().to_string());
        }
    }
    let mut decorations = BTreeMap::new();
    if let Some(decoration_value) = object.get("decorations") {
        let decoration_object = decoration_value
            .as_object()
            .ok_or_else(|| "theme decorations must be an object".to_string())?;
        let mut log_font_size: Option<u64> = None;
        for (key, value) in decoration_object {
            match key.as_str() {
                "sidebarActiveIndicator" => {
                    match value.as_str() {
                        Some("bar") | Some("pill") => {
                            decorations.insert(key.clone(), value.clone());
                        }
                        _ => return Err(
                            "theme decorations.sidebarActiveIndicator must be `bar` or `pill`"
                                .to_string(),
                        ),
                    }
                }
                "focusStyle" => match value.as_str() {
                    Some("dual-ring") | Some("outline-glow") => {
                        decorations.insert(key.clone(), value.clone());
                    }
                    _ => {
                        return Err(
                            "theme decorations.focusStyle must be `dual-ring` or `outline-glow`"
                                .to_string(),
                        )
                    }
                },
                "logFontSize" => {
                    let Some(size) = value.as_u64() else {
                        return Err("theme decorations.logFontSize must be an integer".to_string());
                    };
                    if !(12..=16).contains(&size) {
                        return Err("theme decorations.logFontSize must be within 12..=16".to_string());
                    }
                    log_font_size = Some(size);
                    decorations.insert(key.clone(), value.clone());
                }
                "logLineHeight" => {
                    let Some(height) = value.as_u64() else {
                        return Err("theme decorations.logLineHeight must be an integer".to_string());
                    };
                    if !(18..=26).contains(&height) {
                        return Err(
                            "theme decorations.logLineHeight must be within 18..=26".to_string()
                        );
                    }
                    decorations.insert(key.clone(), value.clone());
                }
                _ => warnings.push(format!("unknown theme decoration key `{key}` ignored")),
            }
        }
        if let (Some(size), Some(height)) = (
            log_font_size,
            decorations
                .get("logLineHeight")
                .and_then(Value::as_u64),
        ) {
            if height < size + 4 {
                return Err(
                    "theme decorations.logLineHeight must be >= logFontSize + 4".to_string(),
                );
            }
        }
    }
    let diagnostics = diagnostics_for_theme(spec, &colors, warnings);
    Ok(ValidatedTheme {
        spec: spec.clone(),
        colors,
        shadows,
        decorations,
        diagnostics,
    })
}

fn validate_color_literal(raw: &str) -> Result<(), String> {
    let value = raw.trim();
    if let Some(hex) = value.strip_prefix('#') {
        if !matches!(hex.len(), 3 | 4 | 6 | 8)
            || !hex.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err("invalid hex color literal".to_string());
        }
        return Ok(());
    }
    let lower = value.to_ascii_lowercase();
    let body = if let Some(rest) = lower.strip_prefix("rgba(") {
        rest.strip_suffix(')').ok_or_else(|| "unterminated rgba()".to_string())?
    } else if let Some(rest) = lower.strip_prefix("rgb(") {
        rest.strip_suffix(')').ok_or_else(|| "unterminated rgb()".to_string())?
    } else {
        return Err("color must be #RGB/#RRGGBB/#RRGGBBAA/rgb()/rgba()".to_string());
    };
    let parts: Vec<&str> = body.split(',').map(str::trim).collect();
    if lower.starts_with("rgb(") && parts.len() != 3
        || lower.starts_with("rgba(") && parts.len() != 4
    {
        return Err("wrong rgb()/rgba() argument count".to_string());
    }
    for (index, part) in parts.iter().enumerate() {
        let value: f64 = part
            .parse()
            .map_err(|_| "rgb() arguments must be numeric".to_string())?;
        if index < 3 {
            if !(0.0..=255.0).contains(&value) {
                return Err("rgb() channels must be within 0..=255".to_string());
            }
        } else if !(0.0..=1.0).contains(&value) {
            return Err("rgba() alpha must be within 0..=1".to_string());
        }
    }
    Ok(())
}

fn validate_shadow(raw: &str) -> Result<(), String> {
    let value = raw.trim();
    if value == "none" {
        return Ok(());
    }
    if value.is_empty() || value.len() > 256 {
        return Err("box-shadow must be 1..=256 characters".to_string());
    }
    let lower = value.to_ascii_lowercase();
    for forbidden in ["url(", "@", ";", "{", "}", "expression(", "javascript:"] {
        if lower.contains(forbidden) {
            return Err(format!("box-shadow contains forbidden `{forbidden}`"));
        }
    }
    let mut depth = 0i32;
    for ch in value.chars() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return Err("unbalanced parentheses in box-shadow".to_string());
                }
            }
            _ => {}
        }
    }
    if depth != 0 {
        return Err("unbalanced parentheses in box-shadow".to_string());
    }
    if !value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || " ,.#%()-+".contains(c))
    {
        return Err("box-shadow contains unsupported characters".to_string());
    }
    Ok(())
}

// Built-in baseline token maps are read from the shipped theme CSS at compile
// time so the offline theme catalog never needs runtime source files.
fn css_token_map(css: &str) -> BTreeMap<String, String> {
    let mut tokens = BTreeMap::new();
    for line in css.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("--") else {
            continue;
        };
        let Some((name, value)) = rest.split_once(':') else {
            continue;
        };
        let value = value.trim().trim_end_matches(';').trim();
        if name.is_empty() || value.is_empty() {
            continue;
        }
        tokens.insert(name.to_string(), value.to_string());
    }
    // Resolve simple var(--x) indirections within the same sheet.
    for _ in 0..4 {
        let snapshot = tokens.clone();
        for value in tokens.values_mut() {
            if let Some(inner) = value
                .trim()
                .strip_prefix("var(")
                .and_then(|v| v.strip_suffix(')'))
            {
                if let Some(resolved) = snapshot.get(inner.trim()) {
                    *value = resolved.clone();
                }
            }
        }
    }
    tokens
}

fn builtin_tokens(base: &str) -> Option<BTreeMap<String, String>> {
    match base {
        "cyberpunk-2077" => Some(css_token_map(include_str!(
            "../../../src/styles/cyberpunk-2077.css"
        ))),
        "notion-linear" => Some(css_token_map(include_str!(
            "../../../src/styles/notion-linear.css"
        ))),
        _ => None,
    }
}

fn theme_color_css_var(key: &str) -> String {
    let mut out = String::from("--");
    for ch in key.chars() {
        match ch {
            '.' => out.push('-'),
            c if c.is_ascii_uppercase() => {
                out.push('-');
                out.push(c.to_ascii_lowercase());
            }
            c => out.push(c),
        }
    }
    out
}

fn resolve_theme_tokens(spec: &ThemeSpecView, colors: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut tokens = builtin_tokens(&spec.extends).unwrap_or_default();
    for (key, value) in colors {
        tokens.insert(theme_color_css_var(key), value.clone());
    }
    tokens
}

fn parse_css_color(raw: &str) -> Option<(f64, f64, f64)> {
    let value = raw.trim();
    if let Some(hex) = value.strip_prefix('#') {
        let expanded = match hex.len() {
            3 => hex.chars().flat_map(|c| [c, c]).collect::<String>(),
            4 => hex.chars().take(3).flat_map(|c| [c, c]).collect::<String>(),
            6 | 8 => hex.chars().take(6).collect::<String>(),
            _ => return None,
        };
        if expanded.len() != 6 {
            return None;
        }
        let r = u8::from_str_radix(&expanded[0..2], 16).ok()? as f64;
        let g = u8::from_str_radix(&expanded[2..4], 16).ok()? as f64;
        let b = u8::from_str_radix(&expanded[4..6], 16).ok()? as f64;
        return Some((r, g, b));
    }
    let lower = value.to_ascii_lowercase();
    let body = lower
        .strip_prefix("rgba(")
        .or_else(|| lower.strip_prefix("rgb("))?
        .strip_suffix(')')?;
    let parts: Vec<f64> = body
        .split(',')
        .map(|part| part.trim().parse::<f64>())
        .collect::<Result<_, _>>()
        .ok()?;
    if parts.len() < 3 {
        return None;
    }
    Some((parts[0], parts[1], parts[2]))
}

fn relative_luminance(rgb: (f64, f64, f64)) -> f64 {
    fn channel(value: f64) -> f64 {
        let s = value / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * channel(rgb.0) + 0.7152 * channel(rgb.1) + 0.0722 * channel(rgb.2)
}

fn contrast_ratio(foreground: &str, background: &str) -> Option<f64> {
    let fg = relative_luminance(parse_css_color(foreground)?);
    let bg = relative_luminance(parse_css_color(background)?);
    let (lighter, darker) = if fg >= bg { (fg, bg) } else { (bg, fg) };
    Some((lighter + 0.05) / (darker + 0.05))
}

fn diagnostics_for_theme(
    spec: &ThemeSpecView,
    colors: &BTreeMap<String, String>,
    mut warnings: Vec<String>,
) -> ThemeDiagnostics {
    let tokens = resolve_theme_tokens(spec, colors);
    let mut pairs: Vec<(String, String)> = vec![
        ("--text-primary".to_string(), "--bg-canvas".to_string()),
        ("--text-primary".to_string(), "--bg-surface".to_string()),
        (
            "--accent-foreground".to_string(),
            "--accent-primary".to_string(),
        ),
        ("--log-stdout".to_string(), "--bg-log".to_string()),
    ];
    for state in [
        "running",
        "ready",
        "success",
        "waiting",
        "warning",
        "stopping",
        "error",
        "unavailable",
        "info",
    ] {
        pairs.push((
            format!("--status-{state}-text"),
            "--bg-surface".to_string(),
        ));
    }
    let mut contrast = Vec::new();
    for (fg_var, bg_var) in pairs {
        let Some(fg) = tokens.get(&fg_var) else {
            continue;
        };
        let Some(bg) = tokens.get(&bg_var) else {
            continue;
        };
        if let Some(ratio) = contrast_ratio(fg, bg) {
            let passes = ratio >= 4.5;
            if !passes {
                warnings.push(format!(
                    "contrast check {fg_var}/{bg_var} is {:.2}:1 (< 4.5:1 WCAG AA)",
                    ratio
                ));
            }
            contrast.push(ThemeContrastCheck {
                foreground: fg_var,
                background: bg_var,
                ratio: format!("{ratio:.2}"),
                passes_aa: passes,
            });
        }
    }
    ThemeDiagnostics { warnings, contrast }
}

// ---------------------------------------------------------------------------
// Row loading / persisted state
// ---------------------------------------------------------------------------

const ROW_COLUMNS: &str = "id, path, manifest_id, name, version, kind, manifest_json, trusted,
    available, package_generation, package_fingerprint, negotiation_summary,
    authorization_revision, kv_version, contributions_json, permissions_json,
    enabled_slots_json, widget_order_json, authorized_targets_json,
    allowed_media_roots_json, dev_ui_url, action_concurrency_limit, removed_at, updated_at";

#[derive(Debug, Clone)]
struct PluginRow {
    id: String,
    path: String,
    manifest_id: String,
    name: String,
    version: Option<String>,
    kind: String,
    manifest_json: Option<String>,
    trusted: bool,
    available: bool,
    package_generation: i64,
    package_fingerprint: Option<String>,
    negotiation_summary: Option<String>,
    authorization_revision: i64,
    kv_version: i64,
    contributions_json: Option<String>,
    permissions_json: Option<String>,
    enabled_slots_json: Option<String>,
    widget_order_json: Option<String>,
    authorized_targets_json: Option<String>,
    allowed_media_roots_json: Option<String>,
    dev_ui_url: Option<String>,
    action_concurrency_limit: Option<i64>,
    removed_at: Option<String>,
    updated_at: String,
}

fn row_text(row: &ReadRow, key: &str) -> String {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn row_opt_text(row: &ReadRow, key: &str) -> Option<String> {
    row.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn row_i64(row: &ReadRow, key: &str) -> i64 {
    row.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn row_opt_i64(row: &ReadRow, key: &str) -> Option<i64> {
    row.get(key).and_then(Value::as_i64)
}

fn row_flag(row: &ReadRow, key: &str) -> bool {
    row_i64(row, key) != 0
}

impl PluginRow {
    fn from_read_row(row: &ReadRow) -> Self {
        Self {
            id: row_text(row, "id"),
            path: row_text(row, "path"),
            manifest_id: row_text(row, "manifest_id"),
            name: row_text(row, "name"),
            version: row_opt_text(row, "version"),
            kind: row_text(row, "kind"),
            manifest_json: row_opt_text(row, "manifest_json"),
            trusted: row_flag(row, "trusted"),
            available: row_flag(row, "available"),
            package_generation: row_i64(row, "package_generation"),
            package_fingerprint: row_opt_text(row, "package_fingerprint"),
            negotiation_summary: row_opt_text(row, "negotiation_summary"),
            authorization_revision: row_i64(row, "authorization_revision"),
            kv_version: row_i64(row, "kv_version"),
            contributions_json: row_opt_text(row, "contributions_json"),
            permissions_json: row_opt_text(row, "permissions_json"),
            enabled_slots_json: row_opt_text(row, "enabled_slots_json"),
            widget_order_json: row_opt_text(row, "widget_order_json"),
            authorized_targets_json: row_opt_text(row, "authorized_targets_json"),
            allowed_media_roots_json: row_opt_text(row, "allowed_media_roots_json"),
            dev_ui_url: row_opt_text(row, "dev_ui_url"),
            action_concurrency_limit: row_opt_i64(row, "action_concurrency_limit"),
            removed_at: row_opt_text(row, "removed_at"),
            updated_at: row_text(row, "updated_at"),
        }
    }

    fn from_sql_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            path: row.get(1)?,
            manifest_id: row.get(2)?,
            name: row.get(3)?,
            version: row.get(4)?,
            kind: row.get(5)?,
            manifest_json: row.get(6)?,
            trusted: row.get::<_, i64>(7)? != 0,
            available: row.get::<_, i64>(8)? != 0,
            package_generation: row.get(9)?,
            package_fingerprint: row.get(10)?,
            negotiation_summary: row.get(11)?,
            authorization_revision: row.get(12)?,
            kv_version: row.get(13)?,
            contributions_json: row.get(14)?,
            permissions_json: row.get(15)?,
            enabled_slots_json: row.get(16)?,
            widget_order_json: row.get(17)?,
            authorized_targets_json: row.get(18)?,
            allowed_media_roots_json: row.get(19)?,
            dev_ui_url: row.get(20)?,
            action_concurrency_limit: row.get(21)?,
            removed_at: row.get(22)?,
            updated_at: row.get(23)?,
        })
    }

    fn kind_enum(&self) -> Result<ScriptKind, PluginError> {
        match self.kind.as_str() {
            "task" => Ok(ScriptKind::Task),
            "service" => Ok(ScriptKind::Service),
            "plugin" => Ok(ScriptKind::Plugin),
            other => Err(PluginError::new(
                PluginErrorCode::InvalidManifest,
                format!("unknown registration kind `{other}`"),
            )),
        }
    }

    fn manifest(&self) -> Result<Manifest, PluginError> {
        let raw = self.manifest_json.as_deref().ok_or_else(|| {
            PluginError::new(
                PluginErrorCode::InvalidManifest,
                "registration has no manifest snapshot",
            )
        })?;
        parse_manifest_bytes(raw.as_bytes())
            .map_err(|error| PluginError::new(PluginErrorCode::InvalidManifest, error.message))
    }

    fn contributions(&self, manifest: &Manifest) -> ContributionsView {
        self.contributions_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<ContributionsView>(raw).ok())
            .unwrap_or_else(|| ContributionsView::from_manifest(manifest))
    }

    fn permissions(&self, manifest: &Manifest) -> Vec<String> {
        self.permissions_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .unwrap_or_else(|| manifest.permissions.clone())
    }

    fn enabled_slots(&self, manifest: &Manifest) -> EnabledSlots {
        let contributions = self.contributions(manifest);
        self.enabled_slots_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<EnabledSlots>(raw).ok())
            .unwrap_or_else(|| EnabledSlots::initial(&contributions))
    }

    fn widget_order(&self, manifest: &Manifest) -> Vec<String> {
        let contributions = self.contributions(manifest);
        let declared: Vec<String> = contributions
            .dashboard_widgets
            .iter()
            .map(|slot| slot.id.clone())
            .collect();
        let mut order = self
            .widget_order_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .unwrap_or_default();
        order.retain(|id| declared.contains(id));
        for id in declared {
            if !order.contains(&id) {
                order.push(id);
            }
        }
        order
    }

    fn authorized_targets(&self, manifest: &Manifest) -> Vec<AuthorizedTarget> {
        let contributions = self.contributions(manifest);
        self.authorized_targets_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Vec<AuthorizedTarget>>(raw).ok())
            .unwrap_or_else(|| initial_authorized_targets(&contributions))
    }

    fn allowed_media_roots(&self) -> Vec<String> {
        self.allowed_media_roots_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .unwrap_or_default()
    }

    fn effective_action_concurrency(&self) -> u8 {
        self.action_concurrency_limit
            .and_then(|value| u8::try_from(value).ok())
            .filter(|value| (1..=MAX_ACTION_CONCURRENCY).contains(value))
            .unwrap_or(DEFAULT_ACTION_CONCURRENCY)
    }
}

fn load_row(db: &Database, registration_id: &str) -> Result<Option<PluginRow>, PluginError> {
    let sql = format!("SELECT {ROW_COLUMNS} FROM registered_scripts WHERE id = ?1");
    let rows = db
        .read_json(&sql, &[&registration_id])
        .map_err(PluginError::storage)?;
    Ok(rows.first().map(PluginRow::from_read_row))
}

fn load_row_conn(conn: &Connection, registration_id: &str) -> Result<Option<PluginRow>, PluginError> {
    let sql = format!("SELECT {ROW_COLUMNS} FROM registered_scripts WHERE id = ?1");
    conn.query_row(&sql, params![registration_id], PluginRow::from_sql_row)
        .optional()
        .map_err(|error| PluginError::storage(DbError::from(error)))
}

fn require_live_row(db: &Database, registration_id: &str) -> Result<PluginRow, PluginError> {
    let row = load_row(db, registration_id)?.ok_or_else(|| {
        PluginError::new(
            PluginErrorCode::RegistrationNotFound,
            format!("registration `{registration_id}` was not found"),
        )
    })?;
    if row.removed_at.is_some() {
        return Err(PluginError::new(
            PluginErrorCode::RegistrationArchived,
            format!("registration `{registration_id}` is archived"),
        ));
    }
    Ok(row)
}

// ---------------------------------------------------------------------------
// Public DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceDependencyView {
    pub manifest_id: String,
    pub min_version: Option<String>,
    pub max_version_exclusive: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
pub struct SlotRef {
    pub slot: PluginSlotKind,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KvMigrationPlan {
    pub from_version: i64,
    pub to_version: i64,
    pub downgrade: bool,
    pub requires_clear: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PluginContributionsForTarget {
    pub tabs: Vec<PluginContributionTab>,
    pub actions: Vec<PluginContributionAction>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginThemeCatalog {
    pub themes: Vec<ThemeCatalogEntry>,
    pub warnings: Vec<String>,
}

// ---------------------------------------------------------------------------
// PluginHostService: management reads/writes and atomic hot reload
// ---------------------------------------------------------------------------

pub struct PluginHostService<'a> {
    db: &'a Database,
}

impl<'a> PluginHostService<'a> {
    pub fn new(db: &'a Database) -> Self {
        Self { db }
    }

    pub fn package_detail(&self, registration_id: &str) -> Result<PluginPackageDetail, PluginError> {
        let row = require_live_row(self.db, registration_id)?;
        let manifest = row.manifest()?;
        let contributions = row.contributions(&manifest);
        let permissions = row.permissions(&manifest);
        let enabled = row.enabled_slots(&manifest);
        let widget_order = row.widget_order(&manifest);
        let targets = row.authorized_targets(&manifest);
        let mut themes = Vec::new();
        for theme in &contributions.themes {
            let spec = ThemeSpecView {
                id: theme.id.clone(),
                name: theme.name.clone(),
                appearance: theme.appearance.clone(),
                extends: theme.extends.clone(),
                file: theme.file.clone(),
            };
            let diagnostics = match resolve_theme_path(Path::new(&row.path), &theme.file)
                .and_then(|path| {
                    let text = fs::read_to_string(&path)
                        .map_err(|error| format!("cannot read theme `{}`: {error}", theme.id))?;
                    let value: Value = serde_json::from_str(&text).map_err(|error| {
                        format!("theme `{}` is not strict JSON: {error}", theme.id)
                    })?;
                    parse_theme_document(&spec, &value).map(|validated| validated.diagnostics)
                }) {
                Ok(diagnostics) => diagnostics,
                Err(message) => ThemeDiagnostics {
                    warnings: vec![message],
                    contrast: Vec::new(),
                },
            };
            themes.push(PluginThemeSummary {
                id: theme.id.clone(),
                global_id: format!("plugin:{}:{}", row.manifest_id, theme.id),
                name: theme.name.clone(),
                appearance: theme.appearance.clone(),
                extends: theme.extends.clone(),
                file: theme.file.clone(),
                enabled: enabled.is_enabled(PluginSlotKind::Themes, &theme.id),
                diagnostics,
            });
        }
        let kv_usage = PluginKvStore::new(self.db)
            .usage(registration_id)
            .unwrap_or(KvUsage {
                used_bytes: 0,
                max_bytes: plugin_kv::MAX_KV_TOTAL_BYTES,
                entries: 0,
            });
        Ok(PluginPackageDetail {
            registration_id: row.id.clone(),
            manifest_id: row.manifest_id.clone(),
            name: row.name.clone(),
            version: row.version.clone(),
            kind: row.kind.clone(),
            path: row.path.clone(),
            trusted: row.trusted,
            available: row.available,
            package_generation: row.package_generation,
            authorization_revision: row.authorization_revision,
            kv_version: row.kv_version,
            kv_usage,
            contributions,
            declared_permissions: manifest.permissions.clone(),
            permissions,
            enabled_slots: enabled,
            widget_order,
            authorized_targets: targets,
            allowed_media_roots: row.allowed_media_roots(),
            dev_ui_url: row.dev_ui_url.clone(),
            action_concurrency_limit: row
                .action_concurrency_limit
                .and_then(|v| u8::try_from(v).ok()),
            effective_action_concurrency_limit: row.effective_action_concurrency(),
            action_ids: manifest.actions.iter().map(|a| a.id.clone()).collect(),
            service_dependencies: manifest
                .service_dependencies
                .iter()
                .map(|dep| ServiceDependencyView {
                    manifest_id: dep.manifest_id.clone(),
                    min_version: dep.min_version.clone(),
                    max_version_exclusive: dep.max_version_exclusive.clone(),
                })
                .collect(),
            themes,
            updated_at: row.updated_at.clone(),
        })
    }

    pub fn set_slot_enabled(
        &self,
        registration_id: &str,
        slot: PluginSlotKind,
        slot_id: &str,
        enabled: bool,
    ) -> Result<PluginPackageDetail, PluginError> {
        let result = self.mutate_plugin(registration_id, "plugin_slot_updated", |tx, row, manifest| {
            let contributions = row.contributions(manifest);
            let declared = declared_slot_ids(&contributions, slot);
            if !declared.iter().any(|id| id == slot_id) {
                return Err(PluginError::new(
                    PluginErrorCode::InvalidSlot,
                    format!(
                        "slot `{}` `{slot_id}` is not declared by this package",
                        slot.as_str()
                    ),
                ));
            }
            let mut slots = row.enabled_slots(manifest);
            slots.map_mut(slot).insert(slot_id.to_string(), enabled);
            let ts = now_rfc3339();
            tx.execute(
                "UPDATE registered_scripts SET enabled_slots_json = ?1, updated_at = ?2 WHERE id = ?3",
                params![
                    serde_json::to_string(&slots).unwrap_or_else(|_| "{}".to_string()),
                    ts,
                    registration_id
                ],
            )
            .map_err(|error| PluginError::storage(DbError::from(error)))?;
            Ok((
                format!("Plugin slot `{}` `{slot_id}` enabled = {enabled}", slot.as_str()),
                json!({"slot": slot.as_str(), "id": slot_id, "enabled": enabled}),
            ))
        });
        result?;
        self.package_detail(registration_id)
    }

    pub fn set_widget_order(
        &self,
        registration_id: &str,
        order: &[String],
    ) -> Result<PluginPackageDetail, PluginError> {
        self.mutate_plugin(registration_id, "plugin_widget_order_updated", |tx, row, manifest| {
            let contributions = row.contributions(manifest);
            let declared: Vec<String> = contributions
                .dashboard_widgets
                .iter()
                .map(|slot| slot.id.clone())
                .collect();
            let unique: BTreeSet<&String> = order.iter().collect();
            if order.len() != declared.len()
                || unique.len() != order.len()
                || !declared.iter().all(|id| unique.contains(id))
            {
                return Err(PluginError::new(
                    PluginErrorCode::InvalidWidgetOrder,
                    "widgetOrder must be a permutation of the declared dashboardWidgets ids",
                ));
            }
            let ts = now_rfc3339();
            tx.execute(
                "UPDATE registered_scripts SET widget_order_json = ?1, updated_at = ?2 WHERE id = ?3",
                params![
                    serde_json::to_string(order).unwrap_or_else(|_| "[]".to_string()),
                    ts,
                    registration_id
                ],
            )
            .map_err(|error| PluginError::storage(DbError::from(error)))?;
            Ok((
                "Widget order updated".to_string(),
                json!({"widgetOrder": order}),
            ))
        })?;
        self.package_detail(registration_id)
    }

    pub fn set_permissions(
        &self,
        registration_id: &str,
        permissions: &[String],
        confirmed: bool,
    ) -> Result<PluginPackageDetail, PluginError> {
        self.mutate_plugin(registration_id, "plugin_authorization_updated", |tx, row, manifest| {
            let current = row.permissions(manifest);
            let declared = manifest.permissions.clone();
            for permission in permissions {
                if !declared.iter().any(|p| p == permission) {
                    return Err(PluginError::new(
                        PluginErrorCode::InvalidArgument,
                        format!("permission `{permission}` is not declared by the manifest"),
                    ));
                }
            }
            let desired: BTreeSet<&String> = permissions.iter().collect();
            let current_set: BTreeSet<&String> = current.iter().collect();
            let added: Vec<String> = desired
                .difference(&current_set)
                .map(|value| (*value).clone())
                .collect();
            let removed: Vec<String> = current_set
                .difference(&desired)
                .map(|value| (*value).clone())
                .collect();
            if !added.is_empty() && !confirmed {
                return Err(PluginError::new(
                    PluginErrorCode::AuthorizationConfirmationRequired,
                    "granting additional plugin permissions requires explicit confirmation",
                )
                .with_detail(json!({
                    "addedPermissions": added,
                    "removedPermissions": removed,
                })));
            }
            let ordered: Vec<String> = declared
                .iter()
                .filter(|permission| desired.contains(permission))
                .cloned()
                .collect();
            let ts = now_rfc3339();
            tx.execute(
                "UPDATE registered_scripts
                 SET permissions_json = ?1,
                     authorization_revision = authorization_revision + 1,
                     updated_at = ?2
                 WHERE id = ?3",
                params![
                    serde_json::to_string(&ordered).unwrap_or_else(|_| "[]".to_string()),
                    ts,
                    registration_id
                ],
            )
            .map_err(|error| PluginError::storage(DbError::from(error)))?;
            Ok((
                "Plugin permissions updated".to_string(),
                json!({
                    "permissions": ordered,
                    "added": added,
                    "removed": removed,
                    "confirmed": confirmed,
                }),
            ))
        })?;
        self.package_detail(registration_id)
    }

    pub fn set_authorized_targets(
        &self,
        registration_id: &str,
        targets: &[AuthorizedTarget],
    ) -> Result<PluginPackageDetail, PluginError> {
        self.mutate_plugin(registration_id, "plugin_authorization_updated", |tx, row, manifest| {
            let contributions = row.contributions(manifest);
            let declared = declared_targets(&contributions);
            let mut normalized = Vec::new();
            for target in targets {
                let Some(declared_target) = declared.get(&target.slot_id) else {
                    return Err(PluginError::new(
                        PluginErrorCode::InvalidArgument,
                        format!("slot `{}` has no declared target", target.slot_id),
                    ));
                };
                for manifest_id in &target.manifest_ids {
                    if !declared_target.manifest_ids.contains(manifest_id) {
                        return Err(PluginError::new(
                            PluginErrorCode::InvalidArgument,
                            format!(
                                "target manifestId `{manifest_id}` exceeds the declared target for `{}`",
                                target.slot_id
                            ),
                        ));
                    }
                }
                for kind in &target.kinds {
                    if !declared_target.kinds.contains(kind) {
                        return Err(PluginError::new(
                            PluginErrorCode::InvalidArgument,
                            format!(
                                "target kind `{kind}` exceeds the declared target for `{}`",
                                target.slot_id
                            ),
                        ));
                    }
                }
                let normalized_target = AuthorizedTarget {
                    slot_id: target.slot_id.clone(),
                    manifest_ids: target.manifest_ids.clone(),
                    kinds: target.kinds.clone(),
                }
                .normalized();
                if !normalized_target.manifest_ids.is_empty() || !normalized_target.kinds.is_empty() {
                    normalized.push(normalized_target);
                }
            }
            normalized.sort_by(|a, b| a.slot_id.cmp(&b.slot_id));
            let ts = now_rfc3339();
            tx.execute(
                "UPDATE registered_scripts
                 SET authorized_targets_json = ?1,
                     authorization_revision = authorization_revision + 1,
                     updated_at = ?2
                 WHERE id = ?3",
                params![
                    serde_json::to_string(&normalized).unwrap_or_else(|_| "[]".to_string()),
                    ts,
                    registration_id
                ],
            )
            .map_err(|error| PluginError::storage(DbError::from(error)))?;
            Ok((
                "Plugin authorized targets updated".to_string(),
                json!({"authorizedTargets": normalized}),
            ))
        })?;
        self.package_detail(registration_id)
    }

    pub fn set_allowed_media_roots(
        &self,
        registration_id: &str,
        roots: &[String],
    ) -> Result<PluginPackageDetail, PluginError> {
        self.mutate_plugin(registration_id, "plugin_authorization_updated", |tx, row, manifest| {
            let mut normalized = Vec::new();
            for root in roots {
                let trimmed = root.trim();
                if trimmed.is_empty() {
                    continue;
                }
                crate::protocol::path_resolver::validate_local_drive_absolute_path(trimmed)
                    .map_err(|error| {
                        PluginError::new(
                            PluginErrorCode::InvalidMediaRoot,
                            format!("`{trimmed}` is not a valid local absolute root: {error}"),
                        )
                    })?;
                let canonical = fs::canonicalize(trimmed).map_err(|error| {
                    PluginError::new(
                        PluginErrorCode::InvalidMediaRoot,
                        format!("`{trimmed}` cannot be resolved: {error}"),
                    )
                })?;
                if !canonical.is_dir() {
                    return Err(PluginError::new(
                        PluginErrorCode::InvalidMediaRoot,
                        format!("`{trimmed}` is not a directory"),
                    ));
                }
                let text = canonical.to_string_lossy().into_owned();
                if !normalized.contains(&text) {
                    normalized.push(text);
                }
            }
            let ts = now_rfc3339();
            tx.execute(
                "UPDATE registered_scripts
                 SET allowed_media_roots_json = ?1,
                     authorization_revision = authorization_revision + 1,
                     updated_at = ?2
                 WHERE id = ?3",
                params![
                    serde_json::to_string(&normalized).unwrap_or_else(|_| "[]".to_string()),
                    ts,
                    registration_id
                ],
            )
            .map_err(|error| PluginError::storage(DbError::from(error)))?;
            let _ = manifest;
            let _ = row;
            Ok((
                "Plugin allowed media roots updated".to_string(),
                json!({"allowedMediaRoots": normalized}),
            ))
        })?;
        self.package_detail(registration_id)
    }

    pub fn set_dev_ui_url(
        &self,
        registration_id: &str,
        dev_ui_url: Option<&str>,
        gateway_port: u16,
    ) -> Result<PluginPackageDetail, PluginError> {
        let validated = match dev_ui_url.map(str::trim).filter(|value| !value.is_empty()) {
            Some(raw) => Some(validate_dev_ui_url(raw, gateway_port)?),
            None => None,
        };
        self.mutate_plugin(registration_id, "plugin_dev_ui_url_updated", |tx, _row, _manifest| {
            let ts = now_rfc3339();
            tx.execute(
                "UPDATE registered_scripts SET dev_ui_url = ?1, updated_at = ?2 WHERE id = ?3",
                params![validated, ts, registration_id],
            )
            .map_err(|error| PluginError::storage(DbError::from(error)))?;
            Ok((
                "Plugin local dev server URL updated".to_string(),
                json!({"devUiUrl": validated}),
            ))
        })?;
        self.package_detail(registration_id)
    }

    pub fn set_action_concurrency_limit(
        &self,
        registration_id: &str,
        limit: Option<u8>,
    ) -> Result<PluginPackageDetail, PluginError> {
        if let Some(value) = limit {
            if !(1..=MAX_ACTION_CONCURRENCY).contains(&value) {
                return Err(PluginError::new(
                    PluginErrorCode::InvalidArgument,
                    format!("action concurrency limit must be within 1..=8, got {value}"),
                ));
            }
        }
        self.mutate_plugin(registration_id, "plugin_action_concurrency_updated", |tx, _row, _manifest| {
            let ts = now_rfc3339();
            tx.execute(
                "UPDATE registered_scripts SET action_concurrency_limit = ?1, updated_at = ?2 WHERE id = ?3",
                params![limit.map(i64::from), ts, registration_id],
            )
            .map_err(|error| PluginError::storage(DbError::from(error)))?;
            Ok((
                "Plugin action concurrency updated".to_string(),
                json!({"actionConcurrencyLimit": limit}),
            ))
        })?;
        self.package_detail(registration_id)
    }

    fn mutate_plugin(
        &self,
        registration_id: &str,
        activity_kind: &str,
        f: impl FnOnce(&Transaction<'_>, &PluginRow, &Manifest) -> Result<(String, Value), PluginError>,
    ) -> Result<(), PluginError> {
        let registration = RegistrationService::new(self.db);
        let mut captured: Option<PluginError> = None;
        let result = registration.write_txn(|tx| {
            let row = match load_row_conn(tx, registration_id) {
                Ok(Some(row)) if row.removed_at.is_none() => row,
                Ok(Some(_)) => {
                    let error = PluginError::new(
                        PluginErrorCode::RegistrationArchived,
                        format!("registration `{registration_id}` is archived"),
                    );
                    captured = Some(error.clone());
                    return Err(RegistrationError::new(
                        RegistrationErrorCode::RegistrationArchived,
                        error.message,
                    ));
                }
                Ok(None) => {
                    let error = PluginError::new(
                        PluginErrorCode::RegistrationNotFound,
                        format!("registration `{registration_id}` was not found"),
                    );
                    captured = Some(error.clone());
                    return Err(RegistrationError::new(
                        RegistrationErrorCode::RegistrationNotFound,
                        error.message,
                    ));
                }
                Err(error) => {
                    captured = Some(error.clone());
                    return Err(RegistrationError::new(
                        RegistrationErrorCode::Storage,
                        error.message,
                    ));
                }
            };
            let manifest = match row.manifest() {
                Ok(manifest) => manifest,
                Err(error) => {
                    captured = Some(error.clone());
                    return Err(RegistrationError::new(
                        RegistrationErrorCode::InvalidManifest,
                        error.message,
                    ));
                }
            };
            match f(tx, &row, &manifest) {
                Ok((message, payload)) => {
                    let ts = now_rfc3339();
                    if let Err(error) = insert_activity(
                        tx,
                        "plugin",
                        registration_id,
                        activity_kind,
                        &message,
                        Some(&payload),
                        &ts,
                    ) {
                        captured = Some(PluginError::new(
                            PluginErrorCode::Storage,
                            error.to_string(),
                        ));
                        return Err(RegistrationError::storage(error));
                    }
                    Ok(())
                }
                Err(error) => {
                    captured = Some(error.clone());
                    Err(RegistrationError::new(
                        RegistrationErrorCode::InvalidPolicy,
                        error.message,
                    ))
                }
            }
        });
        match result {
            Ok(()) => Ok(()),
            Err(error) => match captured {
                Some(error) => Err(error),
                None => Err(PluginError::from_registration(error)),
            },
        }
    }
}

fn declared_slot_ids(contributions: &ContributionsView, kind: PluginSlotKind) -> Vec<String> {
    match kind {
        PluginSlotKind::SidebarPages => contributions.sidebar_pages.iter().map(|s| s.id.clone()).collect(),
        PluginSlotKind::DashboardWidgets => contributions
            .dashboard_widgets
            .iter()
            .map(|s| s.id.clone())
            .collect(),
        PluginSlotKind::DetailTabs => contributions.detail_tabs.iter().map(|s| s.id.clone()).collect(),
        PluginSlotKind::DetailActions => contributions
            .detail_actions
            .iter()
            .map(|s| s.id.clone())
            .collect(),
        PluginSlotKind::Themes => contributions.themes.iter().map(|t| t.id.clone()).collect(),
    }
}

// ---------------------------------------------------------------------------
// Authorization diff + atomic hot reload
// ---------------------------------------------------------------------------

fn command_signature(manifest: &Manifest) -> String {
    let entry = manifest.entry.as_ref().map(|entry| {
        json!({
            "executable": entry.executable,
            "args": entry.args,
            "workingDirectory": entry.working_directory,
        })
    });
    let actions: Vec<Value> = manifest
        .actions
        .iter()
        .map(|action| {
            json!({
                "id": action.id,
                "executable": action.executable,
                "args": action.args,
                "workingDirectory": action.working_directory,
            })
        })
        .collect();
    json!({"entry": entry, "actions": actions}).to_string()
}

fn target_set_diff(
    candidate: &SlotTargetView,
    old: Option<&SlotTargetView>,
) -> (SlotTargetView, bool) {
    let old_ids: BTreeSet<&String> = old
        .map(|value| value.manifest_ids.iter().collect())
        .unwrap_or_default();
    let old_kinds: BTreeSet<&String> = old
        .map(|value| value.kinds.iter().collect())
        .unwrap_or_default();
    let added_ids: Vec<String> = candidate
        .manifest_ids
        .iter()
        .filter(|id| !old_ids.contains(*id))
        .cloned()
        .collect();
    let added_kinds: Vec<String> = candidate
        .kinds
        .iter()
        .filter(|kind| !old_kinds.contains(*kind))
        .cloned()
        .collect();
    let expanded = !added_ids.is_empty() || !added_kinds.is_empty();
    (
        SlotTargetView {
            manifest_ids: added_ids,
            kinds: added_kinds,
        },
        expanded,
    )
}

fn declared_service_dependencies(manifest: &Manifest) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for dep in &manifest.service_dependencies {
        let canonical = json!({
            "manifestId": dep.manifest_id,
            "minVersion": dep.min_version,
            "maxVersionExclusive": dep.max_version_exclusive,
        })
        .to_string();
        map.insert(dep.manifest_id.clone(), canonical);
    }
    map
}

pub(crate) fn service_dependency_fingerprint(
    manifest_id: &str,
    min_version: Option<&str>,
    max_version_exclusive: Option<&str>,
) -> String {
    let canonical = json!({
        "manifestId": manifest_id,
        "minVersion": min_version,
        "maxVersionExclusive": max_version_exclusive,
    })
    .to_string();
    let digest = Sha256::digest(canonical.as_bytes());
    format!("sha256:{digest:x}")
}

fn compute_reload_diff(
    old_manifest: &Manifest,
    old_contributions: &ContributionsView,
    old_targets: &[AuthorizedTarget],
    new_manifest: &Manifest,
    new_contributions: &ContributionsView,
) -> AuthorizationDiff {
    let old_declared: BTreeSet<&String> = old_manifest.permissions.iter().collect();
    let new_declared: BTreeSet<&String> = new_manifest.permissions.iter().collect();
    let added_permissions = new_declared
        .difference(&old_declared)
        .map(|p| (*p).clone())
        .collect();
    let removed_permissions = old_declared
        .difference(&new_declared)
        .map(|p| (*p).clone())
        .collect();

    let mut added_slots = Vec::new();
    let mut removed_slots = Vec::new();
    for slot_kind in PluginSlotKind::all() {
        let old_ids: BTreeSet<String> = declared_slot_ids(old_contributions, slot_kind)
            .into_iter()
            .collect();
        let new_ids: BTreeSet<String> = declared_slot_ids(new_contributions, slot_kind)
            .into_iter()
            .collect();
        for id in new_ids.difference(&old_ids) {
            added_slots.push(SlotRef {
                slot: slot_kind,
                id: id.clone(),
            });
        }
        for id in old_ids.difference(&new_ids) {
            removed_slots.push(SlotRef {
                slot: slot_kind,
                id: id.clone(),
            });
        }
    }

    let old_actions: BTreeSet<String> = old_manifest.actions.iter().map(|a| a.id.clone()).collect();
    let new_actions: BTreeSet<String> = new_manifest.actions.iter().map(|a| a.id.clone()).collect();
    let added_actions = new_actions.difference(&old_actions).cloned().collect();
    let removed_actions = old_actions.difference(&new_actions).cloned().collect();

    let old_declared_targets = declared_targets(old_contributions);
    let new_declared_targets = declared_targets(new_contributions);
    let mut added_targets = Vec::new();
    let mut removed_targets = Vec::new();
    for (slot_id, candidate) in &new_declared_targets {
        let old = old_declared_targets.get(slot_id);
        let (added, expanded) = target_set_diff(candidate, old);
        if old.is_some() {
            if expanded {
                added_targets.push(
                    AuthorizedTarget {
                        slot_id: slot_id.clone(),
                        manifest_ids: added.manifest_ids,
                        kinds: added.kinds,
                    }
                    .normalized(),
                );
            }
        } else {
            added_targets.push(
                AuthorizedTarget {
                    slot_id: slot_id.clone(),
                    manifest_ids: candidate.manifest_ids.clone(),
                    kinds: candidate.kinds.clone(),
                }
                .normalized(),
            );
        }
    }
    for target in old_targets {
        if !new_declared_targets.contains_key(&target.slot_id) {
            removed_targets.push(target.clone());
        }
    }

    let old_deps = declared_service_dependencies(old_manifest);
    let new_deps = declared_service_dependencies(new_manifest);
    let added_service_dependencies = new_deps
        .keys()
        .filter(|id| !old_deps.contains_key(*id))
        .cloned()
        .collect();
    let removed_service_dependencies = old_deps
        .keys()
        .filter(|id| !new_deps.contains_key(*id))
        .cloned()
        .collect();

    AuthorizationDiff {
        added_permissions,
        removed_permissions,
        added_slots,
        removed_slots,
        added_actions,
        removed_actions,
        added_targets,
        removed_targets,
        added_service_dependencies,
        removed_service_dependencies,
    }
}

fn resolved_authorized_targets(
    new_contributions: &ContributionsView,
    old_targets: &[AuthorizedTarget],
    diff: &AuthorizationDiff,
    approvals: bool,
) -> Vec<AuthorizedTarget> {
    let new_declared = declared_targets(new_contributions);
    let mut resolved = Vec::new();
    for (slot_id, declared) in &new_declared {
        let existing = old_targets.iter().find(|target| &target.slot_id == slot_id);
        let expanded = diff.added_targets.iter().find(|target| &target.slot_id == slot_id);
        let target = if approvals && expanded.is_some() {
            Some(AuthorizedTarget {
                slot_id: slot_id.clone(),
                manifest_ids: declared.manifest_ids.clone(),
                kinds: declared.kinds.clone(),
            })
        } else {
            existing.map(|existing| AuthorizedTarget {
                slot_id: slot_id.clone(),
                manifest_ids: existing
                    .manifest_ids
                    .iter()
                    .filter(|id| declared.manifest_ids.contains(*id))
                    .cloned()
                    .collect(),
                kinds: existing
                    .kinds
                    .iter()
                    .filter(|kind| declared.kinds.contains(*kind))
                    .cloned()
                    .collect(),
            })
        };
        if let Some(mut target) = target {
            target = target.normalized();
            if !target.manifest_ids.is_empty() || !target.kinds.is_empty() {
                resolved.push(target);
            }
        }
    }
    resolved.sort_by(|a, b| a.slot_id.cmp(&b.slot_id));
    resolved
}

fn merged_enabled_slots(old: &EnabledSlots, contributions: &ContributionsView) -> EnabledSlots {
    let mut merged = EnabledSlots::default();
    for kind in PluginSlotKind::all() {
        for id in declared_slot_ids(contributions, kind) {
            let enabled = old.is_enabled(kind, &id);
            // A newly declared slot defaults to enabled; retained slots keep
            // the user's explicit toggle.
            let enabled = if old.map(kind).contains_key(&id) {
                enabled
            } else {
                true
            };
            merged.map_mut(kind).insert(id, enabled);
        }
    }
    merged
}

fn merged_widget_order(old: &[String], contributions: &ContributionsView) -> Vec<String> {
    let declared: Vec<String> = contributions
        .dashboard_widgets
        .iter()
        .map(|slot| slot.id.clone())
        .collect();
    let mut order: Vec<String> = old
        .iter()
        .filter(|id| declared.contains(id))
        .cloned()
        .collect();
    for id in declared {
        if !order.contains(&id) {
            order.push(id);
        }
    }
    order
}

impl<'a> PluginHostService<'a> {
    fn mark_reload_failure(
        &self,
        registration_id: &str,
        update: FailureUpdate,
        activity_kind: &str,
        message: &str,
        payload: Value,
    ) -> Result<(), PluginError> {
        let registration = RegistrationService::new(self.db);
        let _ = registration.write_txn(|tx| {
            let Some(current) = load_row_conn(tx, registration_id)
                .map_err(|error| RegistrationError::new(RegistrationErrorCode::Storage, error.message))?
            else {
                return Ok(());
            };
            if current.removed_at.is_some() {
                return Ok(());
            }
            let new_available = match update {
                FailureUpdate::KeepStatus => return Ok(()),
                FailureUpdate::UnavailableOnly => false,
                FailureUpdate::UnavailableAndUntrusted => false,
            };
            let new_trusted = match update {
                FailureUpdate::UnavailableAndUntrusted => false,
                _ => current.trusted,
            };
            if !current.available && current.trusted == new_trusted {
                return Ok(());
            }
            let ts = now_rfc3339();
            tx.execute(
                "UPDATE registered_scripts
                 SET available = ?1, trusted = ?2, updated_at = ?3
                 WHERE id = ?4 AND removed_at IS NULL",
                params![
                    i64::from(new_available),
                    i64::from(new_trusted),
                    ts,
                    registration_id
                ],
            )
            .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
            insert_activity(
                tx,
                "plugin",
                registration_id,
                activity_kind,
                message,
                Some(&payload),
                &ts,
            )
            .map_err(RegistrationError::storage)?;
            Ok(())
        });
        Ok(())
    }

    pub fn reload_plugin(
        &self,
        request: &PluginReloadRequest,
    ) -> Result<PluginReloadOutcome, PluginError> {
        let registration_id = request.registration_id.as_str();
        let row = require_live_row(self.db, registration_id)?;
        let old_manifest = row.manifest()?;
        let old_contributions = row.contributions(&old_manifest);
        let old_permissions = row.permissions(&old_manifest);
        let old_enabled = row.enabled_slots(&old_manifest);
        let old_widgets = row.widget_order(&old_manifest);
        let old_targets = row.authorized_targets(&old_manifest);
        let old_kind = row.kind_enum()?;

        let registration = RegistrationService::new(self.db);
        let prepared = match registration.prepare_candidate(Path::new(&row.path)) {
            Ok(prepared) => prepared,
            Err(error) => {
                let activity_kind = if error.code == RegistrationErrorCode::InvalidDirectory {
                    "registration_unavailable"
                } else {
                    "registration_validation_failed"
                };
                let _ = self.mark_reload_failure(
                    registration_id,
                    FailureUpdate::UnavailableOnly,
                    activity_kind,
                    &format!("Plugin validation failed: {}", error.message),
                    json!({
                        "manifestId": row.manifest_id,
                        "errorCode": format!("{:?}", error.code),
                        "message": error.message,
                    }),
                );
                return Err(PluginError::from_registration(error));
            }
        };
        let manifest = &prepared.manifest;

        let identity_changed = manifest.id != row.manifest_id
            || manifest.kind != old_kind
            || row.manifest_json.as_deref().is_some_and(|raw| {
                serde_json::from_str::<Value>(raw)
                    .ok()
                    .and_then(|v| {
                        v.get("protocolVersion")
                            .and_then(Value::as_str)
                            .map(protocol_major)
                    })
                    .is_some_and(|old_major| old_major != manifest.protocol_version.major)
            });
        if identity_changed {
            let _ = self.mark_reload_failure(
                registration_id,
                FailureUpdate::UnavailableAndUntrusted,
                "registration_identity_changed",
                "Package identity/kind/major protocol changed; in-place upgrade is forbidden",
                json!({
                    "manifestId": row.manifest_id,
                    "candidateManifestId": manifest.id,
                    "kind": row.kind,
                    "candidateKind": prefixed_kind(manifest.kind),
                }),
            );
            return Err(PluginError::new(
                PluginErrorCode::IdentityChanged,
                format!(
                    "package identity changed from `{}` ({}) to `{}` ({})",
                    row.manifest_id,
                    row.kind,
                    manifest.id,
                    prefixed_kind(manifest.kind)
                ),
            ));
        }

        let old_command = command_signature(&old_manifest);
        let new_command = command_signature(manifest);
        let command_changed = old_command != new_command;
        let path_changed = prepared.canonical_path != row.path;
        let trust_required = command_changed || path_changed;
        if trust_required && !request.trust_confirmed {
            let _ = self.mark_reload_failure(
                registration_id,
                FailureUpdate::UnavailableAndUntrusted,
                "registration_trust_required",
                "Package entry/action command or location changed; trust confirmation required",
                json!({
                    "manifestId": row.manifest_id,
                    "commandChanged": command_changed,
                    "pathChanged": path_changed,
                }),
            );
            return Err(PluginError::new(
                PluginErrorCode::TrustRequired,
                "package entry/action command or location changed; re-confirm code trust",
            ));
        }

        let new_contributions = ContributionsView::from_manifest(manifest);
        let diff = compute_reload_diff(
            &old_manifest,
            &old_contributions,
            &old_targets,
            manifest,
            &new_contributions,
        );
        if diff.requires_confirmation() && !request.approve_authorization_changes {
            return Err(PluginError::new(
                PluginErrorCode::AuthorizationConfirmationRequired,
                "reload expands plugin permissions or cross-registration targets; confirm the authorization diff",
            )
            .with_detail(serde_json::to_value(&diff).unwrap_or(Value::Null)));
        }

        if old_kind == ScriptKind::Plugin {
            let active: i64 = self
                .db
                .read_json(
                    "SELECT COUNT(*) AS n FROM plugin_action_runs
                     WHERE registration_id = ?1 AND state = 'running'",
                    &[&registration_id],
                )
                .map_err(PluginError::storage)?
                .first()
                .and_then(|row| row.get("n"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if active > 0 {
                return Err(PluginError::new(
                    PluginErrorCode::ActiveRuns,
                    format!(
                        "plugin has {active} active action run(s); wait for them to finish before reloading"
                    ),
                )
                .with_detail(json!({"activeRuns": active})));
            }
        }

        let new_permissions: Vec<String> = manifest
            .permissions
            .iter()
            .filter(|permission| {
                old_permissions.contains(permission)
                    || (request.approve_authorization_changes
                        && diff.added_permissions.contains(permission))
            })
            .cloned()
            .collect();
        let new_enabled = merged_enabled_slots(&old_enabled, &new_contributions);
        let new_widgets = merged_widget_order(&old_widgets, &new_contributions);
        let new_targets = resolved_authorized_targets(
            &new_contributions,
            &old_targets,
            &diff,
            request.approve_authorization_changes,
        );
        let permissions_changed = new_permissions != old_permissions;
        let targets_changed = new_targets != old_targets;
        let authorization_changed = permissions_changed || targets_changed;

        let contributions_json = manifest.contributions.as_ref().map(|_| {
            serde_json::to_string(&new_contributions).unwrap_or_else(|_| "{}".to_string())
        });
        let enabled_slots_json = serde_json::to_string(&new_enabled).unwrap_or_default();
        let widget_order_json = serde_json::to_string(&new_widgets).unwrap_or_default();
        let authorized_targets_json = serde_json::to_string(&new_targets).unwrap_or_default();
        let permissions_json =
            serde_json::to_string(&new_permissions).unwrap_or_else(|_| "[]".to_string());

        let content_changed = row.manifest_json.as_deref() != Some(prepared.snapshot.as_str())
            || row.package_fingerprint.as_deref() != Some(prepared.fingerprint.as_str());
        let metadata_changed = content_changed
            || row.negotiation_summary.as_deref() != Some(prepared.negotiation_summary.as_str())
            || row.version.as_deref() != Some(manifest.version.as_str())
            || row.contributions_json != contributions_json
            || row.enabled_slots_json.as_deref() != Some(enabled_slots_json.as_str())
            || row.widget_order_json.as_deref() != Some(widget_order_json.as_str())
            || row.authorized_targets_json.as_deref() != Some(authorized_targets_json.as_str())
            || row.permissions_json.as_deref() != Some(permissions_json.as_str())
            || row.path != prepared.canonical_path
            || !row.trusted
            || !row.available;

        let storage_declared = manifest
            .permissions
            .iter()
            .any(|permission| permission == "storage");
        let target_kv = storage_declared
            .then(|| manifest.storage_version.map(i64::from).unwrap_or(1));
        let kv_migration = target_kv
            .filter(|target| *target != row.kv_version)
            .map(|to_version| KvMigrationPlan {
                from_version: row.kv_version,
                to_version,
                downgrade: to_version < row.kv_version,
                requires_clear: to_version < row.kv_version,
            });
        if let Some(plan) = &kv_migration {
            if plan.downgrade && !request.clear_kv_on_downgrade {
                return Err(PluginError::from_kv(PluginKvError::new(
                    PluginKvErrorCode::DowngradeRequiresClear,
                    format!(
                        "KV version downgrade {} -> {} requires explicit confirmation to clear plugin storage",
                        plan.from_version, plan.to_version
                    ),
                ))
                .with_detail(serde_json::to_value(plan).unwrap_or(Value::Null)));
            }
        }

        let prepared_snapshot = prepared.snapshot.clone();
        let prepared_fingerprint = prepared.fingerprint.clone();
        let prepared_negotiation = prepared.negotiation_summary.clone();
        let prepared_path = prepared.canonical_path.clone();
        let manifest_id = manifest.id.clone();
        let version = manifest.version.clone();
        let protocol_major = manifest.protocol_version.major as i64;
        let migrations = manifest.storage_migrations.clone();
        let clear_kv = request.clear_kv_on_downgrade;

        let mut captured: Option<PluginError> = None;
        let mut captured_kv: Option<PluginKvError> = None;
        let mut removed_bindings = 0usize;
        let mut final_generation = row.package_generation;
        let mut final_kv_version = row.kv_version;
        let mut final_authorization_revision = row.authorization_revision;
        let mut reloaded = false;

        if metadata_changed || kv_migration.is_some() {
            let result = registration.write_txn(|tx| {
                let current = match load_row_conn(tx, registration_id) {
                    Ok(Some(current)) if current.removed_at.is_none() => current,
                    Ok(Some(_)) => {
                        let error = PluginError::new(
                            PluginErrorCode::RegistrationArchived,
                            format!("registration `{registration_id}` is archived"),
                        );
                        captured = Some(error.clone());
                        return Err(RegistrationError::new(
                            RegistrationErrorCode::RegistrationArchived,
                            error.message,
                        ));
                    }
                    Ok(None) => {
                        let error = PluginError::new(
                            PluginErrorCode::RegistrationNotFound,
                            format!("registration `{registration_id}` was not found"),
                        );
                        captured = Some(error.clone());
                        return Err(RegistrationError::new(
                            RegistrationErrorCode::RegistrationNotFound,
                            error.message,
                        ));
                    }
                    Err(error) => {
                        captured = Some(error.clone());
                        return Err(RegistrationError::new(
                            RegistrationErrorCode::Storage,
                            error.message,
                        ));
                    }
                };
                if current.authorization_revision != row.authorization_revision
                    || current.package_generation != row.package_generation
                    || current.manifest_json != row.manifest_json
                    || current.package_fingerprint != row.package_fingerprint
                {
                    let error = PluginError::new(
                        PluginErrorCode::Conflict,
                        "registration changed concurrently; re-run reload validation",
                    );
                    captured = Some(error.clone());
                    return Err(RegistrationError::new(
                        RegistrationErrorCode::InvalidPolicy,
                        error.message,
                    ));
                }
                if old_kind == ScriptKind::Plugin {
                    let active: i64 = tx
                        .query_row(
                            "SELECT COUNT(*) FROM plugin_action_runs
                             WHERE registration_id = ?1 AND state = 'running'",
                            params![registration_id],
                            |row| row.get(0),
                        )
                        .map_err(|error| {
                            RegistrationError::new(
                                RegistrationErrorCode::Storage,
                                error.to_string(),
                            )
                        })?;
                    if active > 0 {
                        let error = PluginError::new(
                            PluginErrorCode::ActiveRuns,
                            format!(
                                "plugin has {active} active action run(s); wait for them to finish before reloading"
                            ),
                        );
                        captured = Some(error.clone());
                        return Err(RegistrationError::new(
                            RegistrationErrorCode::ActiveRuns,
                            error.message,
                        ));
                    }
                }

                // Remove service bindings whose declaration changed or vanished.
                let bindings: Vec<(String, String, Option<String>)> = {
                    let mut stmt = tx
                        .prepare(
                            "SELECT id, service_manifest_id, declared_fingerprint
                             FROM service_bindings WHERE plugin_registration_id = ?1",
                        )
                        .map_err(|error| {
                            RegistrationError::new(
                                RegistrationErrorCode::Storage,
                                error.to_string(),
                            )
                        })?;
                    let rows = stmt
                        .query_map(params![registration_id], |row| {
                            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                        })
                        .map_err(|error| {
                            RegistrationError::new(
                                RegistrationErrorCode::Storage,
                                error.to_string(),
                            )
                        })?;
                    rows.collect::<Result<Vec<_>, _>>().map_err(|error| {
                        RegistrationError::new(
                            RegistrationErrorCode::Storage,
                            error.to_string(),
                        )
                    })?
                };
                for (binding_id, service_manifest_id, binding_fingerprint) in bindings {
                    let keep = manifest
                        .service_dependencies
                        .iter()
                        .find(|dep| dep.manifest_id == service_manifest_id)
                        .is_some_and(|dep| {
                            let expected = service_dependency_fingerprint(
                                &dep.manifest_id,
                                dep.min_version.as_deref(),
                                dep.max_version_exclusive.as_deref(),
                            );
                            binding_fingerprint.as_deref() == Some(expected.as_str())
                        });
                    if !keep {
                        tx.execute(
                            "DELETE FROM service_bindings WHERE id = ?1",
                            params![binding_id],
                        )
                        .map_err(|error| {
                            RegistrationError::new(
                                RegistrationErrorCode::Storage,
                                error.to_string(),
                            )
                        })?;
                        removed_bindings += 1;
                    }
                }

                let new_kv_version = match target_kv {
                    Some(target) => match plugin_kv::apply_migrations_tx(
                        tx,
                        registration_id,
                        current.kv_version,
                        target,
                        &migrations,
                        clear_kv,
                    ) {
                        Ok(version) => version,
                        Err(error) => {
                            captured_kv = Some(error.clone());
                            return Err(RegistrationError::new(
                                RegistrationErrorCode::Storage,
                                error.message,
                            ));
                        }
                    },
                    None => current.kv_version,
                };

                let ts = now_rfc3339();
                let generation = current.package_generation + i64::from(content_changed);
                let authorization_revision =
                    current.authorization_revision + i64::from(authorization_changed);
                tx.execute(
                    "UPDATE registered_scripts
                     SET path = ?1, version = ?2, protocol_version = ?3, manifest_json = ?4,
                         trusted = 1, available = 1, package_generation = ?5,
                         package_fingerprint = ?6, negotiation_summary = ?7,
                         kv_version = ?8, contributions_json = ?9, permissions_json = ?10,
                         enabled_slots_json = ?11, widget_order_json = ?12,
                         authorized_targets_json = ?13, authorization_revision = ?14,
                         updated_at = ?15
                     WHERE id = ?16 AND removed_at IS NULL",
                    params![
                        prepared_path,
                        version,
                        protocol_major,
                        prepared_snapshot,
                        generation,
                        prepared_fingerprint,
                        prepared_negotiation,
                        new_kv_version,
                        contributions_json,
                        permissions_json,
                        enabled_slots_json,
                        widget_order_json,
                        authorized_targets_json,
                        authorization_revision,
                        ts,
                        registration_id,
                    ],
                )
                .map_err(|error| {
                    RegistrationError::new(RegistrationErrorCode::Storage, error.to_string())
                })?;

                let activity_kind = if content_changed {
                    "plugin_reloaded"
                } else if !current.trusted {
                    "plugin_trust_confirmed"
                } else {
                    "plugin_available"
                };
                let payload = json!({
                    "manifestId": manifest_id,
                    "version": version,
                    "generation": generation,
                    "previousGeneration": current.package_generation,
                    "kvVersion": new_kv_version,
                    "authorizationRevision": authorization_revision,
                    "authorizationDiff": diff,
                    "removedServiceBindings": removed_bindings,
                    "trustConfirmed": request.trust_confirmed,
                    "approvedAuthorizationChanges": request.approve_authorization_changes,
                });
                insert_activity(
                    tx,
                    "plugin",
                    registration_id,
                    activity_kind,
                    &format!("Plugin reloaded: {manifest_id}"),
                    Some(&payload),
                    &ts,
                )
                .map_err(RegistrationError::storage)?;
                final_generation = generation;
                final_kv_version = new_kv_version;
                final_authorization_revision = authorization_revision;
                reloaded = true;
                Ok(())
            });
            if let Err(error) = result {
                if let Some(kv_error) = captured_kv {
                    return Err(PluginError::from_kv(kv_error));
                }
                return Err(match captured {
                    Some(error) => error,
                    None => PluginError::from_registration(error),
                });
            }
        }

        let themes = self.package_detail(registration_id)?.themes;
        let warnings = themes
            .iter()
            .flat_map(|theme| {
                theme
                    .diagnostics
                    .warnings
                    .iter()
                    .map(move |warning| format!("{}: {warning}", theme.id))
            })
            .collect();
        Ok(PluginReloadOutcome {
            registration_id: registration_id.to_string(),
            manifest_id,
            version: Some(version),
            package_generation: final_generation,
            kv_version: final_kv_version,
            authorization_revision: final_authorization_revision,
            authorization_diff: diff,
            permissions: new_permissions,
            enabled_slots: new_enabled,
            authorized_targets: new_targets,
            kv_migration,
            removed_service_bindings: removed_bindings,
            warnings,
            reloaded,
        })
    }
}

enum FailureUpdate {
    KeepStatus,
    UnavailableOnly,
    UnavailableAndUntrusted,
}

fn protocol_major(raw: &str) -> u32 {
    raw.split('.')
        .next()
        .and_then(|part| part.parse::<u32>().ok())
        .unwrap_or(0)
}

fn prefixed_kind(kind: ScriptKind) -> &'static str {
    match kind {
        ScriptKind::Task => "task",
        ScriptKind::Service => "service",
        ScriptKind::Plugin => "plugin",
    }
}

// ---------------------------------------------------------------------------
// Service bindings + degraded dependency states
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceDependencyState {
    Unbound,
    Incompatible,
    Unavailable,
    Stopped,
    Starting,
    RunningNotReady,
    Ready,
    WaitingRestart,
    Stopping,
    StartFailed,
    Crashed,
    RestartFailed,
}

fn service_state_wire(state: ServiceState) -> ServiceDependencyState {
    match state {
        ServiceState::Stopped => ServiceDependencyState::Stopped,
        ServiceState::Starting => ServiceDependencyState::Starting,
        ServiceState::Ready => ServiceDependencyState::Ready,
        ServiceState::RunningNotReady => ServiceDependencyState::RunningNotReady,
        ServiceState::StartFailed => ServiceDependencyState::StartFailed,
        ServiceState::Crashed => ServiceDependencyState::Crashed,
        ServiceState::WaitingRestart => ServiceDependencyState::WaitingRestart,
        ServiceState::Stopping => ServiceDependencyState::Stopping,
        ServiceState::RestartFailed => ServiceDependencyState::RestartFailed,
    }
}

fn service_state_from_wire(raw: &str) -> ServiceDependencyState {
    match raw {
        "starting" => ServiceDependencyState::Starting,
        "ready" => ServiceDependencyState::Ready,
        "running_not_ready" => ServiceDependencyState::RunningNotReady,
        "start_failed" => ServiceDependencyState::StartFailed,
        "crashed" => ServiceDependencyState::Crashed,
        "waiting_restart" => ServiceDependencyState::WaitingRestart,
        "stopping" => ServiceDependencyState::Stopping,
        "restart_failed" => ServiceDependencyState::RestartFailed,
        _ => ServiceDependencyState::Stopped,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceBindingView {
    pub id: Option<String>,
    pub plugin_registration_id: String,
    pub service_registration_id: Option<String>,
    pub service_manifest_id: String,
    pub declared_fingerprint: Option<String>,
    pub min_version: Option<String>,
    pub max_version_exclusive: Option<String>,
    pub state: ServiceDependencyState,
    pub service_version: Option<String>,
    pub session_id: Option<String>,
    pub url: Option<String>,
    pub shared: bool,
    pub other_plugin_registration_ids: Vec<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BoundServiceAction {
    Start,
    Stop,
    Restart,
}

fn parse_strict_version(raw: &str) -> Option<(u64, u64, u64)> {
    let mut parts = raw.split('.');
    let mut out = [0u64; 3];
    for slot in &mut out {
        let part = parts.next()?;
        if part.is_empty()
            || !part.bytes().all(|b| b.is_ascii_digit())
            || (part.len() > 1 && part.starts_with('0'))
        {
            return None;
        }
        *slot = part.parse().ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some((out[0], out[1], out[2]))
}

fn version_matches_bounds(
    version: &str,
    min_version: Option<&str>,
    max_version_exclusive: Option<&str>,
) -> bool {
    if min_version.is_none() && max_version_exclusive.is_none() {
        return true;
    }
    let Some(parsed) = parse_strict_version(version) else {
        return false;
    };
    if let Some(min) = min_version {
        let Some(min) = parse_strict_version(min) else {
            return false;
        };
        if parsed < min {
            return false;
        }
    }
    if let Some(max) = max_version_exclusive {
        let Some(max) = parse_strict_version(max) else {
            return false;
        };
        if parsed >= max {
            return false;
        }
    }
    true
}

#[derive(Debug, Clone)]
struct ServiceTargetRow {
    id: String,
    manifest_id: String,
    version: Option<String>,
    path: String,
    kind: String,
    removed_at: Option<String>,
}

fn load_service_target(db: &Database, service_id: &str) -> Result<Option<ServiceTargetRow>, PluginError> {
    let rows = db
        .read_json(
            "SELECT id, manifest_id, version, path, kind, removed_at
             FROM registered_scripts WHERE id = ?1",
            &[&service_id],
        )
        .map_err(PluginError::storage)?;
    Ok(rows.first().map(|row| ServiceTargetRow {
        id: row_text(row, "id"),
        manifest_id: row_text(row, "manifest_id"),
        version: row_opt_text(row, "version"),
        path: row_text(row, "path"),
        kind: row_text(row, "kind"),
        removed_at: row_opt_text(row, "removed_at"),
    }))
}

#[derive(Debug, Clone)]
struct BindingRecord {
    id: String,
    service_registration_id: String,
    service_manifest_id: String,
    declared_fingerprint: Option<String>,
    min_version: Option<String>,
    max_version_exclusive: Option<String>,
    created_at: Option<String>,
    updated_at: Option<String>,
}

fn load_binding_for_manifest(
    db: &Database,
    plugin_registration_id: &str,
    service_manifest_id: &str,
) -> Result<Option<BindingRecord>, PluginError> {
    let rows = db
        .read_json(
            "SELECT id, service_registration_id, service_manifest_id, declared_fingerprint,
                    min_version, max_version_exclusive, created_at, updated_at
             FROM service_bindings
             WHERE plugin_registration_id = ?1 AND service_manifest_id = ?2
             ORDER BY updated_at DESC, id DESC LIMIT 1",
            &[&plugin_registration_id, &service_manifest_id],
        )
        .map_err(PluginError::storage)?;
    Ok(rows.first().map(|row| BindingRecord {
        id: row_text(row, "id"),
        service_registration_id: row_text(row, "service_registration_id"),
        service_manifest_id: row_text(row, "service_manifest_id"),
        declared_fingerprint: row_opt_text(row, "declared_fingerprint"),
        min_version: row_opt_text(row, "min_version"),
        max_version_exclusive: row_opt_text(row, "max_version_exclusive"),
        created_at: row_opt_text(row, "created_at"),
        updated_at: row_opt_text(row, "updated_at"),
    }))
}

fn binding_shared_info(
    db: &Database,
    service_registration_id: &str,
    plugin_registration_id: &str,
) -> Result<(bool, Vec<String>), PluginError> {
    let rows = db
        .read_json(
            "SELECT plugin_registration_id FROM service_bindings
             WHERE service_registration_id = ?1
             ORDER BY plugin_registration_id",
            &[&service_registration_id],
        )
        .map_err(PluginError::storage)?;
    let mut all: Vec<String> = rows
        .iter()
        .map(|row| row_text(row, "plugin_registration_id"))
        .collect();
    all.sort();
    all.dedup();
    let shared = all.len() > 1 || all.iter().any(|id| id != plugin_registration_id) && all.len() > 1;
    let others: Vec<String> = all
        .into_iter()
        .filter(|id| id != plugin_registration_id)
        .collect();
    let shared = shared || !others.is_empty();
    Ok((shared, others))
}

impl<'a> PluginHostService<'a> {
    pub fn list_service_dependencies(
        &self,
        plugin_registration_id: &str,
        services: Option<&crate::application::service_service::ServiceService>,
    ) -> Result<Vec<ServiceBindingView>, PluginError> {
        let row = require_live_row(self.db, plugin_registration_id)?;
        let manifest = row.manifest()?;
        let mut views = Vec::new();
        for dep in &manifest.service_dependencies {
            views.push(self.service_dependency_view(
                plugin_registration_id,
                &dep.manifest_id,
                services,
            )?);
        }
        Ok(views)
    }

    pub fn service_dependency_view(
        &self,
        plugin_registration_id: &str,
        service_manifest_id: &str,
        services: Option<&crate::application::service_service::ServiceService>,
    ) -> Result<ServiceBindingView, PluginError> {
        let row = require_live_row(self.db, plugin_registration_id)?;
        let manifest = row.manifest()?;
        let Some(dep) = manifest
            .service_dependencies
            .iter()
            .find(|dep| dep.manifest_id == service_manifest_id)
        else {
            return Err(PluginError::new(
                PluginErrorCode::ServiceDependencyNotDeclared,
                format!("service dependency `{service_manifest_id}` is not declared by this plugin"),
            ));
        };
        let Some(binding) =
            load_binding_for_manifest(self.db, plugin_registration_id, service_manifest_id)?
        else {
            return Ok(ServiceBindingView {
                id: None,
                plugin_registration_id: plugin_registration_id.to_string(),
                service_registration_id: None,
                service_manifest_id: service_manifest_id.to_string(),
                declared_fingerprint: Some(service_dependency_fingerprint(
                    service_manifest_id,
                    dep.min_version.as_deref(),
                    dep.max_version_exclusive.as_deref(),
                )),
                min_version: dep.min_version.clone(),
                max_version_exclusive: dep.max_version_exclusive.clone(),
                state: ServiceDependencyState::Unbound,
                service_version: None,
                session_id: None,
                url: None,
                shared: false,
                other_plugin_registration_ids: Vec::new(),
                created_at: None,
                updated_at: None,
            });
        };
        let (shared, others) =
            binding_shared_info(self.db, &binding.service_registration_id, plugin_registration_id)?;
        let mut view = ServiceBindingView {
            id: Some(binding.id.clone()),
            plugin_registration_id: plugin_registration_id.to_string(),
            service_registration_id: Some(binding.service_registration_id.clone()),
            service_manifest_id: service_manifest_id.to_string(),
            declared_fingerprint: binding.declared_fingerprint.clone(),
            min_version: binding.min_version.clone(),
            max_version_exclusive: binding.max_version_exclusive.clone(),
            state: ServiceDependencyState::Unbound,
            service_version: None,
            session_id: None,
            url: None,
            shared,
            other_plugin_registration_ids: others,
            created_at: binding.created_at.clone(),
            updated_at: binding.updated_at.clone(),
        };
        let target = match load_service_target(self.db, &binding.service_registration_id)? {
            Some(target) if target.removed_at.is_none() && target.kind == "service" => target,
            _ => {
                view.state = ServiceDependencyState::Unavailable;
                return Ok(view);
            }
        };
        view.service_version = target.version.clone();
        let compatible = target.version.as_deref().is_some_and(|version| {
            version_matches_bounds(
                version,
                dep.min_version.as_deref(),
                dep.max_version_exclusive.as_deref(),
            )
        });
        if !compatible {
            view.state = ServiceDependencyState::Incompatible;
            return Ok(view);
        }
        let snapshot: Option<ServiceSnapshot> = services
            .and_then(|services| services.snapshot(&binding.service_registration_id).ok().flatten());
        if let Some(snapshot) = snapshot {
            view.state = service_state_wire(snapshot.state);
            view.session_id = snapshot.session_id.clone();
            if snapshot.state == ServiceState::Ready {
                if let Some(ready) = &snapshot.ready {
                    view.url = Some(ready.url.clone());
                }
            }
            return Ok(view);
        }
        // No live supervisor in this process: project the latest persisted
        // session state (a never-started service is simply stopped).
        let rows = self
            .db
            .read_json(
                "SELECT s.id AS session_id, s.state AS state
                 FROM service_sessions s
                 JOIN service_definitions d ON d.id = s.service_id
                 WHERE d.registration_id = ?1
                 ORDER BY s.started_at DESC, s.created_at DESC, s.id DESC LIMIT 1",
                &[&binding.service_registration_id],
            )
            .map_err(PluginError::storage)?;
        if let Some(row) = rows.first() {
            view.state = service_state_from_wire(&row_text(row, "state"));
            view.session_id = Some(row_text(row, "session_id"));
        } else {
            view.state = ServiceDependencyState::Stopped;
        }
        Ok(view)
    }

    pub fn bind_service(
        &self,
        plugin_registration_id: &str,
        service_registration_id: &str,
    ) -> Result<ServiceBindingView, PluginError> {
        let row = require_live_row(self.db, plugin_registration_id)?;
        let manifest = row.manifest()?;
        if !row.permissions(&manifest).iter().any(|p| p == "capabilities") {
            return Err(PluginError::new(
                PluginErrorCode::PermissionRequired,
                "binding a service requires the `capabilities` permission",
            ));
        }
        let target = load_service_target(self.db, service_registration_id)?.ok_or_else(|| {
            PluginError::new(
                PluginErrorCode::ServiceUnavailable,
                format!("service registration `{service_registration_id}` was not found"),
            )
        })?;
        if target.removed_at.is_some() || target.kind != "service" {
            return Err(PluginError::new(
                PluginErrorCode::ServiceUnavailable,
                "target registration is not a live service",
            ));
        }
        let Some(dep) = manifest
            .service_dependencies
            .iter()
            .find(|dep| dep.manifest_id == target.manifest_id)
        else {
            return Err(PluginError::new(
                PluginErrorCode::ServiceDependencyNotDeclared,
                format!(
                    "service `{}` is not declared in serviceDependencies",
                    target.manifest_id
                ),
            ));
        };
        let compatible = target.version.as_deref().is_some_and(|version| {
            version_matches_bounds(
                version,
                dep.min_version.as_deref(),
                dep.max_version_exclusive.as_deref(),
            )
        });
        if !compatible {
            return Err(PluginError::new(
                PluginErrorCode::ServiceVersionIncompatible,
                format!(
                    "service version `{}` does not satisfy the declared dependency bounds",
                    target.version.as_deref().unwrap_or("<none>")
                ),
            ));
        }
        let fingerprint = service_dependency_fingerprint(
            &dep.manifest_id,
            dep.min_version.as_deref(),
            dep.max_version_exclusive.as_deref(),
        );
        let plugin = RegistrationService::new(self.db);
        let mut captured: Option<PluginError> = None;
        let result = plugin.write_txn(|tx| {
            let current = match load_row_conn(tx, plugin_registration_id) {
                Ok(Some(row)) if row.removed_at.is_none() => row,
                _ => {
                    let error = PluginError::new(
                        PluginErrorCode::RegistrationNotFound,
                        format!("plugin registration `{plugin_registration_id}` was not found"),
                    );
                    captured = Some(error.clone());
                    return Err(RegistrationError::new(
                        RegistrationErrorCode::RegistrationNotFound,
                        error.message,
                    ));
                }
            };
            let ts = now_rfc3339();
            tx.execute(
                "DELETE FROM service_bindings
                 WHERE plugin_registration_id = ?1 AND service_manifest_id = ?2",
                params![plugin_registration_id, target.manifest_id],
            )
            .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
            tx.execute(
                "INSERT INTO service_bindings
                     (id, plugin_registration_id, service_registration_id, service_manifest_id,
                      declared_fingerprint, min_version, max_version_exclusive,
                      created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
                params![
                    Uuid::now_v7().to_string(),
                    plugin_registration_id,
                    service_registration_id,
                    target.manifest_id,
                    fingerprint,
                    dep.min_version,
                    dep.max_version_exclusive,
                    ts
                ],
            )
            .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
            insert_activity(
                tx,
                "plugin",
                plugin_registration_id,
                "plugin_service_bound",
                &format!("Plugin bound to service `{}`", target.manifest_id),
                Some(&json!({
                    "serviceRegistrationId": service_registration_id,
                    "serviceManifestId": target.manifest_id,
                    "previousBinding": current.authorization_revision,
                })),
                &ts,
            )
            .map_err(RegistrationError::storage)?;
            Ok(())
        });
        match result {
            Ok(()) => {}
            Err(error) => {
                return Err(match captured {
                    Some(error) => error,
                    None => PluginError::from_registration(error),
                })
            }
        }
        self.service_dependency_view(plugin_registration_id, &target.manifest_id, None)
    }

    pub fn unbind_service(
        &self,
        plugin_registration_id: &str,
        service_registration_id: &str,
    ) -> Result<(), PluginError> {
        let _ = require_live_row(self.db, plugin_registration_id)?;
        let plugin = RegistrationService::new(self.db);
        let mut captured: Option<PluginError> = None;
        let result = plugin.write_txn(|tx| {
            let deleted = tx
                .execute(
                    "DELETE FROM service_bindings
                     WHERE plugin_registration_id = ?1 AND service_registration_id = ?2",
                    params![plugin_registration_id, service_registration_id],
                )
                .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
            if deleted == 0 {
                let error = PluginError::new(
                    PluginErrorCode::ServiceBindingNotFound,
                    "service binding was not found",
                );
                captured = Some(error.clone());
                return Err(RegistrationError::new(
                    RegistrationErrorCode::RegistrationNotFound,
                    error.message,
                ));
            }
            let ts = now_rfc3339();
            insert_activity(
                tx,
                "plugin",
                plugin_registration_id,
                "plugin_service_unbound",
                "Plugin service binding removed",
                Some(&json!({"serviceRegistrationId": service_registration_id})),
                &ts,
            )
            .map_err(RegistrationError::storage)?;
            Ok(())
        });
        match result {
            Ok(()) => Ok(()),
            Err(error) => Err(match captured {
                Some(error) => error,
                None => PluginError::from_registration(error),
            }),
        }
    }

    pub fn control_bound_service(
        &self,
        services: &crate::application::service_service::ServiceService,
        plugin_registration_id: &str,
        service_registration_id: &str,
        action: BoundServiceAction,
        confirmed: bool,
    ) -> Result<ServiceSnapshot, PluginError> {
        let row = require_live_row(self.db, plugin_registration_id)?;
        let manifest = row.manifest()?;
        let target = load_service_target(self.db, service_registration_id)?.ok_or_else(|| {
            PluginError::new(
                PluginErrorCode::ServiceUnavailable,
                "service registration was not found",
            )
        })?;
        if target.removed_at.is_some() || target.kind != "service" {
            return Err(PluginError::new(
                PluginErrorCode::ServiceUnavailable,
                "target registration is not a live service",
            ));
        }
        let Some(dep) = manifest
            .service_dependencies
            .iter()
            .find(|dep| dep.manifest_id == target.manifest_id)
        else {
            return Err(PluginError::new(
                PluginErrorCode::ServiceDependencyNotDeclared,
                "service is not declared by this plugin",
            ));
        };
        let Some(binding) =
            load_binding_for_manifest(self.db, plugin_registration_id, &target.manifest_id)?
        else {
            return Err(PluginError::new(
                PluginErrorCode::ServiceBindingNotFound,
                "plugin is not bound to this service",
            ));
        };
        if binding.service_registration_id != service_registration_id {
            return Err(PluginError::new(
                PluginErrorCode::ServiceBindingNotFound,
                "plugin is bound to a different service registration UUID",
            ));
        }
        let compatible = target.version.as_deref().is_some_and(|version| {
            version_matches_bounds(
                version,
                dep.min_version.as_deref(),
                dep.max_version_exclusive.as_deref(),
            )
        });
        if !compatible {
            return Err(PluginError::new(
                PluginErrorCode::ServiceVersionIncompatible,
                "bound service version is incompatible; control is disabled",
            ));
        }
        let acl_rows = self
            .db
            .read_json(
                "SELECT can_read, can_trigger, can_stop FROM caller_script_permissions
                 WHERE principal_type = 'plugin' AND principal_id = ?1
                   AND registration_id = ?2",
                &[&plugin_registration_id, &service_registration_id],
            )
            .map_err(PluginError::storage)?;
        let (can_trigger, can_stop) = acl_rows.first().map_or((false, false), |row| {
            (
                row_flag(row, "can_trigger"),
                row_flag(row, "can_stop"),
            )
        });
        let permitted = match action {
            BoundServiceAction::Start => can_trigger,
            BoundServiceAction::Stop => can_stop,
            BoundServiceAction::Restart => can_trigger && can_stop,
        };
        if !permitted {
            return Err(PluginError::new(
                PluginErrorCode::PermissionDenied,
                "plugin lacks the required ACL grant for this service control action",
            ));
        }
        if matches!(action, BoundServiceAction::Stop | BoundServiceAction::Restart) {
            let (shared, others) =
                binding_shared_info(self.db, service_registration_id, plugin_registration_id)?;
            if shared && !confirmed {
                return Err(PluginError::new(
                    PluginErrorCode::SharedServiceConfirmationRequired,
                    "stopping/restarting a shared service requires host confirmation",
                )
                .with_detail(json!({"otherPluginRegistrationIds": others})));
            }
        }
        let trigger = ServiceTrigger::Plugin {
            plugin_id: plugin_registration_id.to_string(),
            plugin_name: row.name.clone(),
        };
        let result = match action {
            BoundServiceAction::Start => services.start(service_registration_id, trigger),
            BoundServiceAction::Stop => services.stop(service_registration_id),
            BoundServiceAction::Restart => services.restart(service_registration_id),
        };
        result.map_err(plugin_error_from_service_error)
    }
}

fn plugin_error_from_service_error(error: ServiceError) -> PluginError {
    let code = match error.code {
        ServiceErrorCode::InvalidArgument => PluginErrorCode::InvalidArgument,
        ServiceErrorCode::TargetNotFound => PluginErrorCode::ServiceUnavailable,
        ServiceErrorCode::TargetUnavailable => PluginErrorCode::ServiceUnavailable,
        ServiceErrorCode::Conflict | ServiceErrorCode::RestartAcceptedPendingConfirmation => {
            PluginErrorCode::Conflict
        }
        ServiceErrorCode::Storage => PluginErrorCode::Storage,
        ServiceErrorCode::Internal => PluginErrorCode::Unavailable,
    };
    PluginError::new(code, error.message)
}

// ---------------------------------------------------------------------------
// Theme catalog + contribution resolution
// ---------------------------------------------------------------------------

impl<'a> PluginHostService<'a> {
    pub fn theme_catalog(&self) -> Result<PluginThemeCatalog, PluginError> {
        let mut themes = Vec::new();
        let mut warnings = Vec::new();
        for (id, name, appearance) in [
            ("cyberpunk-2077", "Cyberpunk 2077", "dark"),
            ("notion-linear", "Notion / Linear", "light"),
        ] {
            let tokens = builtin_tokens(id).unwrap_or_default();
            let contrast = builtin_diagnostics(id, &tokens, &mut warnings);
            themes.push(ThemeCatalogEntry {
                id: id.to_string(),
                name: name.to_string(),
                appearance: appearance.to_string(),
                extends: None,
                source: "builtin".to_string(),
                plugin_registration_id: None,
                plugin_manifest_id: None,
                tokens,
                warnings: Vec::new(),
                contrast,
            });
        }
        let rows = self
            .db
            .read_json(
                "SELECT id, path, manifest_id, name, manifest_json, contributions_json,
                        enabled_slots_json, permissions_json
                 FROM registered_scripts
                 WHERE removed_at IS NULL AND kind = 'plugin'
                   AND contributions_json IS NOT NULL
                 ORDER BY name COLLATE NOCASE, id",
                &[],
            )
            .map_err(PluginError::storage)?;
        for row in rows {
            let registration_id = row_text(&row, "id");
            let package_path = PathBuf::from(row_text(&row, "path"));
            let manifest_id = row_text(&row, "manifest_id");
            let contributions: ContributionsView = row
                .get("contributions_json")
                .and_then(Value::as_str)
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_default();
            let enabled: EnabledSlots = row
                .get("enabled_slots_json")
                .and_then(Value::as_str)
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_default();
            let _permissions: Vec<String> = row
                .get("permissions_json")
                .and_then(Value::as_str)
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_default();
            for spec in &contributions.themes {
                let global_id = format!("plugin:{manifest_id}:{}", spec.id);
                if !enabled.is_enabled(PluginSlotKind::Themes, &spec.id) {
                    warnings.push(format!("theme `{global_id}` is disabled"));
                    continue;
                }
                let spec_view = ThemeSpecView {
                    id: spec.id.clone(),
                    name: spec.name.clone(),
                    appearance: spec.appearance.clone(),
                    extends: spec.extends.clone(),
                    file: spec.file.clone(),
                };
                let parsed = resolve_theme_path(&package_path, &spec.file).and_then(|path| {
                    let text = fs::read_to_string(&path)
                        .map_err(|error| format!("cannot read theme `{}`: {error}", spec.id))?;
                    let value: Value = serde_json::from_str(&text)
                        .map_err(|error| format!("theme `{}` is not strict JSON: {error}", spec.id))?;
                    parse_theme_document(&spec_view, &value)
                });
                match parsed {
                    Ok(validated) => {
                        themes.push(ThemeCatalogEntry {
                            id: global_id,
                            name: spec.name.clone(),
                            appearance: spec.appearance.clone(),
                            extends: Some(spec.extends.clone()),
                            source: "plugin".to_string(),
                            plugin_registration_id: Some(registration_id.clone()),
                            plugin_manifest_id: Some(manifest_id.clone()),
                            tokens: resolve_theme_tokens(&spec_view, &validated.colors),
                            warnings: validated.diagnostics.warnings,
                            contrast: validated.diagnostics.contrast,
                        });
                    }
                    Err(message) => {
                        warnings.push(format!("theme `{global_id}` unavailable: {message}"));
                    }
                }
            }
        }
        Ok(PluginThemeCatalog { themes, warnings })
    }

    pub fn contributions_for_target(
        &self,
        target_registration_id: &str,
    ) -> Result<PluginContributionsForTarget, PluginError> {
        let target = require_live_row(self.db, target_registration_id)?;
        let target_manifest_id = target.manifest_id.clone();
        let target_kind = target.kind.clone();
        let rows = self
            .db
            .read_json(
                "SELECT id, manifest_id, name, kind, manifest_json, contributions_json,
                        permissions_json, enabled_slots_json, authorized_targets_json
                 FROM registered_scripts
                 WHERE removed_at IS NULL AND available = 1
                   AND contributions_json IS NOT NULL
                 ORDER BY name COLLATE NOCASE, id",
                &[],
            )
            .map_err(PluginError::storage)?;
        let mut result = PluginContributionsForTarget::default();
        for row in rows {
            let registration_id = row_text(&row, "id");
            let manifest_id = row_text(&row, "manifest_id");
            let plugin_name = row_text(&row, "name");
            let source_kind = row_text(&row, "kind");
            let contributions: ContributionsView = row
                .get("contributions_json")
                .and_then(Value::as_str)
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_default();
            let enabled: EnabledSlots = row
                .get("enabled_slots_json")
                .and_then(Value::as_str)
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_default();
            let authorized: Vec<AuthorizedTarget> = row
                .get("authorized_targets_json")
                .and_then(Value::as_str)
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_default();
            let same_registration = registration_id == target_registration_id;
            for slot in &contributions.detail_tabs {
                if !enabled.is_enabled(PluginSlotKind::DetailTabs, &slot.id) {
                    continue;
                }
                let allowed = if same_registration {
                    // A task/service's own detail tabs attach to itself.
                    source_kind != "plugin" || slot.target.is_none()
                } else if source_kind == "plugin" {
                    slot.target.as_ref().is_some_and(|declared| {
                        declared.matches(&target_manifest_id, &target_kind)
                            && authorized
                                .iter()
                                .find(|target| target.slot_id == slot.id)
                                .is_some_and(|approved| {
                                    approved.matches(&target_manifest_id, &target_kind)
                                })
                    })
                } else {
                    false
                };
                if !allowed {
                    continue;
                }
                result.tabs.push(PluginContributionTab {
                    plugin_registration_id: registration_id.clone(),
                    plugin_manifest_id: manifest_id.clone(),
                    plugin_name: plugin_name.clone(),
                    slot_id: slot.id.clone(),
                    title: slot.title.clone().unwrap_or_else(|| slot.id.clone()),
                    renderer: slot.renderer.clone(),
                    source: slot.source.clone(),
                    entry: slot.entry.clone(),
                    action_id: slot.action_id.clone(),
                    target_manifest_id: target_manifest_id.clone(),
                    target_kind: target_kind.clone(),
                });
            }
            for slot in &contributions.detail_actions {
                if !enabled.is_enabled(PluginSlotKind::DetailActions, &slot.id) {
                    continue;
                }
                let allowed = if same_registration {
                    source_kind != "plugin" || slot.target.is_none()
                } else if source_kind == "plugin" {
                    slot.target.as_ref().is_some_and(|declared| {
                        declared.matches(&target_manifest_id, &target_kind)
                            && authorized
                                .iter()
                                .find(|target| target.slot_id == slot.id)
                                .is_some_and(|approved| {
                                    approved.matches(&target_manifest_id, &target_kind)
                                })
                    })
                } else {
                    false
                };
                if !allowed {
                    continue;
                }
                result.actions.push(PluginContributionAction {
                    plugin_registration_id: registration_id.clone(),
                    plugin_manifest_id: manifest_id.clone(),
                    plugin_name: plugin_name.clone(),
                    slot_id: slot.id.clone(),
                    label: slot.label.clone().unwrap_or_else(|| slot.id.clone()),
                    kind: slot.kind.clone(),
                    action_id: slot.action_id.clone(),
                    view_id: slot.view_id.clone(),
                });
            }
        }
        Ok(result)
    }
}

fn builtin_diagnostics(
    base: &str,
    tokens: &BTreeMap<String, String>,
    warnings: &mut Vec<String>,
) -> Vec<ThemeContrastCheck> {
    let pairs = [
        ("--text-primary", "--bg-canvas"),
        ("--text-primary", "--bg-surface"),
        ("--accent-foreground", "--accent-primary"),
        ("--log-stdout", "--bg-log"),
    ];
    let mut checks = Vec::new();
    for (fg_var, bg_var) in pairs {
        let (Some(fg), Some(bg)) = (tokens.get(fg_var), tokens.get(bg_var)) else {
            continue;
        };
        if let Some(ratio) = contrast_ratio(fg, bg) {
            let passes = ratio >= 4.5;
            if !passes {
                warnings.push(format!(
                    "built-in theme {base} contrast {fg_var}/{bg_var} is {ratio:.2}:1"
                ));
            }
            checks.push(ThemeContrastCheck {
                foreground: fg_var.to_string(),
                background: bg_var.to_string(),
                ratio: format!("{ratio:.2}"),
                passes_aa: passes,
            });
        }
    }
    checks
}

// ---------------------------------------------------------------------------
// Plugin action runs (supervised via ProcessSupervisor)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginActionState {
    Running,
    Succeeded,
    Failed,
    TimedOut,
    Cancelled,
    Interrupted,
}

impl PluginActionState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }

    fn from_wire(raw: &str) -> Self {
        match raw {
            "succeeded" => Self::Succeeded,
            "failed" => Self::Failed,
            "timed_out" => Self::TimedOut,
            "cancelled" => Self::Cancelled,
            "interrupted" => Self::Interrupted,
            _ => Self::Running,
        }
    }

    fn is_terminal(self) -> bool {
        !matches!(self, Self::Running)
    }
}

/// Terminal action status carried by `pm-plugin-action` events.
fn terminal_event_status(state: PluginActionState) -> Option<&'static str> {
    match state {
        PluginActionState::Succeeded => Some("succeeded"),
        PluginActionState::Failed => Some("failed"),
        PluginActionState::Cancelled => Some("cancelled"),
        PluginActionState::TimedOut => Some("timeout"),
        PluginActionState::Running | PluginActionState::Interrupted => None,
    }
}

/// Payload of the `pm-plugin-action` event: emitted once after a plugin
/// action run reaches a terminal state (succeeded / failed / cancelled /
/// timeout).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginActionTerminalEvent {
    pub registration_id: String,
    pub run_id: String,
    pub status: String,
    pub exit_code: Option<i64>,
    pub error_message: Option<String>,
    pub finished_at: String,
}

/// Optional sink receiving terminal plugin-action events (injected by the
/// composition root; `None` keeps headless/test operation unchanged).
pub type PluginActionEventSink = Arc<dyn Fn(PluginActionTerminalEvent) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PluginActionResultSummary {
    pub run_id: String,
    pub exit_code: Option<i64>,
    pub timed_out: bool,
    pub cancelled: bool,
    pub results: Vec<Value>,
    pub ui_blocks: Vec<Value>,
    pub artifacts: Vec<Value>,
    pub links: Vec<Value>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginActionRunView {
    pub id: String,
    pub registration_id: String,
    pub action_id: String,
    pub slot: String,
    pub target_registration_id: Option<String>,
    pub payload_keys: Vec<String>,
    pub package_generation: i64,
    pub state: PluginActionState,
    pub exit_code: Option<i64>,
    pub timed_out: bool,
    pub cancelled: bool,
    pub result: Option<Value>,
    pub log_path: Option<String>,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub duration_ms: Option<i64>,
}

fn parse_payload_keys(raw: Option<&str>) -> Vec<String> {
    raw.and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
        .unwrap_or_default()
}

fn view_from_read_row(row: &ReadRow) -> PluginActionRunView {
    let result = row_opt_text(row, "result")
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .filter(|value| !value.is_null());
    PluginActionRunView {
        id: row_text(row, "id"),
        registration_id: row_text(row, "registration_id"),
        action_id: row_text(row, "action_id"),
        slot: row_text(row, "slot"),
        target_registration_id: row_opt_text(row, "target_registration_id"),
        payload_keys: parse_payload_keys(row_opt_text(row, "payload_summary_json").as_deref()),
        package_generation: row_i64(row, "package_generation"),
        state: PluginActionState::from_wire(&row_text(row, "state")),
        exit_code: row_opt_i64(row, "exit_code"),
        timed_out: row_flag(row, "timed_out"),
        cancelled: row_flag(row, "cancelled"),
        result,
        log_path: row_opt_text(row, "log_path"),
        started_at: row_text(row, "started_at"),
        finished_at: row_opt_text(row, "finished_at"),
        duration_ms: row_opt_i64(row, "duration_ms"),
    }
}

const RUN_COLUMNS: &str = "id, registration_id, action_id, slot, target_registration_id,
    payload_summary_json, package_generation, state, exit_code, timed_out, cancelled,
    result_json, log_path, started_at, finished_at, duration_ms";

fn load_run_view(db: &Database, run_id: &str) -> Result<Option<PluginActionRunView>, PluginError> {
    let sql = format!(
        "SELECT {RUN_COLUMNS}, result_json AS result FROM plugin_action_runs WHERE id = ?1"
    );
    let rows = db
        .read_json(&sql, &[&run_id])
        .map_err(PluginError::storage)?;
    Ok(rows.first().map(view_from_read_row))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartPluginActionRequest {
    pub registration_id: String,
    pub action_id: String,
    pub slot: String,
    pub payload: Value,
    pub target_registration_id: Option<String>,
}

impl StartPluginActionRequest {
    pub fn new(
        registration_id: impl Into<String>,
        action_id: impl Into<String>,
        slot: impl Into<String>,
    ) -> Self {
        Self {
            registration_id: registration_id.into(),
            action_id: action_id.into(),
            slot: slot.into(),
            payload: Value::Object(Map::new()),
            target_registration_id: None,
        }
    }

    pub fn with_payload(mut self, payload: Value) -> Self {
        self.payload = payload;
        self
    }

    pub fn with_target_registration_id(mut self, target: Option<String>) -> Self {
        self.target_registration_id = target;
        self
    }
}

#[derive(Debug, Clone)]
pub struct PluginActionJob {
    pub run_id: String,
    pub registration_id: String,
    pub package_dir: PathBuf,
    pub run_dir: PathBuf,
    pub cancel_file: PathBuf,
    pub log_file: PathBuf,
    pub manifest: Manifest,
    pub negotiated: crate::protocol::manifest_loader::Negotiated,
    pub resolved_executable: crate::protocol::path_resolver::ResolvedExecutable,
    pub args: Vec<String>,
    pub working_dir: PathBuf,
    pub environment: BTreeMap<String, String>,
    pub context_json: String,
    pub timeout_seconds: u64,
    pub stop_grace_seconds: u64,
    pub context: Arc<crate::application::task_service::RunContextFile>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PluginActionOutcome {
    pub exit_code: Option<i64>,
    pub timed_out: bool,
    pub cancelled: bool,
    pub results: Vec<Value>,
    pub ui_blocks: Vec<Value>,
    pub artifacts: Vec<Value>,
    pub links: Vec<Value>,
    pub warnings: Vec<String>,
    pub failure_message: Option<String>,
}

impl PluginActionOutcome {
    pub fn exited(exit_code: i64) -> Self {
        Self {
            exit_code: Some(exit_code),
            timed_out: false,
            cancelled: false,
            results: Vec::new(),
            ui_blocks: Vec::new(),
            artifacts: Vec::new(),
            links: Vec::new(),
            warnings: Vec::new(),
            failure_message: None,
        }
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            exit_code: None,
            timed_out: false,
            cancelled: false,
            results: Vec::new(),
            ui_blocks: Vec::new(),
            artifacts: Vec::new(),
            links: Vec::new(),
            warnings: Vec::new(),
            failure_message: Some(message.into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginActionExecError {
    pub message: String,
}

impl PluginActionExecError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for PluginActionExecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PluginActionExecError {}

pub trait PluginActionExecutor: Send + Sync {
    fn execute(
        &self,
        job: PluginActionJob,
        control: Arc<PluginActionControl>,
    ) -> Result<PluginActionOutcome, PluginActionExecError>;
}

const CANCEL_NONE: u8 = 0;
const CANCEL_USER: u8 = 1;
const CANCEL_TIMEOUT: u8 = 2;
const CANCEL_SHUTDOWN: u8 = 3;
const CANCEL_RESTART: u8 = 4;

fn cancel_code(reason: CancelReason) -> u8 {
    match reason {
        CancelReason::User => CANCEL_USER,
        CancelReason::Timeout => CANCEL_TIMEOUT,
        CancelReason::Shutdown => CANCEL_SHUTDOWN,
        CancelReason::Restart => CANCEL_RESTART,
    }
}

fn code_cancel_reason(code: u8) -> Option<CancelReason> {
    match code {
        CANCEL_USER => Some(CancelReason::User),
        CANCEL_TIMEOUT => Some(CancelReason::Timeout),
        CANCEL_SHUTDOWN => Some(CancelReason::Shutdown),
        CANCEL_RESTART => Some(CancelReason::Restart),
        _ => None,
    }
}

#[derive(Debug)]
pub struct PluginActionControl {
    reason: AtomicU8,
    force_terminate: AtomicBool,
}

impl PluginActionControl {
    pub fn new() -> Self {
        Self {
            reason: AtomicU8::new(CANCEL_NONE),
            force_terminate: AtomicBool::new(false),
        }
    }

    /// First accepted cancel reason is locked (doc/03 §8.2).
    pub fn request_cancel(&self, reason: CancelReason) -> bool {
        self.reason
            .compare_exchange(
                CANCEL_NONE,
                cancel_code(reason),
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
    }

    pub fn cancel_reason(&self) -> Option<CancelReason> {
        code_cancel_reason(self.reason.load(Ordering::SeqCst))
    }

    pub fn is_cancelled(&self) -> bool {
        self.reason.load(Ordering::SeqCst) != CANCEL_NONE
    }

    pub fn request_force_terminate(&self) {
        self.force_terminate.store(true, Ordering::SeqCst);
    }

    pub fn force_terminate_requested(&self) -> bool {
        self.force_terminate.load(Ordering::SeqCst)
    }
}

impl Default for PluginActionControl {
    fn default() -> Self {
        Self::new()
    }
}

/// Production executor backed by the shared `ProcessSupervisor` and Job
/// Object. Output is parsed as PMSP 1.2 plugin events and summarized in the
/// bounded protocol result shape.
pub struct ProcessPluginActionExecutor;

impl PluginActionExecutor for ProcessPluginActionExecutor {
    fn execute(
        &self,
        job: PluginActionJob,
        control: Arc<PluginActionControl>,
    ) -> Result<PluginActionOutcome, PluginActionExecError> {
        let spec = match LaunchSpec::from_resolved(
            &job.resolved_executable,
            &job.args,
            &job.working_dir,
            &job.environment,
            Duration::from_secs(job.stop_grace_seconds),
        ) {
            Ok(spec) => spec,
            Err(error) => {
                return Ok(PluginActionOutcome::failed(format!(
                    "cannot prepare plugin action launch: {error}"
                )))
            }
        };
        let log = LogWriter::open(&job.log_file, LogQuota::default())
            .ok()
            .map(|writer| Arc::new(Mutex::new(writer)));
        let parser = EventParser::new(EventContext::new(
            job.negotiated.core,
            ScriptKind::Plugin,
        ));
        let collected = Arc::new(Mutex::new(CollectedActionEvents::default()));
        let collected_observer = collected.clone();
        let observer: process_supervisor::LineObserver = Arc::new(move |line: FramedLine| {
            let parsed = parser.parse_line(&line);
            let mut target = collected_observer
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for warning in &parsed.warnings {
                target.push_warning(format!("{:?}: {}", warning.code, warning.message));
            }
            match parsed.outcome {
                LineOutcome::Event(event) => match event.kind {
                    EventKind::Result(result) => {
                        target.push_result(json!({
                            "type": "result",
                            "title": result.title,
                            "items": result.items.iter().map(|item| json!({
                                "label": item.label,
                                "value": scalar_to_json(&item.value),
                            })).collect::<Vec<_>>(),
                            "message": result.message,
                        }));
                    }
                    EventKind::Link(link) => {
                        target.push_link(json!({
                            "type": "link",
                            "label": link.label,
                            "url": link.url,
                            "description": link.description,
                            "message": link.message,
                        }));
                    }
                    EventKind::Artifact(artifact) => {
                        target.push_artifact(json!({
                            "type": "artifact",
                            "kind": match artifact.kind {
                                ArtifactKind::File => "file",
                                ArtifactKind::Directory => "directory",
                            },
                            "label": artifact.label,
                            "path": artifact.path,
                            "description": artifact.description,
                            "message": artifact.message,
                        }));
                    }
                    EventKind::UiBlocks(blocks) => {
                        target.push_ui_blocks(json!({
                            "type": "ui.blocks",
                            "sectionId": blocks.section_id,
                            "mode": match blocks.mode {
                                crate::protocol::event_parser::UiBlocksMode::Append => "append",
                                crate::protocol::event_parser::UiBlocksMode::Replace => "replace",
                            },
                            "blocks": blocks.blocks.iter().map(|slot| match slot {
                                crate::protocol::event_parser::UiBlockSlot::Valid(value) => value.clone(),
                                crate::protocol::event_parser::UiBlockSlot::Placeholder(placeholder) => json!({
                                    "kind": placeholder.claimed_kind,
                                    "invalid": true,
                                    "code": format!("{:?}", placeholder.code),
                                    "detail": placeholder.detail,
                                }),
                            }).collect::<Vec<_>>(),
                        }));
                    }
                    EventKind::Notify(notify) => {
                        target.push_warning(format!("notify event ignored by host bridge: {}", notify.title));
                    }
                    _ => {}
                },
                LineOutcome::InvalidEvent(diagnostic) => {
                    target.push_warning(format!(
                        "invalid protocol event: {:?} {}",
                        diagnostic.code, diagnostic.detail
                    ));
                }
                LineOutcome::Log(_) => {}
            }
        });
        let mut process = match process_supervisor::spawn(spec, log, Some(observer)) {
            Ok(process) => process,
            Err(error) => {
                return Ok(PluginActionOutcome::failed(format!(
                    "cannot spawn plugin action process: {error}"
                )))
            }
        };
        let deadline = Instant::now() + Duration::from_secs(job.timeout_seconds);
        loop {
            if control.force_terminate_requested() {
                drop(process);
                return Ok(PluginActionOutcome {
                    exit_code: None,
                    timed_out: false,
                    cancelled: true,
                    failure_message: Some("forced shutdown deadline elapsed".to_string()),
                    ..PluginActionOutcome::exited(0)
                });
            }
            if let Some(reason) = control.cancel_reason() {
                let mut outcome = finalize_action_outcome(&collected);
                if reason == CancelReason::Timeout {
                    outcome.timed_out = true;
                } else {
                    outcome.cancelled = true;
                }
                if let Err(error) = process.request_cancel(reason) {
                    drop(process);
                    outcome.failure_message = Some(format!(
                        "cannot request cooperative cancel ({reason}): {error}"
                    ));
                    return Ok(outcome);
                }
                match process.wait() {
                    Ok(process_outcome) => {
                        outcome.exit_code = Some(process_outcome.exit_code as i64);
                    }
                    Err(error) => {
                        outcome.failure_message = Some(error.to_string());
                    }
                }
                return Ok(outcome);
            }
            if Instant::now() >= deadline {
                let mut outcome = finalize_action_outcome(&collected);
                outcome.timed_out = true;
                control.request_cancel(CancelReason::Timeout);
                if let Err(error) = process.request_cancel(CancelReason::Timeout) {
                    drop(process);
                    outcome.failure_message = Some(format!(
                        "cannot request cooperative timeout cancel: {error}"
                    ));
                    return Ok(outcome);
                }
                match process.wait() {
                    Ok(process_outcome) => {
                        outcome.exit_code = Some(process_outcome.exit_code as i64);
                    }
                    Err(error) => {
                        outcome.failure_message = Some(error.to_string());
                    }
                }
                return Ok(outcome);
            }
            match process.wait_for_exit(Duration::from_millis(25)) {
                Ok(Some(_)) => {
                    let mut outcome = finalize_action_outcome(&collected);
                    match process.wait() {
                        Ok(process_outcome) => {
                            outcome.exit_code = Some(process_outcome.exit_code as i64);
                        }
                        Err(error) => {
                            outcome.failure_message = Some(error.to_string());
                        }
                    }
                    return Ok(outcome);
                }
                Ok(None) => {}
                Err(error) => {
                    let mut outcome = finalize_action_outcome(&collected);
                    outcome.failure_message = Some(error.to_string());
                    return Ok(outcome);
                }
            }
        }
    }
}

fn scalar_to_json(value: &crate::protocol::event_parser::ScalarValue) -> Value {
    match value {
        crate::protocol::event_parser::ScalarValue::String(text) => Value::String(text.clone()),
        crate::protocol::event_parser::ScalarValue::Number(number) => Value::Number(number.clone()),
        crate::protocol::event_parser::ScalarValue::Bool(flag) => Value::Bool(*flag),
        crate::protocol::event_parser::ScalarValue::Null => Value::Null,
    }
}

#[derive(Default)]
struct CollectedActionEvents {
    results: Vec<Value>,
    ui_blocks: Vec<Value>,
    artifacts: Vec<Value>,
    links: Vec<Value>,
    warnings: Vec<String>,
}

impl CollectedActionEvents {
    fn push_result(&mut self, value: Value) {
        if self.results.len() < MAX_ACTION_RESULTS {
            self.results.push(value);
        } else {
            self.push_warning("result event persistence quota exceeded".to_string());
        }
    }

    fn push_ui_blocks(&mut self, value: Value) {
        if self.ui_blocks.len() < MAX_ACTION_UI_BLOCKS {
            self.ui_blocks.push(value);
        } else {
            self.push_warning("ui.blocks event persistence quota exceeded".to_string());
        }
    }

    fn push_artifact(&mut self, value: Value) {
        if self.artifacts.len() < MAX_ACTION_RESULTS {
            self.artifacts.push(value);
        } else {
            self.push_warning("artifact event persistence quota exceeded".to_string());
        }
    }

    fn push_link(&mut self, value: Value) {
        if self.links.len() < MAX_ACTION_RESULTS {
            self.links.push(value);
        } else {
            self.push_warning("link event persistence quota exceeded".to_string());
        }
    }

    fn push_warning(&mut self, warning: String) {
        if self.warnings.len() < MAX_ACTION_WARNINGS {
            self.warnings.push(warning);
        }
    }
}

fn finalize_action_outcome(collected: &Arc<Mutex<CollectedActionEvents>>) -> PluginActionOutcome {
    let mut guard = collected
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let events = std::mem::take(&mut *guard);
    PluginActionOutcome {
        exit_code: None,
        timed_out: false,
        cancelled: false,
        results: events.results,
        ui_blocks: events.ui_blocks,
        artifacts: events.artifacts,
        links: events.links,
        warnings: events.warnings,
        failure_message: None,
    }
}

struct FinalizePayload {
    state: PluginActionState,
    exit_code: Option<i64>,
    timed_out: bool,
    cancelled: bool,
    summary: PluginActionResultSummary,
    started_at_instant: Instant,
}

/// Shared registry of active action controls plus database-backed run
/// records. Safe to share across Tauri commands via `Arc`.
pub struct PluginActionManager {
    db: Arc<Database>,
    data_dir: PathBuf,
    executor: Arc<dyn PluginActionExecutor>,
    controls: Arc<Mutex<HashMap<String, Arc<PluginActionControl>>>>,
    gateway_port: u16,
    ai_gateway: Option<AiGateway>,
    event_sink: Mutex<Option<PluginActionEventSink>>,
}

impl PluginActionManager {
    pub fn new(db: Arc<Database>, data_dir: PathBuf) -> Self {
        Self::with_executor(
            db,
            data_dir,
            Arc::new(ProcessPluginActionExecutor),
            DEFAULT_HOST_GATEWAY_PORT,
        )
    }

    pub fn with_executor(
        db: Arc<Database>,
        data_dir: PathBuf,
        executor: Arc<dyn PluginActionExecutor>,
        gateway_port: u16,
    ) -> Self {
        Self {
            db,
            data_dir,
            executor,
            controls: Arc::new(Mutex::new(HashMap::new())),
            gateway_port,
            ai_gateway: None,
            event_sink: Mutex::new(None),
        }
    }

    pub fn with_ai_gateway(mut self, gateway: AiGateway) -> Self {
        self.ai_gateway = Some(gateway);
        self
    }

    /// Inject the terminal-event sink (e.g. a Tauri `AppHandle::emit` bridge).
    pub fn with_event_sink(self, sink: PluginActionEventSink) -> Self {
        self.set_event_sink(sink);
        self
    }

    /// Install/replace the terminal-event sink. Without a sink no event is
    /// produced and run behaviour is unchanged.
    pub fn set_event_sink(&self, sink: PluginActionEventSink) {
        *self
            .event_sink
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(sink);
    }

    pub fn clear_event_sink(&self) {
        *self
            .event_sink
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    fn snapshot_event_sink(&self) -> Option<PluginActionEventSink> {
        self.event_sink
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn database(&self) -> Arc<Database> {
        self.db.clone()
    }

    /// Number of plugin action runs currently owned by this host generation.
    pub fn active_run_count(&self) -> usize {
        self.controls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    fn revoke_run_gateway(&self, run_id: &str) {
        if let Some(gateway) = &self.ai_gateway {
            gateway.revoke_run(run_id);
        }
    }

    pub fn list_runs(
        &self,
        registration_id: &str,
        limit: Option<u32>,
    ) -> Result<Vec<PluginActionRunView>, PluginError> {
        let _ = require_live_row(&self.db, registration_id)?;
        let limit = limit.unwrap_or(50).clamp(1, 200);
        let sql = format!(
            "SELECT {RUN_COLUMNS}, result_json AS result FROM plugin_action_runs
             WHERE registration_id = ?1
             ORDER BY started_at DESC, id DESC LIMIT ?2"
        );
        let rows = self
            .db
            .read_json(&sql, &[&registration_id, &(limit as i64)])
            .map_err(PluginError::storage)?;
        Ok(rows.iter().map(view_from_read_row).collect())
    }

    pub fn get_run(&self, run_id: &str) -> Result<PluginActionRunView, PluginError> {
        load_run_view(&self.db, run_id)?.ok_or_else(|| {
            PluginError::new(
                PluginErrorCode::ActionRunNotFound,
                format!("plugin action run `{run_id}` was not found"),
            )
        })
    }

    pub fn start(
        &self,
        request: StartPluginActionRequest,
    ) -> Result<PluginActionRunView, PluginError> {
        let row = require_live_row(&self.db, &request.registration_id)?;
        if row.kind != "plugin" {
            return Err(PluginError::new(
                PluginErrorCode::NotPlugin,
                "only kind: plugin packages can run plugin actions",
            ));
        }
        if !row.trusted || !row.available {
            return Err(PluginError::new(
                PluginErrorCode::Unavailable,
                "plugin package is not trusted/available",
            ));
        }
        let manifest = row.manifest()?;
        let permissions = row.permissions(&manifest);
        if !permissions.iter().any(|permission| permission == "actions") {
            return Err(PluginError::new(
                PluginErrorCode::PermissionRequired,
                "plugin does not have the `actions` permission",
            ));
        }
        let action = manifest
            .actions
            .iter()
            .find(|action| action.id == request.action_id)
            .ok_or_else(|| {
                PluginError::new(
                    PluginErrorCode::ActionNotFound,
                    format!("action `{}` is not declared by this plugin", request.action_id),
                )
            })?;
        if !request.payload.is_object() {
            return Err(PluginError::new(
                PluginErrorCode::InvalidArgument,
                "action payload must be a JSON object",
            ));
        }
        let payload_size = serde_json::to_string(&request.payload)
            .map_err(|error| PluginError::invalid(error.to_string()))?
            .len();
        if payload_size > MAX_ACTION_PAYLOAD_BYTES {
            return Err(PluginError::new(
                PluginErrorCode::InvalidArgument,
                "action payload exceeds 64 KiB",
            ));
        }
        let negotiated = manifest.negotiate(&crate::protocol::manifest_loader::HostSupport::v1_3_default())
            .map_err(|error| PluginError::new(PluginErrorCode::InvalidManifest, error.message))?;
        let package_dir = PathBuf::from(&row.path);
        let resolved_executable = resolve_executable(
            &package_dir,
            &action.executable,
            &WindowsPathEnv::from_current_process(),
        )
        .map_err(|error| PluginError::invalid(error.message))?;
        let working_dir = resolve_working_directory(&package_dir, &action.working_directory)
            .map_err(|error| PluginError::invalid(error.message))?;
        let run_id = Uuid::now_v7().to_string();
        let started_at = Utc::now();
        let started_at_text = started_at.to_rfc3339_opts(SecondsFormat::Millis, true);
        let run_dir = self.data_dir.join("runs").join(&run_id);
        let log_dir = self
            .data_dir
            .join("logs")
            .join("plugins")
            .join(&request.registration_id)
            .join(&run_id);
        let log_file = log_dir.join("run.log");
        let cancel_file = run_dir.join("cancel.requested");
        let context_file = run_dir.join("context.json");
        let registration_uuid = Uuid::parse_str(&request.registration_id).map_err(|error| {
            PluginError::invalid(format!("invalid registration id: {error}"))
        })?;
        let run_uuid =
            Uuid::parse_str(&run_id).map_err(|error| PluginError::invalid(error.to_string()))?;
        let target_uuid = match &request.target_registration_id {
            Some(target) => Some(Uuid::parse_str(target).map_err(|error| {
                PluginError::invalid(format!("invalid target registration id: {error}"))
            })?),
            None => None,
        };
        let mut base = ContextBase::new(
            env!("CARGO_PKG_VERSION"),
            registration_uuid,
            run_uuid,
            started_at,
            "zh-CN",
            "UTC",
            ContextPaths::new(
                package_dir.to_string_lossy().into_owned(),
                run_dir.to_string_lossy().into_owned(),
                log_dir.to_string_lossy().into_owned(),
                cancel_file.to_string_lossy().into_owned(),
            ),
            10,
        );
        if let Some(gateway) = &self.ai_gateway {
            let manifest_allows = manifest.has_permission("ai.gateway")
                && negotiated.core.at_least(ProtocolVersion::new(1, 2));
            if let Some(prepared) =
                gateway.prepare_run_gateway(&request.registration_id, &run_id, manifest_allows)
            {
                base = base.with_ai_gateway(prepared.context);
            }
        }
        let action_input = ActionInput::new(
            action.id.clone(),
            request.slot.clone(),
            request.payload.clone(),
        )
        .with_target_registration_id(target_uuid);
        let context_value = match build_plugin_action_context(&manifest, &negotiated, &base, &action_input)
        {
            Ok(value) => value,
            Err(error) => {
                self.revoke_run_gateway(&run_id);
                return Err(PluginError::invalid(error.message));
            }
        };
        let context_json = match serde_json::to_string_pretty(&context_value) {
            Ok(value) => value,
            Err(error) => {
                self.revoke_run_gateway(&run_id);
                return Err(PluginError::invalid(error.to_string()));
            }
        };
        let environment = build_environment(&manifest, &negotiated, &base, "context.json");
        let environment = {
            let mut env_map = environment;
            env_map.insert(
                "PM_CONTEXT_FILE".to_string(),
                context_file.to_string_lossy().into_owned(),
            );
            env_map
        };
        let payload_keys: Vec<String> = request
            .payload
            .as_object()
            .map(|object| object.keys().cloned().collect())
            .unwrap_or_default();
        let payload_summary_json = serde_json::to_string(&payload_keys).unwrap_or_default();
        let per_plugin_limit = row.effective_action_concurrency() as i64;

        let registration = RegistrationService::new(&self.db);
        let mut captured: Option<PluginError> = None;
        let insert_result = registration.write_txn(|tx| {
            let current = match load_row_conn(tx, &request.registration_id) {
                Ok(Some(row)) if row.removed_at.is_none() => row,
                Ok(_) => {
                    let error = PluginError::new(
                        PluginErrorCode::RegistrationNotFound,
                        "plugin registration is no longer available",
                    );
                    captured = Some(error.clone());
                    return Err(RegistrationError::new(
                        RegistrationErrorCode::RegistrationNotFound,
                        error.message,
                    ));
                }
                Err(error) => {
                    captured = Some(error.clone());
                    return Err(RegistrationError::new(
                        RegistrationErrorCode::Storage,
                        error.message,
                    ));
                }
            };
            if !current.trusted || !current.available {
                let error = PluginError::new(
                    PluginErrorCode::Unavailable,
                    "plugin package is not trusted/available",
                );
                captured = Some(error.clone());
                return Err(RegistrationError::new(
                    RegistrationErrorCode::InvalidPolicy,
                    error.message,
                ));
            }
            let active_for_plugin: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM plugin_action_runs
                     WHERE registration_id = ?1 AND state = 'running'",
                    params![request.registration_id],
                    |row| row.get(0),
                )
                .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
            if active_for_plugin >= per_plugin_limit {
                let error = PluginError::new(
                    PluginErrorCode::ConcurrencyLimit,
                    format!(
                        "plugin action concurrency limit reached ({active_for_plugin}/{per_plugin_limit})"
                    ),
                );
                captured = Some(error.clone());
                return Err(RegistrationError::new(
                    RegistrationErrorCode::InvalidPolicy,
                    error.message,
                ));
            }
            let active_global: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM plugin_action_runs WHERE state = 'running'",
                    [],
                    |row| row.get(0),
                )
                .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
            if active_global >= GLOBAL_ACTION_CONCURRENCY as i64 {
                let error = PluginError::new(
                    PluginErrorCode::ConcurrencyLimit,
                    format!(
                        "global plugin action concurrency limit reached ({active_global}/{GLOBAL_ACTION_CONCURRENCY})"
                    ),
                );
                captured = Some(error.clone());
                return Err(RegistrationError::new(
                    RegistrationErrorCode::InvalidPolicy,
                    error.message,
                ));
            }
            tx.execute(
                "INSERT INTO plugin_action_runs
                     (id, registration_id, action_id, slot, target_registration_id,
                      payload_summary_json, package_generation, state, timed_out, cancelled,
                      log_path, started_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'running', 0, 0, ?8, ?9)",
                params![
                    run_id,
                    request.registration_id,
                    request.action_id,
                    request.slot,
                    request.target_registration_id,
                    payload_summary_json,
                    current.package_generation,
                    log_file.to_string_lossy().into_owned(),
                    started_at_text,
                ],
            )
            .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
            Ok(())
        });
        if let Err(error) = insert_result {
            self.revoke_run_gateway(&run_id);
            return Err(match captured {
                Some(error) => error,
                None => PluginError::from_registration(error),
            });
        }

        let job = match self.prepare_job(
            run_id.clone(),
            &request.registration_id,
            &package_dir,
            &run_dir,
            &log_dir,
            &cancel_file,
            &context_file,
            &context_json,
            manifest.clone(),
            negotiated.clone(),
            resolved_executable,
            action.args.clone(),
            working_dir,
            environment,
            action.timeout_seconds as u64,
            10,
        ) {
            Ok(Some(job)) => job,
            Ok(None) => {
                self.revoke_run_gateway(&run_id);
                let outcome = PluginActionOutcome::failed("failed to create action run files");
                return self.finalize_run(
                    &run_id,
                    outcome,
                    started_at_text,
                    Instant::now(),
                );
            }
            Err(error) => {
                self.revoke_run_gateway(&run_id);
                let message = error.message.clone();
                let outcome = PluginActionOutcome::failed(message);
                let _ = self.finalize_run(
                    &run_id,
                    outcome,
                    started_at_text,
                    Instant::now(),
                );
                return Err(error);
            }
        };
        let control = Arc::new(PluginActionControl::new());
        self.controls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(run_id.clone(), control.clone());
        let manager_db = self.db.clone();
        let manager_executor = self.executor.clone();
        let manager_controls = self.controls.clone();
        let manager_gateway = self.ai_gateway.clone();
        let manager_event_sink = self.snapshot_event_sink();
        let thread_run_id = run_id.clone();
        let thread_started_at = started_at_text.clone();
        let started_instant = Instant::now();
        let spawn_result = std::thread::Builder::new()
            .name(format!("plugin-action-{run_id}"))
            .spawn(move || {
                let outcome = match manager_executor.execute(job.clone(), control.clone()) {
                    Ok(outcome) => outcome,
                    Err(error) => PluginActionOutcome::failed(error.message),
                };
                if let Some(gateway) = &manager_gateway {
                    gateway.revoke_run(&thread_run_id);
                }
                let _ = job.context.scrub_and_remove();
                let _ = fs::remove_file(&job.cancel_file);
                let _ = fs::remove_dir(&job.run_dir);
                let control = manager_controls
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&thread_run_id);
                let _ = finalize_run_in_db(
                    &manager_db,
                    &thread_run_id,
                    outcome,
                    thread_started_at,
                    started_instant,
                    control.as_deref(),
                    manager_event_sink.as_ref(),
                );
            });
        if let Err(error) = spawn_result {
            self.revoke_run_gateway(&run_id);
            self.controls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&run_id);
            let _ = self.finalize_run(
                &run_id,
                PluginActionOutcome::failed(format!("cannot start action thread: {error}")),
                started_at_text,
                Instant::now(),
            );
            return Err(PluginError::new(
                PluginErrorCode::Unavailable,
                format!("cannot start plugin action thread: {error}"),
            ));
        }
        self.get_run(&run_id)
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_job(
        &self,
        run_id: String,
        registration_id: &str,
        package_dir: &Path,
        run_dir: &Path,
        log_dir: &Path,
        cancel_file: &Path,
        context_file: &Path,
        context_json: &str,
        manifest: Manifest,
        negotiated: crate::protocol::manifest_loader::Negotiated,
        resolved_executable: crate::protocol::path_resolver::ResolvedExecutable,
        args: Vec<String>,
        working_dir: PathBuf,
        environment: BTreeMap<String, String>,
        timeout_seconds: u64,
        stop_grace_seconds: u64,
    ) -> Result<Option<PluginActionJob>, PluginError> {
        fs::create_dir_all(run_dir)
            .map_err(|error| PluginError::storage(format!("cannot create run directory: {error}")))?;
        if let Err(error) = fs::create_dir_all(log_dir) {
            let _ = fs::remove_dir(run_dir);
            return Err(PluginError::storage(format!(
                "cannot create log directory: {error}"
            )));
        }
        let context = match crate::application::task_service::RunContextFile::create(
            context_file,
            context_json.as_bytes(),
        ) {
            Ok(context) => context,
            Err(error) => {
                let _ = fs::remove_dir(run_dir);
                return Err(PluginError::storage(error.to_string()));
            }
        };
        Ok(Some(PluginActionJob {
            run_id,
            registration_id: registration_id.to_string(),
            package_dir: package_dir.to_path_buf(),
            run_dir: run_dir.to_path_buf(),
            cancel_file: cancel_file.to_path_buf(),
            log_file: log_dir.join("run.log"),
            manifest,
            negotiated,
            resolved_executable,
            args,
            working_dir,
            environment,
            context_json: context_json.to_string(),
            timeout_seconds,
            stop_grace_seconds,
            context,
        }))
    }

    pub fn cancel(&self, run_id: &str) -> Result<PluginActionRunView, PluginError> {
        let view = self.get_run(run_id)?;
        if view.state.is_terminal() {
            return Ok(view);
        }
        let control = self
            .controls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(run_id)
            .cloned();
        if let Some(control) = control {
            control.request_cancel(CancelReason::User);
            self.revoke_run_gateway(run_id);
            Ok(self.get_run(run_id)?)
        } else {
            // A persisted running row without an in-process control belongs
            // to a previous host generation and can only be interrupted.
            let registration = RegistrationService::new(&self.db);
            let ts = now_rfc3339();
            let _ = registration.write_txn(|tx| {
                tx.execute(
                    "UPDATE plugin_action_runs
                     SET state = 'interrupted', cancelled = 1, finished_at = ?1
                     WHERE id = ?2 AND state = 'running'",
                    params![ts, run_id],
                )
                .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
                Ok(())
            });
            self.revoke_run_gateway(run_id);
            self.get_run(run_id)
        }
    }

    pub fn cancel_all_for_registration(&self, registration_id: &str) -> usize {
        let active_ids: Vec<String> = {
            let controls = self
                .controls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            controls
                .iter()
                .filter_map(|(run_id, control)| {
                    if !control.is_cancelled() {
                        // Registration membership is confirmed against the DB
                        // below to avoid a second in-memory index.
                        Some(run_id.clone())
                    } else {
                        None
                    }
                })
                .collect()
        };
        let mut cancelled = 0;
        for run_id in active_ids {
            let Ok(Some(view)) = load_run_view(&self.db, &run_id) else {
                continue;
            };
            if view.registration_id != registration_id || view.state.is_terminal() {
                continue;
            }
            let control = self
                .controls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&run_id)
                .cloned();
            if let Some(control) = control {
                if control.request_cancel(CancelReason::User) {
                    cancelled += 1;
                }
                self.revoke_run_gateway(&run_id);
            }
        }
        cancelled
    }

    pub fn request_shutdown(&self) {
        let run_ids: Vec<String> = {
            let controls = self
                .controls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for control in controls.values() {
                control.request_cancel(CancelReason::Shutdown);
            }
            controls.keys().cloned().collect()
        };
        for run_id in run_ids {
            self.revoke_run_gateway(&run_id);
        }
    }

    /// Force-terminates plugin action runs that did not exit after their
    /// cooperative shutdown grace period elapsed (bounded shutdown deadline).
    pub fn force_shutdown(&self) -> usize {
        let controls = self
            .controls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for control in controls.values() {
            control.request_cancel(CancelReason::Shutdown);
            control.request_force_terminate();
        }
        controls.len()
    }

    pub fn recover_interrupted_runs(&self) -> Result<usize, PluginError> {
        let registration = RegistrationService::new(&self.db);
        let mut recovered = 0usize;
        let ts = now_rfc3339();
        registration
            .write_txn(|tx| {
                let rows: Vec<(String, String, Option<String>)> = {
                    let mut stmt = tx
                        .prepare(
                            "SELECT id, registration_id, started_at
                             FROM plugin_action_runs WHERE state = 'running'",
                        )
                        .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
                    let mapped = stmt
                        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                        .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
                    mapped
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(|error| RegistrationError::storage(DbError::from(error)))?
                };
                for (run_id, registration_id, _started_at) in rows {
                    tx.execute(
                        "UPDATE plugin_action_runs
                         SET state = 'interrupted', finished_at = ?1,
                             duration_ms = COALESCE(duration_ms, 0)
                         WHERE id = ?2 AND state = 'running'",
                        params![ts, run_id],
                    )
                    .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
                    insert_activity(
                        tx,
                        "plugin",
                        &registration_id,
                        "plugin_action_interrupted",
                        "Plugin action run interrupted by application restart",
                        Some(&json!({"runId": run_id})),
                        &ts,
                    )
                    .map_err(RegistrationError::storage)?;
                    recovered += 1;
                }
                Ok(())
            })
            .map_err(PluginError::from_registration)?;
        Ok(recovered)
    }

    fn finalize_run(
        &self,
        run_id: &str,
        outcome: PluginActionOutcome,
        started_at: String,
        started_instant: Instant,
    ) -> Result<PluginActionRunView, PluginError> {
        let sink = self.snapshot_event_sink();
        finalize_run_in_db(
            &self.db,
            run_id,
            outcome,
            started_at,
            started_instant,
            None,
            sink.as_ref(),
        )?;
        self.get_run(run_id)
    }

    pub fn gateway_port(&self) -> u16 {
        self.gateway_port
    }
}

fn finalize_run_in_db(
    db: &Database,
    run_id: &str,
    outcome: PluginActionOutcome,
    _started_at: String,
    started_instant: Instant,
    control: Option<&PluginActionControl>,
    event_sink: Option<&PluginActionEventSink>,
) -> Result<(), PluginError> {
    let error_message = outcome.failure_message.clone();
    let exit_code = outcome.exit_code;
    let control_reason = control.and_then(|control| control.cancel_reason());
    let timed_out = outcome.timed_out || control_reason == Some(CancelReason::Timeout);
    let cancelled = outcome.cancelled
        || matches!(
            control_reason,
            Some(CancelReason::User) | Some(CancelReason::Shutdown) | Some(CancelReason::Restart)
        );
    let state = if timed_out {
        PluginActionState::TimedOut
    } else if cancelled {
        PluginActionState::Cancelled
    } else if outcome.failure_message.is_some() {
        PluginActionState::Failed
    } else if outcome.exit_code == Some(0) {
        PluginActionState::Succeeded
    } else {
        PluginActionState::Failed
    };
    let duration_ms = i64::try_from(started_instant.elapsed().as_millis()).unwrap_or(i64::MAX);
    let mut summary = PluginActionResultSummary {
        run_id: run_id.to_string(),
        exit_code: outcome.exit_code,
        timed_out,
        cancelled,
        results: outcome.results,
        ui_blocks: outcome.ui_blocks,
        artifacts: outcome.artifacts,
        links: outcome.links,
        warnings: outcome.warnings,
    };
    if let Some(message) = &outcome.failure_message {
        summary.warnings.push(message.clone());
    }
    let result_json = serde_json::to_string(&summary).unwrap_or_else(|_| "{}".to_string());
    let registration = RegistrationService::new(db);
    let mut captured: Option<PluginError> = None;
    // (registration_id, finished_at) recorded only when this call actually
    // moves a `running` row to a terminal state, i.e. emits exactly once.
    let mut finalized: Option<(String, String)> = None;
    let result = registration.write_txn(|tx| {
        let row: Option<(String, String)> = tx
            .query_row(
                "SELECT registration_id, state FROM plugin_action_runs WHERE id = ?1",
                params![run_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
        let Some((registration_id, current_state)) = row else {
            let error = PluginError::new(
                PluginErrorCode::ActionRunNotFound,
                format!("plugin action run `{run_id}` was not found"),
            );
            captured = Some(error.clone());
            return Err(RegistrationError::new(
                RegistrationErrorCode::RegistrationNotFound,
                error.message,
            ));
        };
        if current_state != "running" {
            return Ok(());
        }
        let ts = now_rfc3339();
        tx.execute(
            "UPDATE plugin_action_runs
             SET state = ?1, exit_code = ?2, timed_out = ?3, cancelled = ?4,
                 result_json = ?5, finished_at = ?6, duration_ms = ?7
             WHERE id = ?8 AND state = 'running'",
            params![
                state.as_str(),
                outcome.exit_code,
                i64::from(timed_out),
                i64::from(cancelled),
                result_json,
                ts,
                duration_ms,
                run_id,
            ],
        )
        .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
        insert_activity(
            tx,
            "plugin",
            &registration_id,
            "plugin_action_completed",
            &format!("Plugin action `{}` ended with `{}`", summary.run_id, state.as_str()),
            Some(&json!({
                "runId": run_id,
                "state": state.as_str(),
                "exitCode": outcome.exit_code,
                "timedOut": timed_out,
                "cancelled": cancelled,
                "durationMs": duration_ms,
            })),
            &ts,
        )
        .map_err(RegistrationError::storage)?;
        finalized = Some((registration_id, ts));
        Ok(())
    });
    match result {
        Ok(()) => {
            if let (Some(sink), Some((registration_id, finished_at)), Some(status)) =
                (event_sink, finalized, terminal_event_status(state))
            {
                sink(PluginActionTerminalEvent {
                    registration_id,
                    run_id: run_id.to_string(),
                    status: status.to_string(),
                    exit_code,
                    error_message,
                    finished_at,
                });
            }
            Ok(())
        }
        Err(error) => Err(match captured {
            Some(error) => error,
            None => PluginError::from_registration(error),
        }),
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::ai_gateway::{
        AiGateway, GatewayEntryType, GatewaySettings, ScriptAiPolicy,
    };
    use crate::application::service_service::{ServiceComponents, ServiceService};
    use crate::application::registration_service::{
        RegisterRequest, RegistrationService, ServicePolicy,
    };
    use crate::infrastructure::channels::{HttpRequest, HttpResponse, HttpTransport, TransportError};
    use crate::platform::windows::credentials::{CredentialError, SecretProtector};
    use serde_json::json;
    use std::sync::Condvar;
    use std::sync::atomic::AtomicUsize;

    struct TempPackage {
        root: PathBuf,
    }

    impl TempPackage {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "pm-plugin-{label}-{}",
                Uuid::new_v4()
            ));
            fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        fn write_manifest(&self, manifest: &Value) {
            fs::write(
                self.root.join("manifest.json"),
                serde_json::to_string_pretty(manifest).unwrap(),
            )
            .unwrap();
        }

        fn write_file(&self, relative: &str, contents: &str) {
            let path = self.root.join(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(path, contents).unwrap();
        }
    }

    impl Drop for TempPackage {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn task_manifest(id: &str, version: &str) -> Value {
        json!({
            "manifestVersion": 1,
            "protocolVersion": "1.0",
            "id": id,
            "name": format!("Task {id}"),
            "version": version,
            "kind": "task",
            "entry": {
                "executable": "./run.exe",
                "args": [],
                "workingDirectory": "."
            }
        })
    }

    fn service_manifest(id: &str, version: &str) -> Value {
        json!({
            "manifestVersion": 1,
            "protocolVersion": "1.0",
            "id": id,
            "name": format!("Service {id}"),
            "version": version,
            "kind": "service",
            "entry": {
                "executable": "./run.exe",
                "args": ["serve"],
                "workingDirectory": "."
            }
        })
    }

    fn base_plugin_manifest(id: &str, version: &str) -> Value {
        json!({
            "manifestVersion": 1,
            "protocolVersion": "1.2",
            "id": id,
            "name": format!("Plugin {id}"),
            "version": version,
            "kind": "plugin",
            "permissions": ["actions"],
            "actions": [{
                "id": "act",
                "label": "Act",
                "executable": "./run.exe",
                "args": ["--act"],
                "workingDirectory": ".",
                "timeoutSeconds": 30
            }],
            "contributions": {
                "uiRoot": "ui",
                "sidebarPages": [
                    {"id": "main", "title": "Main", "icon": "sparkles",
                     "renderer": "declarative", "actionId": "act", "order": 5},
                    {"id": "second", "title": "Second", "renderer": "declarative",
                     "actionId": "act", "order": 9}
                ],
                "dashboardWidgets": [
                    {"id": "stats", "title": "Stats", "size": "sm",
                     "renderer": "declarative", "actionId": "act", "refreshSeconds": 60},
                    {"id": "recent", "title": "Recent", "size": "md",
                     "renderer": "declarative", "actionId": "act"}
                ],
                "detailTabs": [
                    {"id": "ext-tab", "title": "Extension", "renderer": "declarative",
                     "actionId": "act",
                     "target": {"manifestIds": ["home.example.task"]}}
                ],
                "detailActions": [
                    {"id": "ext-action", "label": "Analyze", "kind": "invoke_action",
                     "actionId": "act", "target": {"kinds": ["task"]}}
                ]
            }
        })
    }

    fn plugin_package(id: &str, _version: &str, manifest: &Value) -> TempPackage {
        let pkg = TempPackage::new(id);
        pkg.write_manifest(manifest);
        pkg.write_file("run.exe", "");
        pkg
    }

    fn register(db: &Database, package: &TempPackage) -> crate::application::registration_service::RegistrationRecord {
        RegistrationService::new(db)
            .register(RegisterRequest::new(&package.root).with_trust_confirmed(true))
            .unwrap()
    }

    fn register_service(db: &Database, package: &TempPackage) -> crate::application::registration_service::RegistrationRecord {
        RegistrationService::new(db)
            .register(
                RegisterRequest::new(&package.root)
                    .with_trust_confirmed(true)
                    .with_service_policy(ServicePolicy::default()),
            )
            .unwrap()
    }

    fn activity_count(db: &Database, kind: &str) -> i64 {
        let rows = db
            .read_json(
                "SELECT COUNT(*) AS n FROM activities WHERE kind = ?1",
                &[&kind],
            )
            .unwrap();
        rows[0]["n"].as_i64().unwrap()
    }

    fn wait_until<T>(timeout: Duration, mut f: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(value) = f() {
                return value;
            }
            if Instant::now() >= deadline {
                panic!("condition not reached within {timeout:?}");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    struct ControlledExecutor {
        started: AtomicUsize,
        gate: Arc<(Mutex<bool>, Condvar)>,
        outcome: Mutex<PluginActionOutcome>,
        saw_payload: Mutex<Option<Value>>,
        saw_environment: Mutex<Option<BTreeMap<String, String>>>,
        saw_context: Mutex<Option<Value>>,
    }

    impl ControlledExecutor {
        fn new(outcome: PluginActionOutcome) -> Arc<Self> {
            Arc::new(Self {
                started: AtomicUsize::new(0),
                gate: Arc::new((Mutex::new(false), Condvar::new())),
                outcome: Mutex::new(outcome),
                saw_payload: Mutex::new(None),
                saw_environment: Mutex::new(None),
                saw_context: Mutex::new(None),
            })
        }

        fn release(&self) {
            let (lock, cv) = &*self.gate;
            if let Ok(mut released) = lock.lock() {
                *released = true;
                cv.notify_all();
            }
        }

        fn started_count(&self) -> usize {
            self.started.load(Ordering::SeqCst)
        }
    }

    impl PluginActionExecutor for ControlledExecutor {
        fn execute(
            &self,
            job: PluginActionJob,
            control: Arc<PluginActionControl>,
        ) -> Result<PluginActionOutcome, PluginActionExecError> {
            *self.saw_environment.lock().unwrap() = Some(job.environment.clone());
            if let Ok(context) = serde_json::from_str::<Value>(&job.context_json) {
                *self.saw_payload.lock().unwrap() = context.get("action").cloned();
                *self.saw_context.lock().unwrap() = Some(context);
            }
            self.started.fetch_add(1, Ordering::SeqCst);
            // Prove the context file exists while the action runs.
            assert!(job.context.path().is_file());
            let (lock, cv) = &*self.gate;
            let mut released = lock.lock().unwrap();
            while !*released {
                if control.is_cancelled() {
                    break;
                }
                let (guard, _timeout) = cv
                    .wait_timeout(released, Duration::from_millis(20))
                    .unwrap();
                released = guard;
            }
            Ok(self.outcome.lock().unwrap().clone())
        }
    }

    #[test]
    fn slot_controls_permissions_targets_and_detail_resolution() {
        let db = Database::open_in_memory().unwrap();
        let target_task = TempPackage::new("target-task");
        target_task.write_manifest(&task_manifest("home.example.task", "1.0.0"));
        target_task.write_file("run.exe", "");
        let task = register(&db, &target_task);

        let mut slots_manifest = base_plugin_manifest("home.example.slots", "1.0.0");
        slots_manifest["permissions"] = json!(["actions", "notify"]);
        let pkg = plugin_package("home.example.slots", "1.0.0", &slots_manifest);
        let plugin = register(&db, &pkg);
        let host = PluginHostService::new(&db);

        let detail = host.package_detail(&plugin.id).unwrap();
        assert_eq!(detail.contributions.sidebar_pages.len(), 2);
        assert_eq!(detail.contributions.dashboard_widgets.len(), 2);
        assert_eq!(detail.kv_usage.entries, 0);
        assert_eq!(detail.effective_action_concurrency_limit, 4);
        assert!(detail.enabled_slots.is_enabled(PluginSlotKind::SidebarPages, "main"));
        assert_eq!(
            detail.widget_order,
            vec!["stats".to_string(), "recent".to_string()]
        );
        assert_eq!(detail.authorized_targets.len(), 2);

        // Slot toggles update enabledSlots; unknown slots are rejected.
        let toggled = host
            .set_slot_enabled(&plugin.id, PluginSlotKind::SidebarPages, "second", false)
            .unwrap();
        assert!(!toggled.enabled_slots.is_enabled(PluginSlotKind::SidebarPages, "second"));
        assert!(toggled.enabled_slots.is_enabled(PluginSlotKind::SidebarPages, "main"));
        assert_eq!(
            host.set_slot_enabled(&plugin.id, PluginSlotKind::SidebarPages, "missing", true)
                .unwrap_err()
                .code,
            PluginErrorCode::InvalidSlot
        );

        // Widget order must be an exact permutation.
        let ordered = host
            .set_widget_order(&plugin.id, &["recent".to_string(), "stats".to_string()])
            .unwrap();
        assert_eq!(
            ordered.widget_order,
            vec!["recent".to_string(), "stats".to_string()]
        );
        assert_eq!(
            host.set_widget_order(&plugin.id, &["recent".to_string()])
                .unwrap_err()
                .code,
            PluginErrorCode::InvalidWidgetOrder
        );

        // Detail contributions resolve only for the authorised target.
        let contributions = host.contributions_for_target(&task.id).unwrap();
        assert_eq!(contributions.tabs.len(), 1);
        assert_eq!(contributions.tabs[0].slot_id, "ext-tab");
        assert_eq!(contributions.tabs[0].plugin_registration_id, plugin.id);
        assert_eq!(contributions.actions.len(), 1);
        assert_eq!(contributions.actions[0].slot_id, "ext-action");

        // Narrowing the target authorization hides the tab immediately.
        let narrowed = host
            .set_authorized_targets(
                &plugin.id,
                &[AuthorizedTarget {
                    slot_id: "ext-tab".to_string(),
                    manifest_ids: Vec::new(),
                    kinds: vec!["service".to_string()],
                }],
            );
        assert_eq!(narrowed.unwrap_err().code, PluginErrorCode::InvalidArgument);
        let narrowed = host
            .set_authorized_targets(
                &plugin.id,
                &[AuthorizedTarget {
                    slot_id: "ext-tab".to_string(),
                    manifest_ids: vec!["home.example.task".to_string()],
                    kinds: Vec::new(),
                }],
            )
            .unwrap();
        assert_eq!(narrowed.authorized_targets.len(), 1);
        let contributions = host.contributions_for_target(&task.id).unwrap();
        assert_eq!(contributions.tabs.len(), 1);
        assert_eq!(contributions.actions.len(), 0, "action target was removed");
        let cleared = host.set_authorized_targets(&plugin.id, &[]).unwrap();
        assert!(cleared.authorized_targets.is_empty());
        let contributions = host.contributions_for_target(&task.id).unwrap();
        assert!(contributions.tabs.is_empty());

        // Permission changes: revocations are immediate, re-granting requires
        // explicit confirmation.
        let revoked = host
            .set_permissions(&plugin.id, &["actions".to_string()], false)
            .unwrap();
        assert_eq!(revoked.permissions, vec!["actions"]);
        let base_revision = revoked.authorization_revision;
        let err = host
            .set_permissions(
                &plugin.id,
                &["actions".to_string(), "notify".to_string()],
                false,
            )
            .unwrap_err();
        assert_eq!(err.code, PluginErrorCode::AuthorizationConfirmationRequired);
        assert!(err.detail.unwrap()["addedPermissions"]
            .as_array()
            .unwrap()
            .contains(&json!("notify")));
        assert_eq!(host.package_detail(&plugin.id).unwrap().permissions, vec!["actions"]);
        let confirmed = host
            .set_permissions(
                &plugin.id,
                &["actions".to_string(), "notify".to_string()],
                true,
            )
            .unwrap();
        assert_eq!(confirmed.permissions, vec!["actions", "notify"]);
        assert!(confirmed.authorization_revision > base_revision);
        let revoked = host
            .set_permissions(&plugin.id, &["notify".to_string()], false)
            .unwrap();
        assert_eq!(revoked.permissions, vec!["notify"]);
        assert_eq!(
            host.set_permissions(&plugin.id, &["unknown".to_string()], true)
                .unwrap_err()
                .code,
            PluginErrorCode::InvalidArgument
        );

        // Dev UI URL restrictions (loopback + never the gateway port).
        assert_eq!(
            validate_dev_ui_url("http://127.0.0.1:5173/", 17890).unwrap(),
            "http://127.0.0.1:5173"
        );
        assert_eq!(
            validate_dev_ui_url("http://localhost:5174", 17890).unwrap(),
            "http://localhost:5174"
        );
        assert_eq!(
            validate_dev_ui_url("http://127.0.0.1:17890", 17890)
                .unwrap_err()
                .code,
            PluginErrorCode::InvalidDevUiUrl
        );
        assert_eq!(
            validate_dev_ui_url("https://127.0.0.1:5173", 17890)
                .unwrap_err()
                .code,
            PluginErrorCode::InvalidDevUiUrl
        );
        assert_eq!(
            validate_dev_ui_url("http://192.168.1.5:5173", 17890)
                .unwrap_err()
                .code,
            PluginErrorCode::InvalidDevUiUrl
        );
        let saved = host
            .set_dev_ui_url(&plugin.id, Some("http://127.0.0.1:5175"), 17890)
            .unwrap();
        assert_eq!(saved.dev_ui_url.as_deref(), Some("http://127.0.0.1:5175"));
        let cleared = host.set_dev_ui_url(&plugin.id, None, 17890).unwrap();
        assert!(cleared.dev_ui_url.is_none());

        // Media roots require existing local directories.
        let media_root = TempPackage::new("media-root");
        let saved_roots = host
            .set_allowed_media_roots(&plugin.id, &[media_root.root.to_string_lossy().into_owned()])
            .unwrap();
        assert_eq!(saved_roots.allowed_media_roots.len(), 1);
        assert_eq!(
            host.set_allowed_media_roots(&plugin.id, &["relative/path".to_string()])
                .unwrap_err()
                .code,
            PluginErrorCode::InvalidMediaRoot
        );

        // Action concurrency is bounded 1..=8 and persisted.
        assert_eq!(
            host.set_action_concurrency_limit(&plugin.id, Some(9))
                .unwrap_err()
                .code,
            PluginErrorCode::InvalidArgument
        );
        let limited = host
            .set_action_concurrency_limit(&plugin.id, Some(2))
            .unwrap();
        assert_eq!(limited.action_concurrency_limit, Some(2));
        assert_eq!(limited.effective_action_concurrency_limit, 2);
    }

    #[test]
    fn theme_validation_diagnostics_catalog_and_disabled_fallback() {
        let db = Database::open_in_memory().unwrap();
        let mut manifest = base_plugin_manifest("home.example.theme", "1.0.0");
        manifest["contributions"]["themes"] = json!([{
            "id": "nord-dark",
            "name": "Nord",
            "appearance": "dark",
            "extends": "cyberpunk-2077",
            "file": "themes/nord.json"
        }]);
        // Low-contrast pair: non-blocking WCAG warning.
        let theme_doc = json!({
            "schemaVersion": 1,
            "name": "Nord",
            "appearance": "dark",
            "extends": "cyberpunk-2077",
            "colors": {
                "bg.canvas": "#101010",
                "bg.surface": "#101010",
                "text.primary": "#202020",
                "accent.primary": "#fcee0a",
                "accent.foreground": "#090a10",
                "unknown.key": "#ffffff"
            },
            "shadows": {"popover": "0 6px 20px rgba(0, 0, 0, 0.45)"},
            "decorations": {"sidebarActiveIndicator": "pill", "logFontSize": 14, "logLineHeight": 22}
        });
        let pkg = plugin_package("home.example.theme", "1.0.0", &manifest);
        pkg.write_file("themes/nord.json", &theme_doc.to_string());
        let plugin = register(&db, &pkg);
        let host = PluginHostService::new(&db);
        let detail = host.package_detail(&plugin.id).unwrap();
        assert_eq!(detail.themes.len(), 1);
        let theme = &detail.themes[0];
        assert_eq!(theme.global_id, "plugin:home.example.theme:nord-dark");
        assert!(theme.diagnostics.warnings.iter().any(|w| w.contains("unknown theme color key")));
        assert!(theme.diagnostics.contrast.iter().any(|c| !c.passes_aa));
        assert!(theme
            .diagnostics
            .warnings
            .iter()
            .any(|w| w.contains("contrast check")));

        let catalog = host.theme_catalog().unwrap();
        assert!(catalog.themes.iter().any(|t| t.id == "cyberpunk-2077"));
        assert!(catalog.themes.iter().any(|t| t.id == "notion-linear"));
        let plugin_theme = catalog
            .themes
            .iter()
            .find(|t| t.id == "plugin:home.example.theme:nord-dark")
            .expect("plugin theme in catalog");
        assert_eq!(plugin_theme.appearance, "dark");
        assert_eq!(
            plugin_theme.tokens.get("--bg-canvas").map(String::as_str),
            Some("#101010")
        );
        assert!(catalog
            .themes
            .iter()
            .any(|t| t.id == "plugin:home.example.theme:nord-dark"));

        // Disabling the theme slot removes it from the catalog (fallback).
        host.set_slot_enabled(&plugin.id, PluginSlotKind::Themes, "nord-dark", false)
            .unwrap();
        let catalog = host.theme_catalog().unwrap();
        assert!(!catalog.themes.iter().any(|t| t.id.contains("nord-dark")));
        assert!(catalog.warnings.iter().any(|w| w.contains("disabled")));

        // Removing the plugin entirely also falls back to built-ins.
        RegistrationService::new(&db)
            .archive(&plugin.id)
            .unwrap();
        let catalog = host.theme_catalog().unwrap();
        assert!(!catalog.themes.iter().any(|t| t.id.contains("nord-dark")));

        // Reject invalid themes at registration time (blocking).
        let mut bad_manifest = base_plugin_manifest("home.example.badtheme", "1.0.0");
        bad_manifest["contributions"]["themes"] = json!([{
            "id": "bad",
            "name": "Bad",
            "appearance": "dark",
            "extends": "cyberpunk-2077",
            "file": "themes/bad.json"
        }]);
        let bad_pkg = plugin_package("home.example.badtheme", "1.0.0", &bad_manifest);
        bad_pkg.write_file(
            "themes/bad.json",
            r##"{"schemaVersion":1,"name":"Bad","appearance":"dark","extends":"cyberpunk-2077","colors":{"bg.canvas":"javascript:alert(1)"}}"##,
        );
        assert_eq!(
            RegistrationService::new(&db)
                .precheck(&bad_pkg.root)
                .unwrap_err()
                .code,
            RegistrationErrorCode::InvalidManifest
        );
        // Unknown keys are warnings, not errors.
        let parsed_diagnostics = parse_theme_document(
            &ThemeSpecView {
                id: "nord-dark".to_string(),
                name: "Nord".to_string(),
                appearance: "dark".to_string(),
                extends: "cyberpunk-2077".to_string(),
                file: "themes/nord.json".to_string(),
            },
            &theme_doc,
        )
        .unwrap()
        .diagnostics;
        assert!(parsed_diagnostics
            .warnings
            .iter()
            .any(|w| w.contains("unknown theme color key `unknown.key`")));
        assert!(parsed_diagnostics
            .contrast
            .iter()
            .any(|c| !c.passes_aa));
    }

    #[test]
    fn hot_reload_switches_metadata_and_kv_atomically_and_requires_confirmation() {
        let db = Database::open_in_memory().unwrap();
        let mut manifest = base_plugin_manifest("home.example.hot", "1.0.0");
        manifest["manifestVersion"] = json!(2);
        manifest["permissions"] = json!(["actions", "storage"]);
        manifest["storageVersion"] = json!(1);
        let pkg = plugin_package("home.example.hot", "1.0.0", &manifest);
        let plugin = register(&db, &pkg);
        let host = PluginHostService::new(&db);
        let kv = PluginKvStore::new(&db);
        kv.set(&plugin.id, "lastQuery", &json!({"q": "hello"}))
            .unwrap();
        let old_generation = host.package_detail(&plugin.id).unwrap().package_generation;
        let old_auth = host.package_detail(&plugin.id).unwrap().authorization_revision;
        host.set_slot_enabled(&plugin.id, PluginSlotKind::SidebarPages, "second", false)
            .unwrap();

        // Candidate: version 2, KV migration rename, one sidebar page disabled
        // state must be preserved, new page added, command args unchanged.
        let mut v2 = manifest.clone();
        v2["version"] = json!("2.0.0");
        v2["storageVersion"] = json!(2);
        v2["storageMigrations"] = json!([{"from": 1, "rename": {"lastQuery": "search.lastQuery"}}]);
        v2["contributions"]["sidebarPages"][1]["title"] = json!("Second Renamed");
        v2["contributions"]["sidebarPages"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "id": "third", "title": "Third", "renderer": "declarative", "actionId": "act"
            }));
        pkg.write_manifest(&v2);
        let outcome = host
            .reload_plugin(&PluginReloadRequest {
                registration_id: plugin.id.clone(),
                trust_confirmed: false,
                approve_authorization_changes: false,
                clear_kv_on_downgrade: false,
            })
            .unwrap();
        assert!(outcome.reloaded);
        assert_eq!(outcome.package_generation, old_generation + 1);
        assert_eq!(outcome.kv_version, 2);
        assert_eq!(outcome.authorization_diff.added_slots.len(), 1);
        assert!(!outcome.authorization_diff.requires_confirmation());
        assert_eq!(outcome.permissions, vec!["actions", "storage"]);
        assert!(!outcome.enabled_slots.is_enabled(PluginSlotKind::SidebarPages, "second"));
        assert!(outcome.enabled_slots.is_enabled(PluginSlotKind::SidebarPages, "third"));
        assert_eq!(kv.get(&plugin.id, "lastQuery").unwrap(), None);
        assert_eq!(
            kv.get(&plugin.id, "search.lastQuery").unwrap(),
            Some(json!({"q": "hello"}))
        );
        let row_version: i64 = db
            .read_json("SELECT kv_version FROM registered_scripts WHERE id = ?1", &[&plugin.id])
            .unwrap()[0]["kv_version"]
            .as_i64()
            .unwrap();
        assert_eq!(row_version, 2);
        assert_eq!(activity_count(&db, "plugin_reloaded"), 1);
        let after_success = host.package_detail(&plugin.id).unwrap();
        assert_eq!(after_success.version.as_deref(), Some("2.0.0"));
        assert_eq!(after_success.authorization_revision, old_auth);
        assert_eq!(after_success.contributions.sidebar_pages.len(), 3);

        // Migration conflict fails the whole switch: metadata and KV stay on v2.
        kv.set(&plugin.id, "occupied", &json!(true)).unwrap();
        let mut v3 = v2.clone();
        v3["version"] = json!("3.0.0");
        v3["storageVersion"] = json!(3);
        v3["storageMigrations"] = json!([
            {"from": 1, "rename": {"lastQuery": "search.lastQuery"}},
            {"from": 2, "rename": {"search.lastQuery": "occupied"}}
        ]);
        pkg.write_manifest(&v3);
        let revision_before = db.current_revision().unwrap();
        let err = host
            .reload_plugin(&PluginReloadRequest {
                registration_id: plugin.id.clone(),
                trust_confirmed: false,
                approve_authorization_changes: false,
                clear_kv_on_downgrade: false,
            })
            .unwrap_err();
        assert_eq!(
            err.code,
            PluginErrorCode::Kv(PluginKvErrorCode::MigrationConflict)
        );
        let after_failure = host.package_detail(&plugin.id).unwrap();
        assert_eq!(after_failure.version.as_deref(), Some("2.0.0"));
        assert_eq!(after_failure.kv_version, 2);
        assert_eq!(after_failure.package_generation, old_generation + 1);
        assert_eq!(db.current_revision().unwrap(), revision_before);
        assert_eq!(
            kv.get(&plugin.id, "search.lastQuery").unwrap(),
            Some(json!({"q": "hello"}))
        );

        // Same-version permission expansion requires explicit approval and
        // does not partially commit without it.
        let mut expand = v2.clone();
        expand["version"] = json!("2.1.0");
        expand["permissions"] = json!(["actions", "storage", "notify"]);
        pkg.write_manifest(&expand);
        let err = host
            .reload_plugin(&PluginReloadRequest {
                registration_id: plugin.id.clone(),
                trust_confirmed: false,
                approve_authorization_changes: false,
                clear_kv_on_downgrade: false,
            })
            .unwrap_err();
        assert_eq!(err.code, PluginErrorCode::AuthorizationConfirmationRequired);
        assert_eq!(
            host.package_detail(&plugin.id).unwrap().version.as_deref(),
            Some("2.0.0")
        );
        assert_eq!(db.current_revision().unwrap(), revision_before);
        let approved = host
            .reload_plugin(&PluginReloadRequest {
                registration_id: plugin.id.clone(),
                trust_confirmed: false,
                approve_authorization_changes: true,
                clear_kv_on_downgrade: false,
            })
            .unwrap();
        assert_eq!(
            approved.permissions,
            vec!["actions", "storage", "notify"]
        );
        assert!(approved.authorization_revision > old_auth);
        assert!(approved.authorization_diff.added_permissions.contains(&"notify".to_string()));

        // Command change still requires code-trust re-confirmation.
        let mut command = expand.clone();
        command["version"] = json!("2.2.0");
        command["actions"][0]["args"] = json!(["--changed"]);
        pkg.write_manifest(&command);
        let err = host
            .reload_plugin(&PluginReloadRequest {
                registration_id: plugin.id.clone(),
                trust_confirmed: false,
                approve_authorization_changes: false,
                clear_kv_on_downgrade: false,
            })
            .unwrap_err();
        assert_eq!(err.code, PluginErrorCode::TrustRequired);
        assert_eq!(host.package_detail(&plugin.id).unwrap().version.as_deref(), Some("2.1.0"));

        // Downgrade requires explicit clear confirmation, never silently wipes KV.
        let mut downgrade = expand.clone();
        downgrade["version"] = json!("1.9.0");
        downgrade["storageVersion"] = json!(1);
        downgrade
            .as_object_mut()
            .unwrap()
            .remove("storageMigrations");
        pkg.write_manifest(&downgrade);
        let err = host
            .reload_plugin(&PluginReloadRequest {
                registration_id: plugin.id.clone(),
                trust_confirmed: true,
                approve_authorization_changes: false,
                clear_kv_on_downgrade: false,
            })
            .unwrap_err();
        assert_eq!(
            err.code,
            PluginErrorCode::Kv(PluginKvErrorCode::DowngradeRequiresClear)
        );
        assert!(kv.get(&plugin.id, "search.lastQuery").unwrap().is_some());
        let cleared = host
            .reload_plugin(&PluginReloadRequest {
                registration_id: plugin.id.clone(),
                trust_confirmed: true,
                approve_authorization_changes: false,
                clear_kv_on_downgrade: true,
            })
            .unwrap();
        assert_eq!(cleared.kv_version, 1);
        assert_eq!(kv.get(&plugin.id, "search.lastQuery").unwrap(), None);
    }

    #[test]
    fn plugin_action_runs_enforce_permissions_concurrency_and_archive_guard() {
        let db = Arc::new(Database::open_in_memory().unwrap());
        let data_dir = TempPackage::new("action-data");
        let manifest = base_plugin_manifest("home.example.action", "1.0.0");
        let pkg = plugin_package("home.example.action", "1.0.0", &manifest);
        let plugin = register(&db, &pkg);
        let executor = ControlledExecutor::new({
            let mut outcome = PluginActionOutcome::exited(0);
            outcome.results.push(json!({"type": "result", "message": "ok"}));
            outcome.ui_blocks.push(json!({"kind": "stats"}));
            outcome
        });
        let manager = PluginActionManager::with_executor(
            db.clone(),
            data_dir.root.clone(),
            executor.clone(),
            17890,
        );
        let host = PluginHostService::new(&db);

        // First run is recorded before execution and keeps payload summary keys only.
        let run = manager
            .start(
                StartPluginActionRequest::new(&plugin.id, "act", "sidebarPage:main")
                    .with_payload(json!({"query": "top-secret", "count": 2})),
            )
            .unwrap();
        assert_eq!(run.state, PluginActionState::Running);
        assert_eq!(run.payload_keys, vec!["count", "query"]);
        assert_eq!(run.package_generation, 1);
        assert!(run.log_path.as_deref().unwrap().ends_with("run.log"));
        let payload_row = db
            .read_json(
                "SELECT payload_summary_json FROM plugin_action_runs WHERE id = ?1",
                &[&run.id],
            )
            .unwrap();
        let raw_summary = payload_row[0]["payload_summary_json"].as_str().unwrap();
        assert!(!raw_summary.contains("top-secret"));
        wait_until(Duration::from_secs(3), || {
            (executor.started_count() == 1).then_some(())
        });
        let context_action = executor.saw_payload.lock().unwrap().clone().unwrap();
        assert_eq!(context_action["id"], "act");
        assert_eq!(context_action["slot"], "sidebarPage:main");
        assert_eq!(context_action["payload"]["query"], "top-secret");
        assert!(context_action["targetRegistrationId"].is_null());

        // A running action blocks archive and hot reload.
        let err = RegistrationService::new(&db).archive(&plugin.id).unwrap_err();
        assert_eq!(err.code, RegistrationErrorCode::ActiveRuns);
        let mut changed = manifest.clone();
        changed["version"] = json!("1.0.1");
        pkg.write_manifest(&changed);
        assert_eq!(
            host.reload_plugin(&PluginReloadRequest {
                registration_id: plugin.id.clone(),
                trust_confirmed: true,
                approve_authorization_changes: false,
                clear_kv_on_downgrade: false,
            })
            .unwrap_err()
            .code,
            PluginErrorCode::ActiveRuns
        );
        pkg.write_manifest(&manifest);

        // Per-plugin concurrency limit (1..=8, default 4) is enforced atomically.
        host.set_action_concurrency_limit(&plugin.id, Some(1)).unwrap();
        let err = manager
            .start(StartPluginActionRequest::new(&plugin.id, "act", "sidebarPage:main"))
            .unwrap_err();
        assert_eq!(err.code, PluginErrorCode::ConcurrencyLimit);
        host.set_action_concurrency_limit(&plugin.id, Some(4)).unwrap();

        // Wrong kind / undeclared action / payload shape fail before any row is added.
        assert_eq!(
            manager
                .start(StartPluginActionRequest::new(&plugin.id, "missing", "sidebarPage:main"))
                .unwrap_err()
                .code,
            PluginErrorCode::ActionNotFound
        );
        assert_eq!(
            manager
                .start(
                    StartPluginActionRequest::new(&plugin.id, "act", "sidebarPage:main")
                        .with_payload(json!([1, 2, 3]))
                )
                .unwrap_err()
                .code,
            PluginErrorCode::InvalidArgument
        );
        assert_eq!(
            manager
                .start(
                    StartPluginActionRequest::new(&plugin.id, "act", "detailTab:missing-target")
                        .with_payload(json!({}))
                )
                .unwrap_err()
                .code,
            PluginErrorCode::InvalidArgument
        );

        // Cancel flows through the supervisor control; terminal state is cancelled.
        manager.cancel(&run.id).unwrap();
        let done = wait_until(Duration::from_secs(3), || {
            let view = manager.get_run(&run.id).ok()?;
            (view.state != PluginActionState::Running).then_some(view)
        });
        assert_eq!(done.state, PluginActionState::Cancelled);
        assert!(done.cancelled);
        assert!(done.finished_at.is_some());
        assert!(done.duration_ms.is_some());

        // Completed run is listed and results are exposed; archive now succeeds.
        let runs = manager.list_runs(&plugin.id, None).unwrap();
        assert_eq!(runs.len(), 1);
        let reused = manager
            .start(StartPluginActionRequest::new(&plugin.id, "act", "sidebarPage:main"))
            .unwrap();
        executor.release();
        let succeeded = wait_until(Duration::from_secs(3), || {
            let view = manager.get_run(&reused.id).ok()?;
            (view.state != PluginActionState::Running).then_some(view)
        });
        assert_eq!(succeeded.state, PluginActionState::Succeeded);
        assert_eq!(succeeded.exit_code, Some(0));
        assert_eq!(
            succeeded.result.as_ref().unwrap()["results"][0]["message"],
            "ok"
        );
        assert_eq!(succeeded.result.as_ref().unwrap()["uiBlocks"][0]["kind"], "stats");
        RegistrationService::new(&db).archive(&plugin.id).unwrap();

        // Revoking `actions` blocks new runs.
        let pkg2 = plugin_package(
            "home.example.action2",
            "1.0.0",
            &base_plugin_manifest("home.example.action2", "1.0.0"),
        );
        let plugin2 = register(&db, &pkg2);
        host.set_permissions(&plugin2.id, &[], false).unwrap();
        assert_eq!(
            manager
                .start(StartPluginActionRequest::new(
                    &plugin2.id,
                    "act",
                    "sidebarPage:main"
                ))
                .unwrap_err()
                .code,
            PluginErrorCode::PermissionRequired
        );

        // Startup recovery marks orphaned running rows as interrupted.
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO plugin_action_runs
                     (id, registration_id, action_id, slot, package_generation, state,
                      timed_out, cancelled, started_at)
                 VALUES ('orphan', ?1, 'act', 'sidebarPage:main', 1, 'running', 0, 0,
                         '2026-01-01T00:00:00.000Z')",
                params![plugin2.id],
            )?;
            Ok(())
        })
        .unwrap();
        assert_eq!(manager.recover_interrupted_runs().unwrap(), 1);
        assert_eq!(
            manager.get_run("orphan").unwrap().state,
            PluginActionState::Interrupted
        );
    }

    #[test]
    fn plugin_action_failure_outcomes_and_global_failure_accounting() {
        struct FixedExecutor {
            outcome: Mutex<PluginActionOutcome>,
        }
        impl PluginActionExecutor for FixedExecutor {
            fn execute(
                &self,
                _job: PluginActionJob,
                _control: Arc<PluginActionControl>,
            ) -> Result<PluginActionOutcome, PluginActionExecError> {
                Ok(self.outcome.lock().unwrap().clone())
            }
        }
        let db = Arc::new(Database::open_in_memory().unwrap());
        let data_dir = TempPackage::new("action-outcomes");
        let pkg = plugin_package(
            "home.example.outcomes",
            "1.0.0",
            &base_plugin_manifest("home.example.outcomes", "1.0.0"),
        );
        let plugin = register(&db, &pkg);
        let executor = Arc::new(FixedExecutor {
            outcome: Mutex::new(PluginActionOutcome::exited(3)),
        });
        let manager = PluginActionManager::with_executor(
            db.clone(),
            data_dir.root.clone(),
            executor.clone(),
            17890,
        );
        let run = manager
            .start(StartPluginActionRequest::new(
                &plugin.id,
                "act",
                "sidebarPage:main",
            ))
            .unwrap();
        let failed = wait_until(Duration::from_secs(3), || {
            let view = manager.get_run(&run.id).ok()?;
            (view.state != PluginActionState::Running).then_some(view)
        });
        assert_eq!(failed.state, PluginActionState::Failed);
        assert_eq!(failed.exit_code, Some(3));
        assert!(!failed.timed_out);
        assert!(!failed.cancelled);

        let mut timed_out = PluginActionOutcome::exited(0);
        timed_out.timed_out = true;
        *executor.outcome.lock().unwrap() = timed_out;
        let run = manager
            .start(StartPluginActionRequest::new(
                &plugin.id,
                "act",
                "sidebarPage:main",
            ))
            .unwrap();
        let timed = wait_until(Duration::from_secs(3), || {
            let view = manager.get_run(&run.id).ok()?;
            (view.state != PluginActionState::Running).then_some(view)
        });
        assert_eq!(timed.state, PluginActionState::TimedOut);
        assert!(timed.timed_out);

        let multiple = PluginActionOutcome::exited(0);
        *executor.outcome.lock().unwrap() = multiple;
        _ = manager
            .start(StartPluginActionRequest::new(
                &plugin.id,
                "act",
                "sidebarPage:main",
            ))
            .unwrap();
    }

    #[test]
    fn service_bindings_degrade_per_plugin_and_require_shared_confirmation() {
        let db = Arc::new(Database::open_in_memory().unwrap());
        let data_dir = TempPackage::new("binding-data");
        let service_pkg = TempPackage::new("binding-service");
        service_pkg.write_manifest(&service_manifest("home.example.media", "1.5.0"));
        service_pkg.write_file("run.exe", "");
        let service = register_service(&db, &service_pkg);

        let dependency_manifest = |id: &str, max: &str| {
            let mut manifest = base_plugin_manifest(id, "1.0.0");
            manifest["manifestVersion"] = json!(2);
            manifest["permissions"] = json!(["actions", "capabilities"]);
            manifest["serviceDependencies"] = json!([{
                "manifestId": "home.example.media",
                "minVersion": "1.0.0",
                "maxVersionExclusive": max
            }]);
            manifest
        };
        let pkg1 = plugin_package(
            "home.example.plugin-a",
            "1.0.0",
            &dependency_manifest("home.example.plugin-a", "2.0.0"),
        );
        let plugin_a = register(&db, &pkg1);
        let pkg2 = plugin_package(
            "home.example.plugin-b",
            "1.0.0",
            &dependency_manifest("home.example.plugin-b", "1.6.0"),
        );
        let plugin_b = register(&db, &pkg2);
        let host = PluginHostService::new(&db);

        // Declared but unbound dependency reports `unbound` without failing.
        let unbound = host
            .service_dependency_view(&plugin_a.id, "home.example.media", None)
            .unwrap();
        assert_eq!(unbound.state, ServiceDependencyState::Unbound);
        assert!(unbound.service_registration_id.is_none());
        assert_eq!(
            host.service_dependency_view(&plugin_a.id, "home.example.other", None)
                .unwrap_err()
                .code,
            PluginErrorCode::ServiceDependencyNotDeclared
        );
        assert_eq!(
            host.bind_service(&plugin_a.id, "not-a-service")
                .unwrap_err()
                .code,
            PluginErrorCode::ServiceUnavailable
        );

        // Explicit binding confirms the actual service UUID and version bounds.
        let bound = host.bind_service(&plugin_a.id, &service.id).unwrap();
        assert_eq!(bound.state, ServiceDependencyState::Stopped);
        assert_eq!(bound.service_manifest_id, "home.example.media");
        assert_eq!(bound.service_version.as_deref(), Some("1.5.0"));
        assert!(!bound.shared);
        assert!(bound.declared_fingerprint.unwrap().starts_with("sha256:"));

        // Two plugins share the same service instance.
        let bound_b = host.bind_service(&plugin_b.id, &service.id).unwrap();
        assert!(bound_b.shared);
        assert_eq!(
            bound_b.other_plugin_registration_ids,
            vec![plugin_a.id.clone()]
        );
        let bound_a = host
            .service_dependency_view(&plugin_a.id, "home.example.media", None)
            .unwrap();
        assert!(bound_a.shared);
        assert_eq!(
            bound_a.other_plugin_registration_ids,
            vec![plugin_b.id.clone()]
        );

        // Version bump breaks only plugin B's declared bound (1.5 < 1.6 < 1.7 < 2.0).
        db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE registered_scripts SET version = '1.7.0' WHERE id = ?1",
                params![service.id],
            )?;
            Ok(())
        })
        .unwrap();
        let state_a = host
            .service_dependency_view(&plugin_a.id, "home.example.media", None)
            .unwrap();
        assert_eq!(state_a.state, ServiceDependencyState::Stopped);
        let state_b = host
            .service_dependency_view(&plugin_b.id, "home.example.media", None)
            .unwrap();
        assert_eq!(state_b.state, ServiceDependencyState::Incompatible);

        // ACL: trigger-only can start but cannot restart/stop; shared stop/restart
        // requires host confirmation and is reported as a conflict.
        let services = ServiceService::new(db.clone(), &data_dir.root, ServiceComponents::new());
        assert_eq!(
            host.control_bound_service(
                &services,
                &plugin_a.id,
                &service.id,
                BoundServiceAction::Start,
                false,
            )
            .unwrap_err()
            .code,
            PluginErrorCode::PermissionDenied
        );
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO caller_script_permissions
                     (principal_type, principal_id, registration_id, can_read, can_trigger,
                      can_stop, created_at, updated_at)
                 VALUES ('plugin', ?1, ?2, 0, 1, 1, '2026-01-01T00:00:00.000Z',
                         '2026-01-01T00:00:00.000Z')",
                params![plugin_a.id, service.id],
            )?;
            Ok(())
        })
        .unwrap();
        let err = host
            .control_bound_service(
                &services,
                &plugin_a.id,
                &service.id,
                BoundServiceAction::Stop,
                false,
            )
            .unwrap_err();
        assert_eq!(err.code, PluginErrorCode::SharedServiceConfirmationRequired);
        assert_eq!(
            err.detail.unwrap()["otherPluginRegistrationIds"],
            json!([plugin_b.id])
        );
        // Restart also requires stop ACL (trigger-only fails even when confirmed).
        db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE caller_script_permissions SET can_stop = 0
                 WHERE principal_type = 'plugin' AND principal_id = ?1",
                params![plugin_a.id],
            )?;
            Ok(())
        })
        .unwrap();
        assert_eq!(
            host.control_bound_service(
                &services,
                &plugin_a.id,
                &service.id,
                BoundServiceAction::Restart,
                true,
            )
            .unwrap_err()
            .code,
            PluginErrorCode::PermissionDenied
        );
        // Plugin B is version-incompatible: control is disabled regardless of ACL.
        assert_eq!(
            host.control_bound_service(
                &services,
                &plugin_b.id,
                &service.id,
                BoundServiceAction::Start,
                false,
            )
            .unwrap_err()
            .code,
            PluginErrorCode::ServiceVersionIncompatible
        );

        // Reloading plugin A with changed dependency bounds removes the old
        // binding: re-confirmation is required and cannot inherit it.
        let mut changed = dependency_manifest("home.example.plugin-a", "2.1.0");
        changed["serviceDependencies"][0]["minVersion"] = json!("1.0.0");
        pkg1.write_manifest(&changed);
        let reloaded = host
            .reload_plugin(&PluginReloadRequest {
                registration_id: plugin_a.id.clone(),
                trust_confirmed: false,
                approve_authorization_changes: false,
                clear_kv_on_downgrade: false,
            })
            .unwrap();
        assert_eq!(reloaded.removed_service_bindings, 1);
        let after = host
            .service_dependency_view(&plugin_a.id, "home.example.media", None)
            .unwrap();
        assert_eq!(after.state, ServiceDependencyState::Unbound);
        assert_eq!(
            host.control_bound_service(
                &services,
                &plugin_a.id,
                &service.id,
                BoundServiceAction::Start,
                false,
            )
            .unwrap_err()
            .code,
            PluginErrorCode::ServiceBindingNotFound
        );

        // Removing plugin B unbinds only its side; plugin A's binding would
        // remain independent if re-bound.
        host.unbind_service(&plugin_b.id, &service.id).unwrap();
        assert_eq!(
            host.unbind_service(&plugin_b.id, &service.id)
                .unwrap_err()
                .code,
            PluginErrorCode::ServiceBindingNotFound
        );
    }

    #[test]
    fn service_archive_removes_bindings_both_directions_and_rebind_gets_no_legacy() {
        let db = Database::open_in_memory().unwrap();
        let service_pkg = TempPackage::new("archive-service");
        service_pkg.write_manifest(&service_manifest("home.example.archive-svc", "1.0.0"));
        service_pkg.write_file("run.exe", "");
        let service = register_service(&db, &service_pkg);
        let mut manifest = base_plugin_manifest("home.example.archive-plugin", "1.0.0");
        manifest["manifestVersion"] = json!(2);
        manifest["permissions"] = json!(["actions", "capabilities"]);
        manifest["serviceDependencies"] = json!([{"manifestId": "home.example.archive-svc"}]);
        let pkg = plugin_package("home.example.archive-plugin", "1.0.0", &manifest);
        let plugin = register(&db, &pkg);
        let host = PluginHostService::new(&db);
        host.bind_service(&plugin.id, &service.id).unwrap();
        // Archiving the service unbinds the plugin dependency.
        RegistrationService::new(&db)
            .archive(&service.id)
            .unwrap();
        let view = host
            .service_dependency_view(&plugin.id, "home.example.archive-svc", None)
            .unwrap();
        assert_eq!(view.state, ServiceDependencyState::Unbound);
        // Archiving the plugin leaves no binding rows.
        host.bind_service(&plugin.id, &service.id)
            .unwrap_err();
        // Re-register service and bind again, then archive plugin with KV clear option.
        RegistrationService::new(&db)
            .archive(&plugin.id)
            .unwrap();
        let legacy = db
            .read_json(
                "SELECT COUNT(*) AS n FROM service_bindings WHERE plugin_registration_id = ?1",
                &[&plugin.id],
            )
            .unwrap();
        assert_eq!(legacy[0]["n"].as_i64(), Some(0));
    }

    struct OfflineTransport;

    impl HttpTransport for OfflineTransport {
        fn send(&self, _request: &HttpRequest) -> Result<HttpResponse, TransportError> {
            Err(TransportError::Other("offline test transport".to_string()))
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

    fn plugin_test_gateway(db: &Arc<Database>, enabled: bool) -> AiGateway {
        let gateway = AiGateway::new(
            db.clone(),
            Arc::new(crate::application::task_service::SystemClock),
            Arc::new(OfflineTransport),
            Arc::new(PlainProtector),
        );
        gateway
            .update_gateway_settings(GatewaySettings {
                enabled,
                auto_start: false,
                port: 18080,
                listen_host: "127.0.0.1".to_string(),
            })
            .unwrap();
        gateway
    }

    fn enable_plugin_ai_policy(gateway: &AiGateway, registration_id: &str) {
        let mut policy = ScriptAiPolicy::disabled(registration_id);
        policy.enabled = true;
        policy.default_model = Some("fast".to_string());
        policy.allowed_models = vec!["fast".to_string()];
        gateway.save_script_ai_policy(policy).unwrap();
    }

    fn ai_plugin_manifest(id: &str, permissions: &[&str]) -> Value {
        let mut manifest = base_plugin_manifest(id, "1.0.0");
        manifest["permissions"] = json!(permissions);
        manifest
    }

    fn start_ai_fixture(
        db: &Arc<Database>,
        label: &str,
        id: &str,
        permissions: &[&str],
        gateway: AiGateway,
    ) -> (
        TempPackage,
        TempPackage,
        crate::application::registration_service::RegistrationRecord,
        Arc<ControlledExecutor>,
        PluginActionManager,
    ) {
        let pkg = plugin_package(id, "1.0.0", &ai_plugin_manifest(id, permissions));
        let plugin = register(db, &pkg);
        let data_dir = TempPackage::new(label);
        let executor = ControlledExecutor::new(PluginActionOutcome::exited(0));
        let manager = PluginActionManager::with_executor(
            db.clone(),
            data_dir.root.clone(),
            executor.clone(),
            17890,
        )
        .with_ai_gateway(gateway);
        (pkg, data_dir, plugin, executor, manager)
    }

    #[test]
    fn plugin_action_injects_run_scoped_ai_token_and_revokes_on_exit_and_cancel() {
        let db = Arc::new(Database::open_in_memory().unwrap());
        let data_dir = TempPackage::new("action-ai-data");
        let pkg = plugin_package(
            "home.example.ai",
            "1.0.0",
            &ai_plugin_manifest("home.example.ai", &["actions", "ai.gateway"]),
        );
        let plugin = register(&db, &pkg);
        let gateway = plugin_test_gateway(&db, true);
        enable_plugin_ai_policy(&gateway, &plugin.id);
        let executor = ControlledExecutor::new(PluginActionOutcome::exited(0));
        let manager = PluginActionManager::with_executor(
            db.clone(),
            data_dir.root.clone(),
            executor.clone(),
            17890,
        )
        .with_ai_gateway(gateway.clone());

        let run = manager
            .start(StartPluginActionRequest::new(
                &plugin.id,
                "act",
                "sidebarPage:main",
            ))
            .unwrap();
        wait_until(Duration::from_secs(3), || {
            (executor.started_count() == 1).then_some(())
        });
        let environment = executor.saw_environment.lock().unwrap().clone().unwrap();
        let token = environment
            .get("PM_AI_TOKEN")
            .cloned()
            .expect("PM_AI_TOKEN must be injected for enabled policy + permission");
        assert!(token.starts_with("pmai_"));
        assert_eq!(
            environment.get("PM_AI_BASE_URL").map(String::as_str),
            Some("http://127.0.0.1:18080/v1")
        );
        assert_eq!(
            environment.get("PM_AI_DEFAULT_MODEL").map(String::as_str),
            Some("fast")
        );
        let context = executor.saw_context.lock().unwrap().clone().unwrap();
        assert_eq!(context["aiGateway"]["baseUrl"], "http://127.0.0.1:18080/v1");
        assert_eq!(context["aiGateway"]["allowedModels"], json!(["fast"]));
        assert!(!context.to_string().contains(&token));
        assert_eq!(gateway.active_run_token_count(), 1);
        gateway
            .authenticate_bearer(&token, GatewayEntryType::AiProxy)
            .unwrap();

        // Cooperative cancel revokes the run-scoped token as soon as it lands.
        manager.cancel(&run.id).unwrap();
        wait_until(Duration::from_secs(3), || {
            (gateway.active_run_token_count() == 0).then_some(())
        });
        assert_eq!(
            gateway
                .authenticate_bearer(&token, GatewayEntryType::AiProxy)
                .unwrap_err()
                .detail
                .as_deref(),
            Some("token_revoked")
        );
        let cancelled = wait_until(Duration::from_secs(3), || {
            let view = manager.get_run(&run.id).ok()?;
            (view.state != PluginActionState::Running).then_some(view)
        });
        assert_eq!(cancelled.state, PluginActionState::Cancelled);

        // Normal completion also revokes its token.
        executor.release();
        let second = manager
            .start(StartPluginActionRequest::new(
                &plugin.id,
                "act",
                "sidebarPage:main",
            ))
            .unwrap();
        let finished = wait_until(Duration::from_secs(3), || {
            let view = manager.get_run(&second.id).ok()?;
            (view.state != PluginActionState::Running).then_some(view)
        });
        assert_eq!(finished.state, PluginActionState::Succeeded);
        wait_until(Duration::from_secs(3), || {
            (gateway.active_run_token_count() == 0).then_some(())
        });
    }

    #[test]
    fn plugin_action_gateway_injection_requires_gateway_policy_and_manifest_permission() {
        let db = Arc::new(Database::open_in_memory().unwrap());

        // Gateway disabled: manifest permission + enabled policy still inject nothing.
        let disabled_gateway = plugin_test_gateway(&db, false);
        let (_pkg_disabled, _data_disabled, plugin, executor, manager) = start_ai_fixture(
            &db,
            "ai-disabled",
            "home.example.ai.disabled",
            &["actions", "ai.gateway"],
            disabled_gateway.clone(),
        );
        enable_plugin_ai_policy(&disabled_gateway, &plugin.id);
        manager
            .start(StartPluginActionRequest::new(
                &plugin.id,
                "act",
                "sidebarPage:main",
            ))
            .unwrap();
        wait_until(Duration::from_secs(3), || {
            (executor.started_count() == 1).then_some(())
        });
        let env = executor.saw_environment.lock().unwrap().clone().unwrap();
        assert!(!env.contains_key("PM_AI_TOKEN"));
        assert!(!env.contains_key("PM_AI_BASE_URL"));
        let ctx = executor.saw_context.lock().unwrap().clone().unwrap();
        assert!(ctx.get("aiGateway").is_none());
        executor.release();

        // Missing ScriptAiPolicy: nothing injected.
        let gateway = plugin_test_gateway(&db, true);
        let (_pkg_no_policy, _data_no_policy, plugin, executor, manager) = start_ai_fixture(
            &db,
            "ai-no-policy",
            "home.example.ai.no-policy",
            &["actions", "ai.gateway"],
            gateway.clone(),
        );
        manager
            .start(StartPluginActionRequest::new(
                &plugin.id,
                "act",
                "sidebarPage:main",
            ))
            .unwrap();
        wait_until(Duration::from_secs(3), || {
            (executor.started_count() == 1).then_some(())
        });
        assert!(!executor
            .saw_environment
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .contains_key("PM_AI_TOKEN"));
        executor.release();

        // Manifest lacks ai.gateway permission: even with policy+gateway, no token.
        let (_pkg_no_permission, _data_no_permission, plugin, executor, manager) = start_ai_fixture(
            &db,
            "ai-no-permission",
            "home.example.ai.no-perm",
            &["actions"],
            gateway.clone(),
        );
        enable_plugin_ai_policy(&gateway, &plugin.id);
        manager
            .start(StartPluginActionRequest::new(
                &plugin.id,
                "act",
                "sidebarPage:main",
            ))
            .unwrap();
        wait_until(Duration::from_secs(3), || {
            (executor.started_count() == 1).then_some(())
        });
        assert!(!executor
            .saw_environment
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .contains_key("PM_AI_TOKEN"));
        assert_eq!(gateway.active_run_token_count(), 0);
        executor.release();
    }

    #[test]
    fn plugin_action_request_shutdown_cancels_runs_and_revokes_tokens() {
        let db = Arc::new(Database::open_in_memory().unwrap());
        let gateway = plugin_test_gateway(&db, true);
        let (_pkg, _data, plugin, executor, manager) = start_ai_fixture(
            &db,
            "ai-shutdown",
            "home.example.ai.shutdown",
            &["actions", "ai.gateway"],
            gateway.clone(),
        );
        enable_plugin_ai_policy(&gateway, &plugin.id);
        let run = manager
            .start(StartPluginActionRequest::new(
                &plugin.id,
                "act",
                "sidebarPage:main",
            ))
            .unwrap();
        wait_until(Duration::from_secs(3), || {
            (executor.started_count() == 1).then_some(())
        });
        assert_eq!(gateway.active_run_token_count(), 1);
        manager.request_shutdown();
        assert_eq!(gateway.active_run_token_count(), 0);
        let cancelled = wait_until(Duration::from_secs(3), || {
            let view = manager.get_run(&run.id).ok()?;
            (view.state != PluginActionState::Running).then_some(view)
        });
        assert_eq!(cancelled.state, PluginActionState::Cancelled);
    }

    #[test]
    fn plugin_action_terminal_events_cover_four_states_and_optional_sink() {
        let db = Arc::new(Database::open_in_memory().unwrap());
        let data_dir = TempPackage::new("action-events-data");
        let manifest = base_plugin_manifest("home.example.action-events", "1.0.0");
        let pkg = plugin_package("home.example.action-events", "1.0.0", &manifest);
        let plugin = register(&db, &pkg);
        let executor = ControlledExecutor::new(PluginActionOutcome::exited(0));
        let events: Arc<Mutex<Vec<PluginActionTerminalEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&events);
        let manager = PluginActionManager::with_executor(
            db.clone(),
            data_dir.root.clone(),
            executor.clone(),
            17890,
        )
        .with_event_sink(Arc::new(move |event| {
            captured
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(event);
        }));
        let wait_events = |expected: usize| -> Vec<PluginActionTerminalEvent> {
            wait_until(Duration::from_secs(3), || {
                let snapshot = events
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                (snapshot.len() >= expected).then_some(snapshot)
            })
        };
        let start_action = || {
            manager
                .start(StartPluginActionRequest::new(
                    &plugin.id,
                    "act",
                    "sidebarPage:main",
                ))
                .unwrap()
        };
        let wait_started = |count: usize| {
            wait_until(Duration::from_secs(3), || {
                (executor.started_count() == count).then_some(())
            })
        };
        let wait_terminal = |run_id: &str| {
            wait_until(Duration::from_secs(3), || {
                let view = manager.get_run(run_id).ok()?;
                (view.state != PluginActionState::Running).then_some(view)
            })
        };

        // 1. succeeded
        let succeeded_run = start_action();
        wait_started(1);
        executor.release();
        let succeeded_view = wait_terminal(&succeeded_run.id);
        assert_eq!(succeeded_view.state, PluginActionState::Succeeded);
        let first = wait_events(1);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].registration_id, plugin.id);
        assert_eq!(first[0].run_id, succeeded_run.id);
        assert_eq!(first[0].status, "succeeded");
        assert_eq!(first[0].exit_code, Some(0));
        assert_eq!(first[0].error_message, None);
        assert_eq!(
            Some(first[0].finished_at.clone()),
            succeeded_view.finished_at.clone()
        );
        // Wire shape contract (camelCase keys).
        let payload = serde_json::to_value(&first[0]).unwrap();
        for key in [
            "registrationId",
            "runId",
            "status",
            "exitCode",
            "errorMessage",
            "finishedAt",
        ] {
            assert!(payload.get(key).is_some(), "missing event field {key}");
        }

        // 2. failed
        *executor.outcome.lock().unwrap() = PluginActionOutcome::failed("boom");
        let failed_run = start_action();
        wait_started(2);
        let failed_view = wait_terminal(&failed_run.id);
        assert_eq!(failed_view.state, PluginActionState::Failed);
        let after_failed = wait_events(2);
        assert_eq!(after_failed.len(), 2);
        assert_eq!(after_failed[1].run_id, failed_run.id);
        assert_eq!(after_failed[1].status, "failed");
        assert_eq!(after_failed[1].exit_code, None);
        assert_eq!(after_failed[1].error_message.as_deref(), Some("boom"));
        assert_eq!(after_failed[1].finished_at, failed_view.finished_at.unwrap());

        // 3. cancelled (hold the executor gate closed so cancel lands first)
        *executor.outcome.lock().unwrap() = PluginActionOutcome::exited(0);
        *executor.gate.0.lock().unwrap() = false;
        let cancelled_run = start_action();
        wait_started(3);
        manager.cancel(&cancelled_run.id).unwrap();
        let cancelled_view = wait_terminal(&cancelled_run.id);
        assert_eq!(cancelled_view.state, PluginActionState::Cancelled);
        let after_cancelled = wait_events(3);
        assert_eq!(after_cancelled.len(), 3);
        assert_eq!(after_cancelled[2].run_id, cancelled_run.id);
        assert_eq!(after_cancelled[2].status, "cancelled");
        assert_eq!(
            after_cancelled[2].finished_at,
            cancelled_view.finished_at.unwrap()
        );

        // 4. timeout
        let mut timed_out = PluginActionOutcome::exited(0);
        timed_out.timed_out = true;
        *executor.outcome.lock().unwrap() = timed_out;
        executor.release();
        let timeout_run = start_action();
        wait_started(4);
        let timeout_view = wait_terminal(&timeout_run.id);
        assert_eq!(timeout_view.state, PluginActionState::TimedOut);
        let after_timeout = wait_events(4);
        assert_eq!(after_timeout.len(), 4);
        assert_eq!(after_timeout[3].run_id, timeout_run.id);
        assert_eq!(after_timeout[3].status, "timeout");
        assert_eq!(after_timeout[3].exit_code, Some(0));
        assert_eq!(after_timeout[3].error_message, None);
        assert_eq!(
            after_timeout[3].finished_at,
            timeout_view.finished_at.unwrap()
        );

        // Without a sink (cleared hook) runs behave identically and emit nothing.
        manager.clear_event_sink();
        *executor.outcome.lock().unwrap() = PluginActionOutcome::exited(0);
        let unsunk_run = start_action();
        wait_started(5);
        let unsunk_view = wait_terminal(&unsunk_run.id);
        assert_eq!(unsunk_view.state, PluginActionState::Succeeded);
        std::thread::sleep(Duration::from_millis(100));
        let total = events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len();
        assert_eq!(total, 4, "exactly one terminal event per sunk run");
        assert_eq!(
            manager.get_run(&unsunk_run.id).unwrap().state,
            PluginActionState::Succeeded
        );
    }
}
