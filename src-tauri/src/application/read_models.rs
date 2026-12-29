//! Read-side application models for the Tauri IPC bridge (doc/02 §8.3,
//! doc/04 §4). Every DTO in this module is plain serializable data produced
//! from a read-only SQLite view (`Database::read_json`) plus the global
//! read-model revision; no DTO can write state except the two explicit
//! appearance / notification-cursor helpers at the bottom, which go through
//! `Database::with_write_txn` and therefore bump the revision atomically.
//!
//! Anything the storage layer does not record yet (plugin contributions,
//! AI policies, scheduled inputs, gateway listeners, structured UI blocks)
//! is reported honestly as an empty collection / `None` — never fabricated.

#![allow(dead_code)]

use crate::application::plugins::{
    ContributionSlotView, ContributionsView, EnabledSlots, PluginSlotKind,
};
use crate::application::task_service::{ProgressInfo, StageInfo};
use crate::domain::schedule::ScheduleSpec;
use crate::domain::service_state::ServiceState;
use crate::domain::types::{AttemptState, ExecutionState, FailureReason, OverlapPolicy};
use crate::infrastructure::db::{now_rfc3339, Database, DbError, ReadRow};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::Path;
use std::sync::Arc;

pub const DEFAULT_ACTIVITY_PAGE_LIMIT: u32 = 50;
pub const MAX_ACTIVITY_PAGE_LIMIT: u32 = 200;
pub const DEFAULT_NOTIFICATION_PAGE_LIMIT: u32 = 50;
pub const MAX_NOTIFICATION_PAGE_LIMIT: u32 = 200;
pub const DEFAULT_SEARCH_LIMIT: u32 = 20;
pub const MAX_SEARCH_LIMIT: u32 = 50;
pub const MAX_SEARCH_QUERY_CHARS: usize = 200;

/// Internal `settings` key holding the high-water mark (activity id) up to
/// which desktop notifications have been marked read. This is an internal
/// cursor: configuration export MUST exclude it (doc/02 §16).
pub const NOTIFICATION_READ_CURSOR_KEY: &str = "notification_read_through_id";

pub const DEFAULT_THEME: &str = "system";
pub const DEFAULT_PREFERRED_LIGHT_THEME: &str = "notion-linear";
pub const DEFAULT_PREFERRED_DARK_THEME: &str = "cyberpunk-2077";
pub const DEFAULT_DENSITY: &str = "comfortable";

/// Built-in theme preferences accepted by `update_appearance_settings`.
/// Plugin themes (`plugin:<manifestId>:<themeId>`) are additionally accepted
/// when they resolve to an enabled theme of a live registered plugin.
pub const BUILT_IN_THEMES: [&str; 3] = ["system", "notion-linear", "cyberpunk-2077"];
/// Concrete built-in themes accepted for the light/dark preferred slots
/// (plugin themes are validated against their declared appearance).
pub const BUILT_IN_PREFERRED_THEMES: [&str; 2] = ["notion-linear", "cyberpunk-2077"];
pub const DENSITIES: [&str; 2] = ["comfortable", "compact"];

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadModelErrorCode {
    Validation,
    NotFound,
    Storage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadModelError {
    pub code: ReadModelErrorCode,
    pub message: String,
}

impl ReadModelError {
    pub fn validation(message: impl Into<String>) -> Self {
        Self {
            code: ReadModelErrorCode::Validation,
            message: message.into(),
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self {
            code: ReadModelErrorCode::NotFound,
            message: message.into(),
        }
    }

    pub fn storage(message: impl Into<String>) -> Self {
        Self {
            code: ReadModelErrorCode::Storage,
            message: message.into(),
        }
    }
}

impl fmt::Display for ReadModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for ReadModelError {}

impl From<DbError> for ReadModelError {
    fn from(error: DbError) -> Self {
        Self::storage(error.to_string())
    }
}

// ---------------------------------------------------------------------------
// Shared small DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AllowedAction {
    pub action: String,
    pub allowed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl AllowedAction {
    pub fn allowed(action: impl Into<String>) -> Self {
        Self {
            action: action.into(),
            allowed: true,
            reason: None,
        }
    }

    pub fn denied(action: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            action: action.into(),
            allowed: false,
            reason: Some(reason.into()),
        }
    }
}

/// Backend-computed main status dot (doc/04 §3.4): the first matching
/// condition wins, in the order `unavailable → stopping → running → waiting
/// → attention → idle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SummaryKind {
    Unavailable,
    Stopping,
    Running,
    Waiting,
    Attention,
    Idle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ReadyLinkDto {
    pub label: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ReadyDetailsRaw {
    #[serde(default)]
    url: String,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    links: Vec<ReadyLinkDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskPolicyDto {
    pub timeout_seconds: Option<u64>,
    pub max_retries: u32,
    pub retry_interval_seconds: u64,
    pub stop_grace_seconds: u64,
    pub overlap_policy: OverlapPolicy,
    pub max_parallel_executions: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServicePolicyDto {
    pub auto_start: bool,
    pub ready_timeout_seconds: u64,
    pub max_restarts: u32,
    pub restart_backoff_seconds: Vec<u64>,
    pub auto_restart_enabled: bool,
    pub stable_reset_seconds: u64,
    pub stop_grace_seconds: u64,
}

// ---------------------------------------------------------------------------
// Shell navigation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NavigationItem {
    pub id: String,
    pub kind: String,
    pub manifest_id: String,
    pub name: String,
    pub available: bool,
    pub summary_kind: SummaryKind,
    /// Active executions (tasks) or 1 for a running-like service session.
    pub active_count: u32,
    pub queued: bool,
    pub attention: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginSidebarEntry {
    pub registration_id: String,
    pub view_id: String,
    pub title: String,
    pub icon: Option<String>,
    pub order: Option<i64>,
    pub available: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GatewayNavStatus {
    Ready,
    Idle,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayNavSummary {
    pub status: GatewayNavStatus,
    pub active_alerts: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellNavigationSnapshot {
    pub revision: i64,
    pub items: Vec<NavigationItem>,
    pub plugin_sidebar_entries: Vec<PluginSidebarEntry>,
    pub gateway_nav: GatewayNavSummary,
    pub unread_notification_count: u32,
    pub latest_notification_id: Option<i64>,
}

// ---------------------------------------------------------------------------
// Dashboard
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionCard {
    pub execution_id: String,
    pub request_id: String,
    pub registration_id: String,
    pub status: ExecutionState,
    pub attempt: u32,
    pub run_id: Option<String>,
    pub trigger_type: Option<String>,
    pub principal_type: Option<String>,
    pub principal_id: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub next_retry_at: Option<String>,
    pub exit_code: Option<i64>,
    pub failure_reason: Option<FailureReason>,
    /// Redacted request digest: key names only, never raw input values.
    pub inputs_summary: Option<String>,
    pub stage: Option<StageInfo>,
    pub progress: Option<ProgressInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TaskSchedule {
    pub schedule_id: Option<String>,
    pub spec: Option<ScheduleSpec>,
    pub enabled: bool,
    pub last_occurrence_utc: Option<String>,
    pub next_occurrence_utc: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleSummary {
    pub schedule_id: String,
    pub registration_id: String,
    pub task_name: String,
    pub spec: ScheduleSpec,
    pub enabled: bool,
    pub next_occurrence_utc: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardService {
    pub registration_id: String,
    pub name: String,
    pub summary_kind: SummaryKind,
    pub state: ServiceState,
    pub session_id: Option<String>,
    pub pid: Option<i64>,
    pub started_at: Option<String>,
    pub ready_url: Option<String>,
    pub ready_links: Vec<ReadyLinkDto>,
    pub restart_attempt: u32,
    pub restart_budget_used: u32,
    pub remaining_restarts: u32,
    pub next_restart_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardSummary {
    pub active_task_count: u32,
    pub active_execution_count: u32,
    pub ready_service_count: u32,
    pub attention_count: u32,
    pub next_scheduled_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardSnapshot {
    pub revision: i64,
    pub summary: DashboardSummary,
    pub active_executions: Vec<ExecutionCard>,
    pub services: Vec<DashboardService>,
    pub next_scheduled: Vec<ScheduleSummary>,
    pub recent_activity: Vec<ActivityItem>,
    /// Plugin overview widgets: no plugin contribution storage yet.
    pub dashboard_widgets: Vec<Value>,
}

// ---------------------------------------------------------------------------
// Activity
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityCategory {
    Task,
    Service,
    Plugin,
    Gateway,
    Notify,
    Protocol,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivitySeverity {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityItem {
    pub id: i64,
    pub category: ActivityCategory,
    pub severity: ActivitySeverity,
    pub entity_type: String,
    pub entity_id: String,
    pub registration_id: Option<String>,
    pub kind: String,
    pub message: String,
    pub created_at: String,
    pub navigate_to: Option<String>,
    pub payload: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ActivityQuery {
    pub category: Option<ActivityCategory>,
    pub severity: Option<ActivitySeverity>,
    /// Inclusive lower bound on `createdAt` (RFC 3339 UTC string).
    pub from: Option<String>,
    /// Inclusive upper bound on `createdAt` (RFC 3339 UTC string).
    pub to: Option<String>,
    /// Cursor: only activities with `id < beforeId` are returned.
    pub before_id: Option<i64>,
    pub limit: Option<u32>,
    #[serde(default)]
    pub include_removed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityPage {
    pub revision: i64,
    pub items: Vec<ActivityItem>,
    pub next_cursor: Option<i64>,
    pub unread_notifications: u32,
    pub latest_notification_id: Option<i64>,
}

/// Read-only archived registration snapshot (`registered_scripts` row with
/// `removed_at IS NOT NULL`) plus one page of its related activities. Display
/// metadata comes from the archived row itself and its stored manifest
/// (`icon` / `description`); no speculative values are produced.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchivedRegistrationDetail {
    pub revision: i64,
    pub registration_id: String,
    pub name: String,
    pub kind: String,
    pub manifest_id: String,
    pub version: Option<String>,
    pub path: String,
    pub removed_at: String,
    pub icon: Option<String>,
    pub description: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub activities: Vec<ActivityItem>,
    pub next_cursor: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationReadState {
    pub revision: i64,
    pub read_through_id: i64,
    pub unread_notification_count: u32,
    pub latest_notification_id: Option<i64>,
}

// ---------------------------------------------------------------------------
// Notification centre / global search
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct NotificationQuery {
    /// Cursor: only notification activities with `id < beforeId` are returned.
    pub before_id: Option<i64>,
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationItem {
    pub id: i64,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub level: ActivitySeverity,
    pub created_at: String,
    pub read: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationPage {
    pub revision: i64,
    pub items: Vec<NotificationItem>,
    pub next_cursor: Option<i64>,
    pub unread_count: u32,
    pub latest_notification_id: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellSearchResult {
    pub id: String,
    /// `registration`, `pluginPage` or `activity` (model aliases and external
    /// callers are not persisted by the backend yet and are never fabricated).
    pub category: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellSearchResponse {
    pub query: String,
    pub results: Vec<ShellSearchResult>,
    pub truncated: bool,
}

// ---------------------------------------------------------------------------
// Task detail
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedRequestCard {
    pub request_id: String,
    pub registration_id: String,
    pub queued_at: String,
    pub trigger_type: String,
    pub principal_type: String,
    pub principal_id: String,
    pub inputs_summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionResultDto {
    pub execution_id: String,
    pub request_id: String,
    pub status: ExecutionState,
    pub attempt: u32,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub exit_code: Option<i64>,
    pub failure_reason: Option<FailureReason>,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDetail {
    pub revision: i64,
    pub registration_id: String,
    pub task_definition_id: String,
    pub kind: String,
    pub manifest_id: String,
    pub name: String,
    pub version: Option<String>,
    pub package_path: String,
    pub available: bool,
    pub trusted: bool,
    pub summary_kind: SummaryKind,
    pub policy: TaskPolicyDto,
    /// Manifest `inputs[]` spec objects in declaration order (raw, validated
    /// at registration). Empty when the manifest declares no inputs.
    pub input_specs: Vec<Value>,
    pub schedule: TaskSchedule,
    pub active_executions: Vec<ExecutionCard>,
    pub queued_one: Option<QueuedRequestCard>,
    pub next_retry_at: Option<String>,
    pub recent_result: Option<ExecutionResultDto>,
    /// Not persisted in the v1.3 schema yet (future `last_manual_inputs_json`).
    pub last_manual_inputs: Option<Value>,
    /// Not persisted in the v1.3 schema yet (future `scheduled_inputs_json`).
    pub scheduled_inputs: Option<Value>,
    /// Script AI gateway policy: phase 4.2+.
    pub ai_policy: Option<Value>,
    /// Future `allowed_input_roots_json`.
    pub allowed_input_roots: Vec<String>,
    /// Plugin detail tabs mounted on this task: no plugin contribution
    /// storage/Host yet.
    pub contributed_tabs: Vec<Value>,
    pub contributed_actions: Vec<Value>,
    pub allowed_actions: Vec<AllowedAction>,
}

// ---------------------------------------------------------------------------
// Execution detail
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttemptDto {
    pub attempt_id: String,
    /// Alias of `attempt_id` for the run-scoped APIs.
    pub run_id: String,
    pub attempt_no: u32,
    pub state: AttemptState,
    pub exit_code: Option<i64>,
    pub failure_reason: Option<FailureReason>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    /// Whether the per-attempt log file still exists on disk.
    pub log_available: bool,
    pub summary: Option<String>,
    pub results_truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactDto {
    pub id: String,
    pub run_id: Option<String>,
    pub kind: String,
    pub path: String,
    pub label: Option<String>,
    pub description: Option<String>,
    pub available: bool,
    pub truncated: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StructuredEventDto {
    pub id: i64,
    pub seq: i64,
    pub event_type: String,
    pub payload: Value,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionDetail {
    pub revision: i64,
    pub execution: ExecutionCard,
    pub task_name: String,
    pub registration_id: String,
    pub attempts: Vec<AttemptDto>,
    pub artifacts: Vec<ArtifactDto>,
    pub structured_events: Vec<StructuredEventDto>,
    /// PMSP 1.2 declarative `ui.blocks` results: not persisted yet.
    pub ui_blocks: Vec<Value>,
    /// Protocol warnings tied to this execution: not persisted yet.
    pub protocol_warnings: Vec<Value>,
}

// ---------------------------------------------------------------------------
// Service detail
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryChainDto {
    pub chain_id: String,
    /// `active | waiting_restart | restart_failed | cancelled`
    pub state: String,
    pub restart_attempt: u32,
    pub restart_budget_used: u32,
    pub next_restart_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceSessionDto {
    pub session_id: String,
    pub state: ServiceState,
    pub trigger_type: String,
    pub caller_id: Option<String>,
    pub pid: Option<i64>,
    pub started_at: Option<String>,
    pub ready_at: Option<String>,
    pub finished_at: Option<String>,
    pub exit_code: Option<i64>,
    pub summary: Option<String>,
    pub recovery_chain_id: Option<String>,
    pub ready_url: Option<String>,
    pub ready_message: Option<String>,
    pub ready_links: Vec<ReadyLinkDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceDetail {
    pub revision: i64,
    pub registration_id: String,
    pub service_definition_id: String,
    pub kind: String,
    pub manifest_id: String,
    pub name: String,
    pub version: Option<String>,
    pub package_path: String,
    pub available: bool,
    pub trusted: bool,
    pub summary_kind: SummaryKind,
    pub state: ServiceState,
    pub policy: ServicePolicyDto,
    pub current_session: Option<ServiceSessionDto>,
    pub last_session: Option<ServiceSessionDto>,
    pub recent_sessions: Vec<ServiceSessionDto>,
    pub recovery_chain: Option<RecoveryChainDto>,
    pub restart_attempt: u32,
    pub restart_budget_used: u32,
    pub remaining_restarts: u32,
    pub next_restart_at: Option<String>,
    pub ready_url: Option<String>,
    pub ready_message: Option<String>,
    pub ready_links: Vec<ReadyLinkDto>,
    /// Script AI gateway policy: phase 4.2+.
    pub ai_policy: Option<Value>,
    pub contributed_tabs: Vec<Value>,
    pub contributed_actions: Vec<Value>,
    pub allowed_actions: Vec<AllowedAction>,
}

// ---------------------------------------------------------------------------
// Appearance settings
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppearanceSettings {
    pub revision: i64,
    pub theme: String,
    pub preferred_light_theme: String,
    pub preferred_dark_theme: String,
    pub density: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateAppearanceSettingsRequest {
    pub theme: Option<String>,
    pub preferred_light_theme: Option<String>,
    pub preferred_dark_theme: Option<String>,
    pub density: Option<String>,
}

// ---------------------------------------------------------------------------
// Row helpers
// ---------------------------------------------------------------------------

fn opt_text(row: &ReadRow, key: &str) -> Option<String> {
    row.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn text_or(row: &ReadRow, key: &str) -> String {
    opt_text(row, key).unwrap_or_default()
}

fn opt_int(row: &ReadRow, key: &str) -> Option<i64> {
    row.get(key).and_then(Value::as_i64)
}

fn flag(row: &ReadRow, key: &str) -> bool {
    opt_int(row, key).unwrap_or(0) != 0
}

fn parse_stored<T: serde::de::DeserializeOwned>(raw: &str) -> Result<T, ReadModelError> {
    serde_json::from_value(Value::String(raw.to_string()))
        .map_err(|error| ReadModelError::storage(format!("invalid stored enum value `{raw}`: {error}")))
}

fn parse_opt_failure(raw: Option<String>) -> Result<Option<FailureReason>, ReadModelError> {
    match raw {
        Some(value) => Ok(Some(parse_stored(&value)?)),
        None => Ok(None),
    }
}

fn u32_from(value: i64) -> u32 {
    u32::try_from(value.max(0)).unwrap_or(u32::MAX)
}

fn parse_ready(raw: Option<&str>) -> Option<(Option<String>, Option<String>, Vec<ReadyLinkDto>)> {
    let raw = raw?;
    let details: ReadyDetailsRaw = serde_json::from_str(raw).ok()?;
    let url = Some(details.url).filter(|url| !url.is_empty());
    if url.is_none() && details.links.is_empty() {
        return None;
    }
    Some((url, details.message, details.links))
}

// ---------------------------------------------------------------------------
// ReadModels
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct ReadModels {
    db: Arc<Database>,
}

impl ReadModels {
    pub fn new(db: Arc<Database>) -> Self {
        Self { db }
    }

    pub fn database(&self) -> Arc<Database> {
        self.db.clone()
    }

    // -- Shell navigation ---------------------------------------------------

    pub fn shell_navigation(&self) -> Result<ShellNavigationSnapshot, ReadModelError> {
        // Local gateway listener state is projected by the Tauri layer through
        // `shell_navigation_with_gateway`; the pure read model keeps an honest
        // idle placeholder when no runtime listener is available.
        self.shell_navigation_with_gateway(GatewayNavSummary {
            status: GatewayNavStatus::Idle,
            active_alerts: 0,
        })
    }

    pub fn shell_navigation_with_gateway(
        &self,
        gateway_nav: GatewayNavSummary,
    ) -> Result<ShellNavigationSnapshot, ReadModelError> {
        let items = self.navigation_items()?;
        let plugin_sidebar_entries = self.plugin_sidebar_entries()?;
        let (unread, latest) = self.notification_stats()?;
        let revision = self.db.current_revision()?;
        Ok(ShellNavigationSnapshot {
            revision,
            items,
            plugin_sidebar_entries,
            gateway_nav,
            unread_notification_count: u32_from(unread),
            latest_notification_id: latest,
        })
    }

    fn plugin_contribution_rows(&self) -> Result<Vec<ReadRow>, ReadModelError> {
        Ok(self.db.read_json(
            "SELECT id, manifest_id, name, trusted, available, contributions_json,
                    enabled_slots_json, widget_order_json
             FROM registered_scripts
             WHERE removed_at IS NULL AND contributions_json IS NOT NULL
             ORDER BY name COLLATE NOCASE, id",
            &[],
        )?)
    }

    fn plugin_sidebar_entries(&self) -> Result<Vec<PluginSidebarEntry>, ReadModelError> {
        let mut entries: Vec<(i64, String, String, usize, PluginSidebarEntry)> = Vec::new();
        for row in self.plugin_contribution_rows()? {
            let registration_id = text_or(&row, "id");
            let name = text_or(&row, "name");
            let trusted = flag(&row, "trusted");
            let available = flag(&row, "available");
            let Some(contributions) = opt_text(&row, "contributions_json")
                .and_then(|raw| serde_json::from_str::<ContributionsView>(&raw).ok())
            else {
                continue;
            };
            let enabled = opt_text(&row, "enabled_slots_json")
                .and_then(|raw| serde_json::from_str::<EnabledSlots>(&raw).ok());
            for (index, slot) in contributions.sidebar_pages.iter().enumerate() {
                if !slot_enabled(&enabled, PluginSlotKind::SidebarPages, &slot.id) {
                    continue;
                }
                let title = slot
                    .title
                    .clone()
                    .or_else(|| slot.label.clone())
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or_else(|| slot.id.clone());
                let order = slot.order.map(i64::from);
                entries.push((
                    order.unwrap_or(0),
                    name.to_lowercase(),
                    registration_id.clone(),
                    index,
                    PluginSidebarEntry {
                        registration_id: registration_id.clone(),
                        view_id: slot.id.clone(),
                        title,
                        icon: slot.icon.clone(),
                        order,
                        available: trusted && available,
                    },
                ));
            }
        }
        entries.sort_by(|left, right| {
            (left.0, &left.1, &left.2, left.3).cmp(&(right.0, &right.1, &right.2, right.3))
        });
        Ok(entries.into_iter().map(|(_, _, _, _, entry)| entry).collect())
    }

    fn dashboard_widgets(&self) -> Result<Vec<Value>, ReadModelError> {
        let mut widgets = Vec::new();
        for row in self.plugin_contribution_rows()? {
            if !flag(&row, "trusted") || !flag(&row, "available") {
                continue;
            }
            let registration_id = text_or(&row, "id");
            let manifest_id = text_or(&row, "manifest_id");
            let plugin_name = text_or(&row, "name");
            let Some(contributions) = opt_text(&row, "contributions_json")
                .and_then(|raw| serde_json::from_str::<ContributionsView>(&raw).ok())
            else {
                continue;
            };
            let enabled = opt_text(&row, "enabled_slots_json")
                .and_then(|raw| serde_json::from_str::<EnabledSlots>(&raw).ok());
            let declared: Vec<&ContributionSlotView> =
                contributions.dashboard_widgets.iter().collect();
            let declared_ids: Vec<String> = declared.iter().map(|slot| slot.id.clone()).collect();
            let mut ordered_ids = opt_text(&row, "widget_order_json")
                .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
                .unwrap_or_default();
            ordered_ids.retain(|id| declared_ids.iter().any(|declared| declared == id));
            for id in &declared_ids {
                if !ordered_ids.contains(id) {
                    ordered_ids.push(id.clone());
                }
            }
            for id in ordered_ids {
                let Some(slot) = declared.iter().find(|slot| slot.id == id) else {
                    continue;
                };
                if !slot_enabled(&enabled, PluginSlotKind::DashboardWidgets, &slot.id) {
                    continue;
                }
                widgets.push(serde_json::json!({
                    "registrationId": registration_id,
                    "manifestId": manifest_id,
                    "pluginName": plugin_name,
                    "slotId": slot.id,
                    "title": slot.title.clone().or_else(|| slot.label.clone()).unwrap_or_else(|| slot.id.clone()),
                    "size": slot.size,
                    "renderer": slot.renderer,
                    "source": slot.source,
                    "entry": slot.entry,
                    "actionId": slot.action_id,
                    "refreshSeconds": slot.refresh_seconds,
                    "available": true,
                }));
            }
        }
        Ok(widgets)
    }

    fn navigation_items(&self) -> Result<Vec<NavigationItem>, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT r.id AS id, r.manifest_id AS manifest_id, r.kind AS kind,
                    r.name AS name, r.trusted AS trusted, r.available AS available,
                    t.id AS task_definition_id, t.display_name AS task_name,
                    s.id AS service_definition_id, s.display_name AS service_name
             FROM registered_scripts r
             LEFT JOIN task_definitions t ON t.registration_id = r.id
             LEFT JOIN service_definitions s ON s.registration_id = r.id
             WHERE r.removed_at IS NULL AND r.kind IN ('task', 'service', 'plugin')
             ORDER BY COALESCE(t.display_name, s.display_name, r.name) COLLATE NOCASE, r.id",
            &[],
        )?;

        let mut task_stats: HashMap<String, TaskStats> = HashMap::new();
        for row in self.db.read_json(
            "SELECT t.registration_id AS registration_id, e.state AS state, COUNT(*) AS n
             FROM executions e JOIN task_definitions t ON t.id = e.task_id
             WHERE e.state IN ('starting', 'running', 'waiting_retry', 'stopping')
             GROUP BY t.registration_id, e.state",
            &[],
        )? {
            let Some(reg) = opt_text(&row, "registration_id") else {
                continue;
            };
            let count = opt_int(&row, "n").unwrap_or(0).max(0) as u32;
            let stats = task_stats.entry(reg).or_default();
            match text_or(&row, "state").as_str() {
                "starting" | "running" => {
                    stats.running += count;
                    stats.active += count;
                }
                "waiting_retry" => {
                    stats.waiting_retry += count;
                    stats.active += count;
                }
                "stopping" => {
                    stats.stopping += count;
                    stats.active += count;
                }
                _ => {}
            }
        }
        for row in self.db.read_json(
            "SELECT registration_id AS registration_id, COUNT(*) AS n
             FROM task_requests WHERE status = 'queued' GROUP BY registration_id",
            &[],
        )? {
            if let Some(reg) = opt_text(&row, "registration_id") {
                task_stats.entry(reg).or_default().queued =
                    opt_int(&row, "n").unwrap_or(0).max(0) as u32;
            }
        }
        // Latest terminal execution per registration decides `attention`.
        let mut latest_terminal: HashMap<String, ExecutionState> = HashMap::new();
        for row in self.db.read_json(
            "SELECT t.registration_id AS registration_id, e.state AS state
             FROM executions e JOIN task_definitions t ON t.id = e.task_id
             WHERE e.state IN ('succeeded', 'failed', 'timed_out', 'cancelled', 'interrupted')
             ORDER BY COALESCE(e.finished_at, e.updated_at) DESC, e.id DESC",
            &[],
        )? {
            if let Some(reg) = opt_text(&row, "registration_id") {
                if let Entry::Vacant(entry) = latest_terminal.entry(reg) {
                    if let Ok(state) = parse_stored::<ExecutionState>(&text_or(&row, "state")) {
                        entry.insert(state);
                    }
                }
            }
        }

        let mut latest_service_session: HashMap<String, String> = HashMap::new();
        for row in self.db.read_json(
            "SELECT d.registration_id AS registration_id, ss.state AS state
             FROM service_sessions ss JOIN service_definitions d ON d.id = ss.service_id
             ORDER BY COALESCE(ss.started_at, ss.created_at) DESC, ss.rowid DESC",
            &[],
        )? {
            if let Some(reg) = opt_text(&row, "registration_id") {
                latest_service_session
                    .entry(reg)
                    .or_insert_with(|| text_or(&row, "state"));
            }
        }
        let mut latest_service_chain: HashMap<String, String> = HashMap::new();
        for row in self.db.read_json(
            "SELECT d.registration_id AS registration_id, c.state AS state
             FROM recovery_chains c JOIN service_definitions d ON d.id = c.service_id
             ORDER BY c.created_at DESC, c.rowid DESC",
            &[],
        )? {
            if let Some(reg) = opt_text(&row, "registration_id") {
                latest_service_chain
                    .entry(reg)
                    .or_insert_with(|| text_or(&row, "state"));
            }
        }

        let mut items = Vec::with_capacity(rows.len());
        for row in &rows {
            let id = text_or(row, "id");
            let kind = text_or(row, "kind");
            let manifest_id = text_or(row, "manifest_id");
            let runnable = flag(row, "available") && flag(row, "trusted");
            match kind.as_str() {
                "task" => {
                    let stats = task_stats.get(&id).cloned().unwrap_or_default();
                    let task_available = runnable && opt_text(row, "task_definition_id").is_some();
                    let terminal_attention = latest_terminal.get(&id).is_some_and(|state| {
                        matches!(
                            state,
                            ExecutionState::Failed
                                | ExecutionState::TimedOut
                                | ExecutionState::Interrupted
                        )
                    });
                    let summary_kind = task_summary_kind(task_available, &stats, terminal_attention);
                    items.push(NavigationItem {
                        id,
                        kind,
                        manifest_id,
                        name: opt_text(row, "task_name")
                            .or_else(|| opt_text(row, "name"))
                            .unwrap_or_default(),
                        available: task_available,
                        summary_kind,
                        active_count: stats.active,
                        queued: stats.queued > 0,
                        attention: summary_kind == SummaryKind::Attention,
                    });
                }
                "service" => {
                    let service_available =
                        runnable && opt_text(row, "service_definition_id").is_some();
                    let session_state = latest_service_session
                        .get(&id)
                        .and_then(|raw| parse_stored::<ServiceState>(raw).ok());
                    let chain_state = latest_service_chain.get(&id).map(String::as_str);
                    let summary_kind =
                        service_summary_kind(service_available, session_state, chain_state);
                    let active = session_state.is_some_and(service_session_active)
                        || chain_state == Some("waiting_restart");
                    items.push(NavigationItem {
                        id,
                        kind,
                        manifest_id,
                        name: opt_text(row, "service_name")
                            .or_else(|| opt_text(row, "name"))
                            .unwrap_or_default(),
                        available: service_available,
                        summary_kind,
                        active_count: u32::from(active),
                        queued: false,
                        attention: summary_kind == SummaryKind::Attention,
                    });
                }
                "plugin" => {
                    // Plugins have no long-running task/service execution state.
                    // Summary semantics reuse the existing enum: `Idle` means
                    // the registration is trusted and its package is available
                    // (usable in the sidebar/overview); `Unavailable` means it
                    // is untrusted or its package directory is unavailable.
                    let plugin_available = runnable;
                    items.push(NavigationItem {
                        id,
                        kind,
                        manifest_id,
                        name: opt_text(row, "name").unwrap_or_default(),
                        available: plugin_available,
                        summary_kind: if plugin_available {
                            SummaryKind::Idle
                        } else {
                            SummaryKind::Unavailable
                        },
                        active_count: 0,
                        queued: false,
                        attention: false,
                    });
                }
                _ => {}
            }
        }
        Ok(items)
    }

    // -- Dashboard ----------------------------------------------------------

    pub fn dashboard(&self) -> Result<DashboardSnapshot, ReadModelError> {
        let items = self.navigation_items()?;
        let active_executions = self.active_execution_cards()?;
        let services = self.dashboard_services()?;
        let next_scheduled = self.upcoming_schedules(10)?;
        let recent_activity = self.recent_activities(10, true)?;
        let dashboard_widgets = self.dashboard_widgets()?;
        let revision = self.db.current_revision()?;

        let mut active_tasks = std::collections::HashSet::new();
        for execution in &active_executions {
            active_tasks.insert(execution.registration_id.clone());
        }
        let ready_service_count = services
            .iter()
            .filter(|service| service.summary_kind == SummaryKind::Running)
            .count() as u32;
        let attention_count = items
            .iter()
            .filter(|item| item.attention)
            .count() as u32;
        let next_scheduled_at = next_scheduled
            .first()
            .and_then(|schedule| schedule.next_occurrence_utc.clone());

        Ok(DashboardSnapshot {
            revision,
            summary: DashboardSummary {
                active_task_count: active_tasks.len() as u32,
                active_execution_count: active_executions.len() as u32,
                ready_service_count,
                attention_count,
                next_scheduled_at,
            },
            active_executions,
            services,
            next_scheduled,
            recent_activity,
            dashboard_widgets,
        })
    }

    fn active_execution_cards(&self) -> Result<Vec<ExecutionCard>, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT e.id AS execution_id, e.request_id AS request_id,
                    t.registration_id AS registration_id, e.state AS state,
                    e.attempt_count AS attempt_count, e.started_at AS started_at,
                    e.finished_at AS finished_at, e.next_retry_at AS next_retry_at,
                    e.exit_code AS exit_code, e.failure_reason AS failure_reason,
                    r.trigger_type AS trigger_type, r.principal_type AS principal_type,
                    r.principal_id AS principal_id, r.inputs_digest AS inputs_summary,
                    (SELECT a.id FROM attempts a
                     WHERE a.execution_id = e.id
                     ORDER BY a.attempt_no DESC LIMIT 1) AS run_id
             FROM executions e
             JOIN task_definitions t ON t.id = e.task_id
             JOIN task_requests r ON r.id = e.request_id
             WHERE e.state IN ('starting', 'running', 'waiting_retry', 'stopping')
             ORDER BY COALESCE(e.started_at, e.created_at) ASC, e.id ASC",
            &[],
        )?;
        rows.iter().map(execution_card_from_row).collect()
    }

    fn dashboard_services(&self) -> Result<Vec<DashboardService>, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT r.id AS registration_id, r.trusted AS trusted, r.available AS available,
                    r.auto_start AS auto_start, s.id AS service_id,
                    s.display_name AS display_name, s.max_restarts AS max_restarts
             FROM registered_scripts r
             JOIN service_definitions s ON s.registration_id = r.id
             WHERE r.removed_at IS NULL AND r.kind = 'service'
             ORDER BY s.display_name COLLATE NOCASE, r.id",
            &[],
        )?;
        let mut services = Vec::with_capacity(rows.len());
        for row in &rows {
            let registration_id = text_or(row, "registration_id");
            let service_id = text_or(row, "service_id");
            let max_restarts = u32_from(opt_int(row, "max_restarts").unwrap_or(0));
            let runnable = flag(row, "trusted") && flag(row, "available");
            let sessions = self.service_sessions_for(&service_id, 1)?;
            let current = sessions.into_iter().next();
            let chain = self.latest_recovery_chain(&service_id)?;
            let state = effective_service_state(current.as_ref(), chain.as_ref());
            let summary_kind = service_summary_kind(
                runnable,
                current.as_ref().map(|session| session.state),
                chain.as_ref().map(|chain| chain.state.as_str()),
            );
            let ready_url = current
                .as_ref()
                .filter(|session| session.state == ServiceState::Ready)
                .and_then(|session| session.ready_url.clone());
            let ready_links = current
                .as_ref()
                .filter(|session| session.state == ServiceState::Ready)
                .map(|session| session.ready_links.clone())
                .unwrap_or_default();
            let budget_used = chain
                .as_ref()
                .map(|chain| chain.restart_budget_used)
                .unwrap_or(0);
            services.push(DashboardService {
                registration_id,
                name: text_or(row, "display_name"),
                summary_kind,
                state,
                session_id: current.as_ref().map(|session| session.session_id.clone()),
                pid: current.as_ref().and_then(|session| session.pid),
                started_at: current.as_ref().and_then(|session| session.started_at.clone()),
                ready_url,
                ready_links,
                restart_attempt: chain.as_ref().map(|chain| chain.restart_attempt).unwrap_or(0),
                restart_budget_used: budget_used,
                remaining_restarts: max_restarts.saturating_sub(budget_used),
                next_restart_at: chain.as_ref().and_then(|chain| chain.next_restart_at.clone()),
            });
        }
        Ok(services)
    }

    fn upcoming_schedules(&self, limit: usize) -> Result<Vec<ScheduleSummary>, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT sc.id AS schedule_id, sc.spec_json AS spec_json, sc.enabled AS enabled,
                    sc.next_occurrence_utc AS next_occurrence_utc,
                    t.registration_id AS registration_id, t.display_name AS task_name
             FROM schedules sc
             JOIN task_definitions t ON t.id = sc.task_id
             JOIN registered_scripts r ON r.id = t.registration_id
             WHERE r.removed_at IS NULL AND sc.enabled = 1
               AND sc.next_occurrence_utc IS NOT NULL
             ORDER BY sc.next_occurrence_utc ASC, sc.id ASC
             LIMIT ?1",
            &[&(limit as i64)],
        )?;
        let mut schedules = Vec::with_capacity(rows.len());
        for row in &rows {
            let spec: ScheduleSpec = serde_json::from_str(&text_or(row, "spec_json"))
                .map_err(|error| ReadModelError::storage(format!("bad schedule spec: {error}")))?;
            schedules.push(ScheduleSummary {
                schedule_id: text_or(row, "schedule_id"),
                registration_id: text_or(row, "registration_id"),
                task_name: text_or(row, "task_name"),
                spec,
                enabled: flag(row, "enabled"),
                next_occurrence_utc: opt_text(row, "next_occurrence_utc"),
            });
        }
        Ok(schedules)
    }

    // -- Activity -----------------------------------------------------------

    pub fn activity_page(&self, query: &ActivityQuery) -> Result<ActivityPage, ReadModelError> {
        let limit = query
            .limit
            .unwrap_or(DEFAULT_ACTIVITY_PAGE_LIMIT)
            .clamp(1, MAX_ACTIVITY_PAGE_LIMIT) as usize;
        let mut resolver = ActivityResolver::new(&self.db)?;
        let mut items: Vec<ActivityItem> = Vec::new();
        let mut next_cursor: Option<i64> = None;
        let mut cursor = query.before_id;
        let chunk: i64 = 200;
        let sql = "SELECT id, entity_type, entity_id, kind, message, payload_json, created_at
                   FROM activities
                   WHERE (?1 IS NULL OR id < ?1)
                     AND (?2 IS NULL OR created_at >= ?2)
                     AND (?3 IS NULL OR created_at <= ?3)
                   ORDER BY id DESC
                   LIMIT ?4";
        'outer: loop {
            let params_vec: Vec<&dyn rusqlite::ToSql> =
                vec![&cursor, &query.from, &query.to, &chunk];
            let rows = self.db.read_json(sql, &params_vec)?;
            if rows.is_empty() {
                break;
            }
            let fetched = rows.len();
            let mut last_id = None;
            for row in &rows {
                let id = opt_int(row, "id").unwrap_or(0);
                last_id = Some(id);
                let item = resolver.map_row(row)?;
                if let Some(category) = query.category {
                    if item.category != category {
                        continue;
                    }
                }
                if let Some(severity) = query.severity {
                    if item.severity != severity {
                        continue;
                    }
                }
                if !query.include_removed && resolver.is_removed(&item.registration_id) {
                    continue;
                }
                if items.len() == limit {
                    // One more matching row exists beyond the page.
                    next_cursor = items.last().map(|item| item.id);
                    break 'outer;
                }
                items.push(item);
            }
            cursor = last_id;
            if fetched < chunk as usize || cursor.is_none() {
                break;
            }
        }
        let (unread, latest) = self.notification_stats()?;
        let revision = self.db.current_revision()?;
        Ok(ActivityPage {
            revision,
            items,
            next_cursor,
            unread_notifications: u32_from(unread),
            latest_notification_id: latest,
        })
    }

    // -- Archived registration snapshot -------------------------------------

    /// Single indexed read of an archived (`removed_at IS NOT NULL`)
    /// registration snapshot plus its related activities ordered newest first.
    /// Live or missing registrations are reported as `not_found`.
    pub fn archived_registration_detail(
        &self,
        registration_id: &str,
        activity_cursor: Option<i64>,
        activity_limit: Option<u32>,
    ) -> Result<ArchivedRegistrationDetail, ReadModelError> {
        if let Some(cursor) = activity_cursor {
            if cursor < 0 {
                return Err(ReadModelError::validation(
                    "activityCursor must be a non-negative activity id",
                ));
            }
        }
        let snapshot_rows = self.db.read_json(
            "SELECT id, path, manifest_id, name, version, kind, manifest_json,
                    removed_at, created_at, updated_at
             FROM registered_scripts
             WHERE id = ?1 AND removed_at IS NOT NULL",
            &[&registration_id],
        )?;
        let Some(reg) = snapshot_rows.first() else {
            return Err(ReadModelError::not_found(format!(
                "archived registration `{registration_id}` was not found"
            )));
        };
        let manifest = opt_text(reg, "manifest_json")
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
        let manifest_text = |key: &str| {
            manifest
                .as_ref()
                .and_then(|value| value.get(key))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        };
        let icon = manifest_text("icon");
        let description = manifest_text("description");

        let limit = activity_limit
            .unwrap_or(DEFAULT_ACTIVITY_PAGE_LIMIT)
            .clamp(1, MAX_ACTIVITY_PAGE_LIMIT) as usize;
        let fetch = (limit + 1) as i64;
        let activity_rows = self.db.read_json(
            "SELECT id, entity_type, entity_id, kind, message, payload_json, created_at
             FROM activities
             WHERE (?2 IS NULL OR id < ?2)
               AND (
                   entity_id = ?1
                   OR (entity_type = 'service' AND entity_id IN (
                       SELECT id FROM service_definitions WHERE registration_id = ?1))
                   OR (entity_type = 'request' AND entity_id IN (
                       SELECT id FROM task_requests WHERE registration_id = ?1))
                   OR (entity_type = 'execution' AND entity_id IN (
                       SELECT e.id FROM executions e
                       JOIN task_definitions t ON t.id = e.task_id
                       WHERE t.registration_id = ?1))
                   OR (entity_type = 'attempt' AND entity_id IN (
                       SELECT a.id FROM attempts a
                       JOIN executions e ON e.id = a.execution_id
                       JOIN task_definitions t ON t.id = e.task_id
                       WHERE t.registration_id = ?1))
                   OR (entity_type IN ('notify', 'notification')
                       AND (CASE WHEN json_valid(payload_json)
                                 THEN json_extract(payload_json, '$.entityId') END) = ?1)
                   OR (entity_type IN ('notify', 'notification')
                       AND (CASE WHEN json_valid(payload_json)
                                 THEN json_extract(payload_json, '$.entityId') END) IN (
                           SELECT id FROM service_definitions WHERE registration_id = ?1))
               )
             ORDER BY id DESC
             LIMIT ?3",
            &[&registration_id, &activity_cursor, &fetch],
        )?;
        let truncated = activity_rows.len() > limit;
        let mut resolver = ActivityResolver::new(&self.db)?;
        let mut activities = Vec::with_capacity(activity_rows.len().min(limit));
        for row in activity_rows.iter().take(limit) {
            activities.push(resolver.map_row(row)?);
        }
        let next_cursor = if truncated {
            activities.last().map(|item| item.id)
        } else {
            None
        };
        let revision = self.db.current_revision()?;
        Ok(ArchivedRegistrationDetail {
            revision,
            registration_id: text_or(reg, "id"),
            name: text_or(reg, "name"),
            kind: text_or(reg, "kind"),
            manifest_id: text_or(reg, "manifest_id"),
            version: opt_text(reg, "version"),
            path: text_or(reg, "path"),
            removed_at: text_or(reg, "removed_at"),
            icon,
            description,
            created_at: text_or(reg, "created_at"),
            updated_at: text_or(reg, "updated_at"),
            activities,
            next_cursor,
        })
    }

    // -- Notifications / search --------------------------------------------

    pub fn notification_page(
        &self,
        query: &NotificationQuery,
    ) -> Result<NotificationPage, ReadModelError> {
        if let Some(before) = query.before_id {
            if before < 0 {
                return Err(ReadModelError::validation(
                    "beforeId must be a non-negative activity id",
                ));
            }
        }
        let limit = query
            .limit
            .unwrap_or(DEFAULT_NOTIFICATION_PAGE_LIMIT)
            .clamp(1, MAX_NOTIFICATION_PAGE_LIMIT) as usize;
        let cursor = query.before_id;
        let fetch = (limit + 1) as i64;
        let rows = self.db.read_json(
            "SELECT id, entity_type, entity_id, kind, message, payload_json, created_at
             FROM activities
             WHERE entity_type IN ('notify', 'notification')
               AND (?1 IS NULL OR id < ?1)
             ORDER BY id DESC
             LIMIT ?2",
            &[&cursor, &fetch],
        )?;
        let truncated = rows.len() > limit;
        let read_cursor = self.notification_read_cursor()?;
        let mut read_ids: HashSet<i64> = HashSet::new();
        for row in self.db.read_json("SELECT activity_id FROM notification_reads", &[])? {
            if let Some(id) = opt_int(&row, "activity_id") {
                read_ids.insert(id);
            }
        }
        let mut resolver = ActivityResolver::new(&self.db)?;
        let mut items = Vec::with_capacity(rows.len().min(limit));
        for row in rows.iter().take(limit) {
            let id = opt_int(row, "id").unwrap_or(0);
            let item = resolver.map_row(row)?;
            let payload = item.payload.as_ref();
            let title = payload
                .and_then(|p| p.get("title"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if item.message.trim().is_empty() {
                        item.kind.clone()
                    } else {
                        item.message.clone()
                    }
                });
            let body = payload
                .and_then(|p| p.get("message"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string);
            items.push(NotificationItem {
                id,
                title,
                body,
                level: item.severity,
                created_at: item.created_at,
                read: id <= read_cursor || read_ids.contains(&id),
                target_path: item.navigate_to,
            });
        }
        let next_cursor = if truncated {
            items.last().map(|item| item.id)
        } else {
            None
        };
        let (unread, latest) = self.notification_stats()?;
        let revision = self.db.current_revision()?;
        Ok(NotificationPage {
            revision,
            items,
            next_cursor,
            unread_count: u32_from(unread),
            latest_notification_id: latest,
        })
    }

    pub fn search_shell(
        &self,
        query: &str,
        limit: Option<u32>,
    ) -> Result<ShellSearchResponse, ReadModelError> {
        let trimmed = query.trim();
        if trimmed.chars().count() > MAX_SEARCH_QUERY_CHARS {
            return Err(ReadModelError::validation(format!(
                "search query must be at most {MAX_SEARCH_QUERY_CHARS} characters"
            )));
        }
        if trimmed.is_empty() {
            return Ok(ShellSearchResponse {
                query: String::new(),
                results: Vec::new(),
                truncated: false,
            });
        }
        let limit = limit.unwrap_or(DEFAULT_SEARCH_LIMIT).clamp(1, MAX_SEARCH_LIMIT) as usize;
        let cap = (limit + 1) as i64;
        let pattern = like_pattern(trimmed);
        let mut results: Vec<ShellSearchResult> = Vec::new();

        let registration_rows = self.db.read_json(
            "SELECT id, kind, manifest_id, name
             FROM registered_scripts
             WHERE removed_at IS NULL
               AND (name LIKE ?1 ESCAPE '\\'
                    OR manifest_id LIKE ?1 ESCAPE '\\'
                    OR id LIKE ?1 ESCAPE '\\')
             ORDER BY name COLLATE NOCASE, id
             LIMIT ?2",
            &[&pattern, &cap],
        )?;
        for row in &registration_rows {
            let id = text_or(row, "id");
            let kind = text_or(row, "kind");
            let path = match kind.as_str() {
                "task" => format!("/tasks/{id}"),
                "service" => format!("/services/{id}"),
                "plugin" => format!("/plugins/{id}"),
                _ => continue,
            };
            let manifest_id = opt_text(row, "manifest_id");
            let title = opt_text(row, "name")
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| manifest_id.clone().unwrap_or_else(|| id.clone()));
            results.push(ShellSearchResult {
                id,
                category: "registration".to_string(),
                title,
                subtitle: manifest_id,
                path,
                icon: None,
                kind: Some(kind),
            });
        }

        // Plugin sidebar pages come from the stored plugin manifest's real
        // `contributions.sidebarPages` declarations (live registrations only).
        let plugin_rows = self.db.read_json(
            "SELECT id, manifest_id, name, manifest_json
             FROM registered_scripts
             WHERE removed_at IS NULL AND kind = 'plugin' AND manifest_json IS NOT NULL
             ORDER BY name COLLATE NOCASE, id",
            &[],
        )?;
        let needle = trimmed.to_lowercase();
        let mut plugin_pages: Vec<ShellSearchResult> = Vec::new();
        'plugins: for row in &plugin_rows {
            let registration_id = text_or(row, "id");
            let registration_name = opt_text(row, "name").unwrap_or_default();
            let manifest_id = opt_text(row, "manifest_id").unwrap_or_default();
            let Some(manifest) = opt_text(row, "manifest_json")
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            else {
                continue;
            };
            let Some(pages) = manifest
                .pointer("/contributions/sidebarPages")
                .and_then(Value::as_array)
            else {
                continue;
            };
            for page in pages {
                let Some(view_id) = page
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                else {
                    continue;
                };
                let title = page
                    .get("title")
                    .and_then(Value::as_str)
                    .or_else(|| page.get("label").and_then(Value::as_str))
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .unwrap_or(view_id);
                let matches = [
                    title.to_lowercase(),
                    view_id.to_lowercase(),
                    registration_name.to_lowercase(),
                    manifest_id.to_lowercase(),
                ]
                .iter()
                .any(|candidate| candidate.contains(&needle));
                if !matches {
                    continue;
                }
                let icon = page
                    .get("icon")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string);
                plugin_pages.push(ShellSearchResult {
                    id: format!("{registration_id}:{view_id}"),
                    category: "pluginPage".to_string(),
                    title: title.to_string(),
                    subtitle: Some(registration_name.clone()),
                    path: format!("/plugins/{registration_id}/{view_id}"),
                    icon,
                    kind: Some("plugin".to_string()),
                });
                if plugin_pages.len() > limit {
                    break 'plugins;
                }
            }
        }
        results.extend(plugin_pages);

        let activity_rows = self.db.read_json(
            "SELECT id, entity_type, entity_id, kind, message, payload_json, created_at
             FROM activities
             WHERE message LIKE ?1 ESCAPE '\\'
                OR kind LIKE ?1 ESCAPE '\\'
                OR entity_id LIKE ?1 ESCAPE '\\'
             ORDER BY id DESC
             LIMIT ?2",
            &[&pattern, &cap],
        )?;
        let mut resolver = ActivityResolver::new(&self.db)?;
        for row in &activity_rows {
            let item = resolver.map_row(row)?;
            let title = if item.message.trim().is_empty() {
                item.kind.clone()
            } else {
                item.message.clone()
            };
            results.push(ShellSearchResult {
                id: format!("activity:{}", item.id),
                category: "activity".to_string(),
                title,
                subtitle: if item.kind.trim().is_empty() {
                    None
                } else {
                    Some(item.kind.clone())
                },
                path: item
                    .navigate_to
                    .unwrap_or_else(|| "/activity".to_string()),
                icon: None,
                kind: None,
            });
        }

        let truncated = results.len() > limit;
        results.truncate(limit);
        Ok(ShellSearchResponse {
            query: trimmed.to_string(),
            results,
            truncated,
        })
    }

    fn recent_activities(
        &self,
        limit: usize,
        include_removed: bool,
    ) -> Result<Vec<ActivityItem>, ReadModelError> {
        let page = self.activity_page(&ActivityQuery {
            limit: Some(limit as u32),
            include_removed,
            ..ActivityQuery::default()
        })?;
        Ok(page.items)
    }

    // -- Task detail --------------------------------------------------------

    pub fn task_detail(&self, registration_id: &str) -> Result<TaskDetail, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT id, path, manifest_id, name, version, kind, manifest_json,
                    trusted, available, removed_at
             FROM registered_scripts WHERE id = ?1",
            &[&registration_id],
        )?;
        let Some(reg) = rows.first() else {
            return Err(ReadModelError::not_found(format!(
                "registration `{registration_id}` was not found"
            )));
        };
        if text_or(reg, "kind") != "task" || opt_text(reg, "removed_at").is_some() {
            return Err(ReadModelError::not_found(format!(
                "task registration `{registration_id}` was not found"
            )));
        }

        let def_rows = self.db.read_json(
            "SELECT id, display_name, timeout_seconds, max_retries, retry_interval_seconds,
                    stop_grace_seconds, overlap_policy, max_parallel_executions, last_manual_inputs_json
             FROM task_definitions WHERE registration_id = ?1 LIMIT 1",
            &[&registration_id],
        )?;
        let Some(def) = def_rows.first() else {
            return Err(ReadModelError::not_found(format!(
                "task definition for `{registration_id}` was not found"
            )));
        };
        let task_id = text_or(def, "id");
        let policy = TaskPolicyDto {
            timeout_seconds: opt_int(def, "timeout_seconds")
                .and_then(|value| u64::try_from(value).ok()),
            max_retries: u32_from(opt_int(def, "max_retries").unwrap_or(0)),
            retry_interval_seconds: u64::try_from(opt_int(def, "retry_interval_seconds").unwrap_or(0))
                .unwrap_or(0),
            stop_grace_seconds: u64::try_from(opt_int(def, "stop_grace_seconds").unwrap_or(0))
                .unwrap_or(0),
            overlap_policy: parse_stored::<OverlapPolicy>(&text_or(def, "overlap_policy"))?,
            max_parallel_executions: u32_from(opt_int(def, "max_parallel_executions").unwrap_or(0)),
        };

        let schedule = self.task_schedule(&task_id)?;
        let manifest_json = opt_text(reg, "manifest_json");
        let input_specs = manifest_inputs(manifest_json.as_deref());
        let last_manual_inputs = opt_text(def, "last_manual_inputs_json")
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
        let scheduled_inputs = self
            .db
            .read_json(
                "SELECT scheduled_inputs_json FROM schedules WHERE task_id = ?1 LIMIT 1",
                &[&task_id],
            )?
            .first()
            .and_then(|row| opt_text(row, "scheduled_inputs_json"))
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());

        let active_executions = self.active_cards_for_task(&task_id)?;
        let queued_one = self.queued_card(registration_id)?;
        let next_retry_at = active_executions
            .iter()
            .filter_map(|card| card.next_retry_at.clone())
            .min();
        let recent_result = self.recent_result_for_task(&task_id)?;

        let runnable = flag(reg, "trusted") && flag(reg, "available");
        let mut stats = TaskStats {
            active: active_executions.len() as u32,
            ..TaskStats::default()
        };
        for card in &active_executions {
            match card.status {
                ExecutionState::Stopping => stats.stopping += 1,
                ExecutionState::Starting | ExecutionState::Running => stats.running += 1,
                ExecutionState::WaitingRetry => stats.waiting_retry += 1,
                _ => {}
            }
        }
        if queued_one.is_some() {
            stats.queued = 1;
        }
        let terminal_attention = recent_result.as_ref().is_some_and(|result| {
            matches!(
                result.status,
                ExecutionState::Failed | ExecutionState::TimedOut | ExecutionState::Interrupted
            )
        });
        let summary_kind = task_summary_kind(runnable, &stats, terminal_attention);

        let mut allowed_actions = Vec::new();
        if runnable {
            allowed_actions.push(AllowedAction::allowed("run"));
        } else {
            allowed_actions.push(AllowedAction::denied(
                "run",
                "script is unavailable or not trusted",
            ));
        }
        if active_executions.is_empty() {
            allowed_actions.push(AllowedAction::denied("stopExecution", "no active execution"));
        } else {
            allowed_actions.push(AllowedAction::allowed("stopExecution"));
        }
        if active_executions.len() > 1 {
            allowed_actions.push(AllowedAction::allowed("stopAll"));
        } else {
            allowed_actions.push(AllowedAction::denied(
                "stopAll",
                "fewer than two active executions",
            ));
        }
        if queued_one.is_some() {
            allowed_actions.push(AllowedAction::allowed("cancelQueued"));
        } else {
            allowed_actions.push(AllowedAction::denied("cancelQueued", "no queued request"));
        }

        Ok(TaskDetail {
            revision: self.db.current_revision()?,
            registration_id: registration_id.to_string(),
            task_definition_id: task_id,
            kind: "task".to_string(),
            manifest_id: text_or(reg, "manifest_id"),
            name: opt_text(def, "display_name")
                .or_else(|| opt_text(reg, "name"))
                .unwrap_or_default(),
            version: opt_text(reg, "version"),
            package_path: text_or(reg, "path"),
            available: runnable,
            trusted: flag(reg, "trusted"),
            summary_kind,
            policy,
            input_specs,
            schedule,
            active_executions,
            queued_one,
            next_retry_at,
            recent_result,
            last_manual_inputs,
            scheduled_inputs,
            ai_policy: None,
            allowed_input_roots: Vec::new(),
            contributed_tabs: Vec::new(),
            contributed_actions: Vec::new(),
            allowed_actions,
        })
    }

    fn task_schedule(&self, task_id: &str) -> Result<TaskSchedule, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT id, spec_json, enabled, last_occurrence_utc, next_occurrence_utc
             FROM schedules WHERE task_id = ?1 LIMIT 1",
            &[&task_id],
        )?;
        let Some(row) = rows.first() else {
            return Ok(TaskSchedule::default());
        };
        let spec: ScheduleSpec = serde_json::from_str(&text_or(row, "spec_json"))
            .map_err(|error| ReadModelError::storage(format!("bad schedule spec: {error}")))?;
        Ok(TaskSchedule {
            schedule_id: opt_text(row, "id"),
            spec: Some(spec),
            enabled: flag(row, "enabled"),
            last_occurrence_utc: opt_text(row, "last_occurrence_utc"),
            next_occurrence_utc: opt_text(row, "next_occurrence_utc"),
        })
    }

    fn active_cards_for_task(&self, task_id: &str) -> Result<Vec<ExecutionCard>, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT e.id AS execution_id, e.request_id AS request_id,
                    t.registration_id AS registration_id, e.state AS state,
                    e.attempt_count AS attempt_count, e.started_at AS started_at,
                    e.finished_at AS finished_at, e.next_retry_at AS next_retry_at,
                    e.exit_code AS exit_code, e.failure_reason AS failure_reason,
                    r.trigger_type AS trigger_type, r.principal_type AS principal_type,
                    r.principal_id AS principal_id, r.inputs_digest AS inputs_summary,
                    (SELECT a.id FROM attempts a
                     WHERE a.execution_id = e.id
                     ORDER BY a.attempt_no DESC LIMIT 1) AS run_id
             FROM executions e
             JOIN task_definitions t ON t.id = e.task_id
             JOIN task_requests r ON r.id = e.request_id
             WHERE e.task_id = ?1 AND e.state IN ('starting', 'running', 'waiting_retry', 'stopping')
             ORDER BY COALESCE(e.started_at, e.created_at) ASC, e.id ASC",
            &[&task_id],
        )?;
        rows.iter().map(execution_card_from_row).collect()
    }

    fn queued_card(&self, registration_id: &str) -> Result<Option<QueuedRequestCard>, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT id, registration_id, created_at, trigger_type, principal_type,
                    principal_id, inputs_digest
             FROM task_requests
             WHERE registration_id = ?1 AND status = 'queued'
             LIMIT 1",
            &[&registration_id],
        )?;
        Ok(rows.first().map(|row| QueuedRequestCard {
            request_id: text_or(row, "id"),
            registration_id: text_or(row, "registration_id"),
            queued_at: text_or(row, "created_at"),
            trigger_type: text_or(row, "trigger_type"),
            principal_type: text_or(row, "principal_type"),
            principal_id: text_or(row, "principal_id"),
            inputs_summary: opt_text(row, "inputs_digest"),
        }))
    }

    fn recent_result_for_task(
        &self,
        task_id: &str,
    ) -> Result<Option<ExecutionResultDto>, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT id, request_id, state, attempt_count, started_at, finished_at,
                    exit_code, failure_reason, summary
             FROM executions
             WHERE task_id = ?1
               AND state IN ('succeeded', 'failed', 'timed_out', 'cancelled', 'interrupted')
             ORDER BY COALESCE(finished_at, updated_at) DESC, id DESC
             LIMIT 1",
            &[&task_id],
        )?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        Ok(Some(ExecutionResultDto {
            execution_id: text_or(row, "id"),
            request_id: text_or(row, "request_id"),
            status: parse_stored::<ExecutionState>(&text_or(row, "state"))?,
            attempt: u32_from(opt_int(row, "attempt_count").unwrap_or(0)),
            started_at: opt_text(row, "started_at"),
            finished_at: opt_text(row, "finished_at"),
            exit_code: opt_int(row, "exit_code"),
            failure_reason: parse_opt_failure(opt_text(row, "failure_reason"))?,
            summary: opt_text(row, "summary"),
        }))
    }

    // -- Execution detail ---------------------------------------------------

    pub fn execution_detail(&self, execution_id: &str) -> Result<ExecutionDetail, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT e.id AS execution_id, e.request_id AS request_id,
                    t.registration_id AS registration_id, t.display_name AS task_name,
                    e.state AS state, e.attempt_count AS attempt_count,
                    e.started_at AS started_at, e.finished_at AS finished_at,
                    e.next_retry_at AS next_retry_at, e.exit_code AS exit_code,
                    e.failure_reason AS failure_reason,
                    r.trigger_type AS trigger_type, r.principal_type AS principal_type,
                    r.principal_id AS principal_id, r.inputs_digest AS inputs_summary,
                    (SELECT a.id FROM attempts a
                     WHERE a.execution_id = e.id
                     ORDER BY a.attempt_no DESC LIMIT 1) AS run_id
             FROM executions e
             JOIN task_definitions t ON t.id = e.task_id
             JOIN task_requests r ON r.id = e.request_id
             WHERE e.id = ?1",
            &[&execution_id],
        )?;
        let Some(row) = rows.first() else {
            return Err(ReadModelError::not_found(format!(
                "execution `{execution_id}` was not found"
            )));
        };
        let execution = execution_card_from_row(row)?;
        let task_name = text_or(row, "task_name");
        let registration_id = text_or(row, "registration_id");

        let attempt_rows = self.db.read_json(
            "SELECT id, attempt_no, state, exit_code, failure_reason, started_at,
                    finished_at, log_path, summary, results_truncated
             FROM attempts WHERE execution_id = ?1
             ORDER BY attempt_no ASC, id ASC",
            &[&execution_id],
        )?;
        let mut attempts = Vec::with_capacity(attempt_rows.len());
        for attempt in &attempt_rows {
            let id = text_or(attempt, "id");
            let log_available = opt_text(attempt, "log_path")
                .is_some_and(|path| !path.is_empty() && Path::new(&path).exists());
            attempts.push(AttemptDto {
                run_id: id.clone(),
                attempt_id: id,
                attempt_no: u32_from(opt_int(attempt, "attempt_no").unwrap_or(0)),
                state: parse_stored::<AttemptState>(&text_or(attempt, "state"))?,
                exit_code: opt_int(attempt, "exit_code"),
                failure_reason: parse_opt_failure(opt_text(attempt, "failure_reason"))?,
                started_at: opt_text(attempt, "started_at"),
                finished_at: opt_text(attempt, "finished_at"),
                log_available,
                summary: opt_text(attempt, "summary"),
                results_truncated: flag(attempt, "results_truncated"),
            });
        }

        let artifact_rows = self.db.read_json(
            "SELECT id, run_id, kind, path, label, description, available, truncated, created_at
             FROM artifacts WHERE execution_id = ?1
             ORDER BY created_at ASC, id ASC",
            &[&execution_id],
        )?;
        let mut artifacts = Vec::with_capacity(artifact_rows.len());
        for artifact in &artifact_rows {
            artifacts.push(ArtifactDto {
                id: text_or(artifact, "id"),
                run_id: opt_text(artifact, "run_id"),
                kind: text_or(artifact, "kind"),
                path: text_or(artifact, "path"),
                label: opt_text(artifact, "label"),
                description: opt_text(artifact, "description"),
                available: flag(artifact, "available"),
                truncated: flag(artifact, "truncated"),
                created_at: text_or(artifact, "created_at"),
            });
        }

        let event_rows = self.db.read_json(
            "SELECT id, seq, event_type, payload_json, created_at
             FROM structured_events WHERE execution_id = ?1
             ORDER BY seq ASC, id ASC",
            &[&execution_id],
        )?;
        let mut structured_events = Vec::with_capacity(event_rows.len());
        for event in &event_rows {
            let payload = opt_text(event, "payload_json")
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .unwrap_or(Value::Null);
            structured_events.push(StructuredEventDto {
                id: opt_int(event, "id").unwrap_or(0),
                seq: opt_int(event, "seq").unwrap_or(0),
                event_type: text_or(event, "event_type"),
                payload,
                created_at: text_or(event, "created_at"),
            });
        }

        Ok(ExecutionDetail {
            revision: self.db.current_revision()?,
            execution,
            task_name,
            registration_id,
            attempts,
            artifacts,
            structured_events,
            ui_blocks: Vec::new(),
            protocol_warnings: Vec::new(),
        })
    }

    // -- Service detail -----------------------------------------------------

    pub fn service_detail(&self, registration_id: &str) -> Result<ServiceDetail, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT id, path, manifest_id, name, version, kind, trusted, auto_start,
                    available, removed_at
             FROM registered_scripts WHERE id = ?1",
            &[&registration_id],
        )?;
        let Some(reg) = rows.first() else {
            return Err(ReadModelError::not_found(format!(
                "registration `{registration_id}` was not found"
            )));
        };
        if text_or(reg, "kind") != "service" || opt_text(reg, "removed_at").is_some() {
            return Err(ReadModelError::not_found(format!(
                "service registration `{registration_id}` was not found"
            )));
        }
        let def_rows = self.db.read_json(
            "SELECT id, display_name, ready_timeout_seconds, max_restarts,
                    restart_backoff_seconds_json, auto_restart_enabled,
                    stable_reset_seconds, stop_grace_seconds
             FROM service_definitions WHERE registration_id = ?1 LIMIT 1",
            &[&registration_id],
        )?;
        let Some(def) = def_rows.first() else {
            return Err(ReadModelError::not_found(format!(
                "service definition for `{registration_id}` was not found"
            )));
        };
        let service_id = text_or(def, "id");
        let max_restarts = u32_from(opt_int(def, "max_restarts").unwrap_or(0));
        let backoff: Vec<u64> =
            serde_json::from_str(&text_or(def, "restart_backoff_seconds_json")).map_err(
                |error| ReadModelError::storage(format!("bad restartBackoffSeconds JSON: {error}")),
            )?;
        let policy = ServicePolicyDto {
            auto_start: flag(reg, "auto_start"),
            ready_timeout_seconds: u64::try_from(opt_int(def, "ready_timeout_seconds").unwrap_or(0))
                .unwrap_or(0),
            max_restarts,
            restart_backoff_seconds: backoff,
            auto_restart_enabled: flag(def, "auto_restart_enabled"),
            stable_reset_seconds: u64::try_from(opt_int(def, "stable_reset_seconds").unwrap_or(0))
                .unwrap_or(0),
            stop_grace_seconds: u64::try_from(opt_int(def, "stop_grace_seconds").unwrap_or(0))
                .unwrap_or(0),
        };

        let recent_sessions = self.service_sessions_for(&service_id, 20)?;
        let recovery_chain = self.latest_recovery_chain(&service_id)?;
        let current_session = recent_sessions
            .iter()
            .find(|session| session.state != ServiceState::Stopped)
            .cloned();
        let last_session = recent_sessions
            .iter()
            .find(|session| {
                current_session
                    .as_ref()
                    .is_none_or(|current| current.session_id != session.session_id)
            })
            .cloned();
        let state = effective_service_state(current_session.as_ref(), recovery_chain.as_ref());
        let runnable = flag(reg, "trusted") && flag(reg, "available");
        let summary_kind = service_summary_kind(
            runnable,
            current_session.as_ref().map(|session| session.state),
            recovery_chain.as_ref().map(|chain| chain.state.as_str()),
        );
        let (ready_url, ready_message, ready_links) = match &current_session {
            Some(session) if session.state == ServiceState::Ready => (
                session.ready_url.clone(),
                session.ready_message.clone(),
                session.ready_links.clone(),
            ),
            _ => (None, None, Vec::new()),
        };
        let restart_attempt = recovery_chain
            .as_ref()
            .map(|chain| chain.restart_attempt)
            .unwrap_or(0);
        let restart_budget_used = recovery_chain
            .as_ref()
            .map(|chain| chain.restart_budget_used)
            .unwrap_or(0);
        let remaining_restarts = max_restarts.saturating_sub(restart_budget_used);
        let next_restart_at = recovery_chain
            .as_ref()
            .and_then(|chain| chain.next_restart_at.clone());

        let mut allowed_actions = Vec::new();
        if !runnable {
            for action in ["start", "stop", "restart"] {
                allowed_actions.push(AllowedAction::denied(
                    action,
                    "service is unavailable or not trusted",
                ));
            }
        } else {
            let running_like = state.is_running_like();
            let can_stop = running_like || state == ServiceState::WaitingRestart;
            allowed_actions.push(if can_stop {
                AllowedAction::allowed("stop")
            } else {
                AllowedAction::denied("stop", "service is not running")
            });
            let can_start = matches!(
                state,
                ServiceState::Stopped
                    | ServiceState::StartFailed
                    | ServiceState::Crashed
                    | ServiceState::RestartFailed
            );
            allowed_actions.push(if can_start {
                AllowedAction::allowed("start")
            } else if state == ServiceState::WaitingRestart {
                AllowedAction::denied("start", "service is waiting to restart; stop or restart it")
            } else {
                AllowedAction::denied("start", "service is already running")
            });
            // A stopping service may already hold a pending restart request.
            let can_restart = state != ServiceState::Stopping;
            allowed_actions.push(if can_restart {
                AllowedAction::allowed("restart")
            } else {
                AllowedAction::denied("restart", "service is stopping; wait for it to settle")
            });
        }

        Ok(ServiceDetail {
            revision: self.db.current_revision()?,
            registration_id: registration_id.to_string(),
            service_definition_id: service_id,
            kind: "service".to_string(),
            manifest_id: text_or(reg, "manifest_id"),
            name: opt_text(def, "display_name")
                .or_else(|| opt_text(reg, "name"))
                .unwrap_or_default(),
            version: opt_text(reg, "version"),
            package_path: text_or(reg, "path"),
            available: runnable,
            trusted: flag(reg, "trusted"),
            summary_kind,
            state,
            policy,
            current_session,
            last_session,
            recent_sessions,
            recovery_chain,
            restart_attempt,
            restart_budget_used,
            remaining_restarts,
            next_restart_at,
            ready_url,
            ready_message,
            ready_links,
            ai_policy: None,
            contributed_tabs: Vec::new(),
            contributed_actions: Vec::new(),
            allowed_actions,
        })
    }

    fn service_sessions_for(
        &self,
        service_id: &str,
        limit: usize,
    ) -> Result<Vec<ServiceSessionDto>, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT id, recovery_chain_id, trigger_type, caller_id, state, pid,
                    started_at, ready_at, finished_at, exit_code, ready_addresses_json,
                    summary
             FROM service_sessions
             WHERE service_id = ?1
             ORDER BY COALESCE(started_at, created_at) DESC, rowid DESC
             LIMIT ?2",
            &[&service_id, &(limit as i64)],
        )?;
        let mut sessions = Vec::with_capacity(rows.len());
        for row in &rows {
            let (ready_url, ready_message, ready_links) =
                parse_ready(opt_text(row, "ready_addresses_json").as_deref())
                    .unwrap_or((None, None, Vec::new()));
            sessions.push(ServiceSessionDto {
                session_id: text_or(row, "id"),
                state: parse_stored::<ServiceState>(&text_or(row, "state"))?,
                trigger_type: text_or(row, "trigger_type"),
                caller_id: opt_text(row, "caller_id"),
                pid: opt_int(row, "pid"),
                started_at: opt_text(row, "started_at"),
                ready_at: opt_text(row, "ready_at"),
                finished_at: opt_text(row, "finished_at"),
                exit_code: opt_int(row, "exit_code"),
                summary: opt_text(row, "summary"),
                recovery_chain_id: opt_text(row, "recovery_chain_id"),
                ready_url,
                ready_message,
                ready_links,
            });
        }
        Ok(sessions)
    }

    fn latest_recovery_chain(
        &self,
        service_id: &str,
    ) -> Result<Option<RecoveryChainDto>, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT id, state, restart_attempt, restart_budget_used, next_restart_at,
                    created_at, updated_at
             FROM recovery_chains
             WHERE service_id = ?1
             ORDER BY created_at DESC, rowid DESC
             LIMIT 1",
            &[&service_id],
        )?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        let state = text_or(row, "state");
        if !matches!(
            state.as_str(),
            "active" | "waiting_restart" | "restart_failed" | "cancelled"
        ) {
            return Err(ReadModelError::storage(format!(
                "invalid stored recovery chain state `{state}`"
            )));
        }
        Ok(Some(RecoveryChainDto {
            chain_id: text_or(row, "id"),
            state,
            restart_attempt: u32_from(opt_int(row, "restart_attempt").unwrap_or(0)),
            restart_budget_used: u32_from(opt_int(row, "restart_budget_used").unwrap_or(0)),
            next_restart_at: opt_text(row, "next_restart_at"),
            created_at: text_or(row, "created_at"),
            updated_at: text_or(row, "updated_at"),
        }))
    }

    // -- Appearance settings ------------------------------------------------

    /// Resolves a selectable plugin theme (`plugin:<manifestId>:<themeId>`)
    /// from the same persisted source as `PluginHostService::theme_catalog`:
    /// live (`removed_at IS NULL`) plugin registrations whose contributions
    /// declare the theme and whose themes slot is enabled. Returns the theme's
    /// declared `appearance` (`light` / `dark`) when selectable; malformed,
    /// unknown, disabled, or archived themes yield `None`.
    fn selectable_plugin_theme_appearance(
        &self,
        theme_id: &str,
    ) -> Result<Option<String>, ReadModelError> {
        let Some((manifest_id, local_theme_id)) = split_plugin_theme_id(theme_id) else {
            return Ok(None);
        };
        let rows = self.db.read_json(
            "SELECT manifest_id, contributions_json, enabled_slots_json
             FROM registered_scripts
             WHERE removed_at IS NULL AND kind = 'plugin'
               AND contributions_json IS NOT NULL",
            &[],
        )?;
        for row in &rows {
            if text_or(row, "manifest_id") != manifest_id {
                continue;
            }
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
            let Some(theme) = contributions
                .themes
                .iter()
                .find(|theme| theme.id == local_theme_id)
            else {
                continue;
            };
            if enabled.is_enabled(PluginSlotKind::Themes, &theme.id) {
                return Ok(Some(theme.appearance.clone()));
            }
            return Ok(None);
        }
        Ok(None)
    }

    pub fn appearance_settings(&self) -> Result<AppearanceSettings, ReadModelError> {
        let revision = self.db.current_revision()?;
        let read_text = |key: &str, fallback: &str| -> Result<String, ReadModelError> {
            Ok(match self.read_setting(key)? {
                Some(Value::String(value)) => value,
                _ => fallback.to_string(),
            })
        };
        Ok(AppearanceSettings {
            revision,
            theme: read_text("theme", DEFAULT_THEME)?,
            preferred_light_theme: read_text(
                "preferred_light_theme",
                DEFAULT_PREFERRED_LIGHT_THEME,
            )?,
            preferred_dark_theme: read_text("preferred_dark_theme", DEFAULT_PREFERRED_DARK_THEME)?,
            density: read_text("density", DEFAULT_DENSITY)?,
        })
    }

    pub fn update_appearance_settings(
        &self,
        request: &UpdateAppearanceSettingsRequest,
    ) -> Result<AppearanceSettings, ReadModelError> {
        let mut updates: Vec<(&'static str, String)> = Vec::new();
        if let Some(theme) = &request.theme {
            if !BUILT_IN_THEMES.contains(&theme.as_str())
                && self.selectable_plugin_theme_appearance(theme)?.is_none()
            {
                return Err(ReadModelError::validation(format!(
                    "unsupported theme `{theme}`; expected system, notion-linear, cyberpunk-2077, or an enabled theme from a registered plugin"
                )));
            }
            updates.push(("theme", encode_setting_string(theme)));
        }
        if let Some(theme) = &request.preferred_light_theme {
            if !BUILT_IN_PREFERRED_THEMES.contains(&theme.as_str()) {
                match self.selectable_plugin_theme_appearance(theme)? {
                    Some(appearance) if appearance == "light" => {}
                    Some(appearance) => {
                        return Err(ReadModelError::validation(format!(
                            "unsupported preferredLightTheme `{theme}`; plugin theme appearance is `{appearance}`, expected `light`"
                        )))
                    }
                    None => {
                        return Err(ReadModelError::validation(format!(
                            "unsupported preferredLightTheme `{theme}`; expected notion-linear, cyberpunk-2077, or an enabled light theme from a registered plugin"
                        )))
                    }
                }
            }
            updates.push(("preferred_light_theme", encode_setting_string(theme)));
        }
        if let Some(theme) = &request.preferred_dark_theme {
            if !BUILT_IN_PREFERRED_THEMES.contains(&theme.as_str()) {
                match self.selectable_plugin_theme_appearance(theme)? {
                    Some(appearance) if appearance == "dark" => {}
                    Some(appearance) => {
                        return Err(ReadModelError::validation(format!(
                            "unsupported preferredDarkTheme `{theme}`; plugin theme appearance is `{appearance}`, expected `dark`"
                        )))
                    }
                    None => {
                        return Err(ReadModelError::validation(format!(
                            "unsupported preferredDarkTheme `{theme}`; expected notion-linear, cyberpunk-2077, or an enabled dark theme from a registered plugin"
                        )))
                    }
                }
            }
            updates.push(("preferred_dark_theme", encode_setting_string(theme)));
        }
        if let Some(density) = &request.density {
            if !DENSITIES.contains(&density.as_str()) {
                return Err(ReadModelError::validation(format!(
                    "unsupported density `{density}`; expected comfortable or compact"
                )));
            }
            updates.push(("density", encode_setting_string(density)));
        }
        if updates.is_empty() {
            return Err(ReadModelError::validation(
                "at least one appearance setting is required",
            ));
        }
        self.db.with_write_txn(|tx| {
            for (key, value_json) in &updates {
                upsert_setting_tx(tx, key, value_json)?;
            }
            Ok(())
        })?;
        self.appearance_settings()
    }

    // -- Notification read cursor -------------------------------------------

    pub fn mark_notifications_read(
        &self,
        through_activity_id: Option<i64>,
    ) -> Result<NotificationReadState, ReadModelError> {
        if let Some(id) = through_activity_id {
            if id < 0 {
                return Err(ReadModelError::validation(
                    "throughActivityId must be a non-negative activity id",
                ));
            }
        }
        let current = self.notification_read_cursor()?;
        let (_, latest_before) = self.notification_stats()?;
        let latest_cap = latest_before.unwrap_or(0);
        let requested = through_activity_id.unwrap_or(latest_cap).min(latest_cap);
        let next = current.max(requested);
        if next > current {
            self.db.with_write_txn(|tx| {
                upsert_setting_tx(tx, NOTIFICATION_READ_CURSOR_KEY, &next.to_string())?;
                Ok(())
            })?;
        }
        self.notification_read_state()
    }

    /// Marks individual notification activities read. Only rows whose activity
    /// is a notification (`notify` / `notification`) may be marked; any invalid
    /// id rejects the whole batch without writing. Already-read ids are a
    /// no-op that does not bump the revision.
    pub fn mark_notification_ids_read(
        &self,
        ids: &[i64],
    ) -> Result<NotificationReadState, ReadModelError> {
        let mut requested: Vec<i64> = Vec::with_capacity(ids.len());
        for &id in ids {
            if id <= 0 {
                return Err(ReadModelError::validation(
                    "notification ids must be positive activity ids",
                ));
            }
            requested.push(id);
        }
        requested.sort_unstable();
        requested.dedup();
        if requested.is_empty() {
            return self.notification_read_state();
        }

        let placeholders = vec!["?"; requested.len()].join(",");
        let params: Vec<&dyn rusqlite::ToSql> = requested
            .iter()
            .map(|id| id as &dyn rusqlite::ToSql)
            .collect();
        let lookup_sql =
            format!("SELECT id, entity_type FROM activities WHERE id IN ({placeholders})");
        let rows = self.db.read_json(&lookup_sql, &params)?;
        let mut found: HashMap<i64, String> = HashMap::new();
        for row in &rows {
            if let Some(id) = opt_int(row, "id") {
                found.insert(id, text_or(row, "entity_type"));
            }
        }
        for &id in &requested {
            match found.get(&id) {
                None => {
                    return Err(ReadModelError::not_found(format!(
                        "notification activity {id} was not found"
                    )))
                }
                Some(entity_type)
                    if entity_type == "notify" || entity_type == "notification" => {}
                Some(_) => {
                    return Err(ReadModelError::validation(format!(
                        "activity {id} is not a notification"
                    )))
                }
            }
        }

        let cursor = self.notification_read_cursor()?;
        let read_ids_sql =
            format!("SELECT activity_id FROM notification_reads WHERE activity_id IN ({placeholders})");
        let already_read: HashSet<i64> = self
            .db
            .read_json(&read_ids_sql, &params)?
            .iter()
            .filter_map(|row| opt_int(row, "activity_id"))
            .collect();
        let to_insert: Vec<i64> = requested
            .into_iter()
            .filter(|id| *id > cursor && !already_read.contains(id))
            .collect();
        if !to_insert.is_empty() {
            let read_at = now_rfc3339();
            self.db.with_write_txn(|tx| {
                for id in &to_insert {
                    tx.execute(
                        "INSERT OR IGNORE INTO notification_reads (activity_id, read_at)
                         VALUES (?1, ?2)",
                        params![id, &read_at],
                    )?;
                }
                Ok(())
            })?;
        }
        self.notification_read_state()
    }

    fn notification_read_state(&self) -> Result<NotificationReadState, ReadModelError> {
        let cursor = self.notification_read_cursor()?;
        let revision = self.db.current_revision()?;
        let (unread, latest) = self.notification_stats()?;
        Ok(NotificationReadState {
            revision,
            read_through_id: cursor,
            unread_notification_count: u32_from(unread),
            latest_notification_id: latest,
        })
    }

    fn read_setting(&self, key: &str) -> Result<Option<Value>, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT value_json FROM settings WHERE key = ?1",
            &[&key],
        )?;
        let Some(raw) = rows
            .first()
            .and_then(|row| row.get("value_json"))
            .and_then(Value::as_str)
        else {
            return Ok(None);
        };
        serde_json::from_str::<Value>(raw)
            .map(Some)
            .map_err(|error| ReadModelError::storage(format!("settings.{key} is not valid JSON: {error}")))
    }

    fn notification_read_cursor(&self) -> Result<i64, ReadModelError> {
        Ok(self
            .read_setting(NOTIFICATION_READ_CURSOR_KEY)?
            .and_then(|value| value.as_i64())
            .unwrap_or(0)
            .max(0))
    }

    fn notification_stats(&self) -> Result<(i64, Option<i64>), ReadModelError> {
        let cursor = self.notification_read_cursor()?;
        let unread_rows = self.db.read_json(
            "SELECT COUNT(*) AS n FROM activities a
             WHERE a.entity_type IN ('notify', 'notification')
               AND a.id > ?1
               AND NOT EXISTS (
                   SELECT 1 FROM notification_reads r WHERE r.activity_id = a.id
               )",
            &[&cursor],
        )?;
        let unread = unread_rows
            .first()
            .and_then(|row| opt_int(row, "n"))
            .unwrap_or(0)
            .max(0);
        let latest_rows = self.db.read_json(
            "SELECT MAX(id) AS latest FROM activities
             WHERE entity_type IN ('notify', 'notification')",
            &[],
        )?;
        let latest = latest_rows.first().and_then(|row| opt_int(row, "latest"));
        Ok((unread, latest))
    }
}

// ---------------------------------------------------------------------------
// Free helpers
// ---------------------------------------------------------------------------

fn encode_setting_string(value: &str) -> String {
    Value::String(value.to_string()).to_string()
}

/// Splits `plugin:<manifestId>:<themeId>` into its two non-empty segments.
/// Both manifest and theme IDs are colon-free by manifest schema, so any
/// empty segment or extra separator is rejected as malformed.
fn split_plugin_theme_id(value: &str) -> Option<(&str, &str)> {
    let rest = value.strip_prefix("plugin:")?;
    let (manifest_id, theme_id) = rest.split_once(':')?;
    if manifest_id.is_empty() || theme_id.is_empty() || theme_id.contains(':') {
        return None;
    }
    Some((manifest_id, theme_id))
}

fn upsert_setting_tx(
    tx: &rusqlite::Transaction<'_>,
    key: &str,
    value_json: &str,
) -> Result<(), DbError> {
    tx.execute(
        "INSERT INTO settings (key, value_json) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
        params![key, value_json],
    )?;
    Ok(())
}

fn slot_enabled(enabled: &Option<EnabledSlots>, kind: PluginSlotKind, slot_id: &str) -> bool {
    match enabled {
        Some(slots) => slots.is_enabled(kind, slot_id),
        // Legacy rows without an enabled_slots_json snapshot follow the
        // declared contribution list (same fallback as package_detail).
        None => true,
    }
}

fn manifest_inputs(manifest_json: Option<&str>) -> Vec<Value> {
    manifest_json
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|manifest| manifest.get("inputs").and_then(Value::as_array).cloned())
        .unwrap_or_default()
}

fn execution_card_from_row(row: &ReadRow) -> Result<ExecutionCard, ReadModelError> {
    Ok(ExecutionCard {
        execution_id: text_or(row, "execution_id"),
        request_id: text_or(row, "request_id"),
        registration_id: text_or(row, "registration_id"),
        status: parse_stored::<ExecutionState>(&text_or(row, "state"))?,
        attempt: u32_from(opt_int(row, "attempt_count").unwrap_or(0)),
        run_id: opt_text(row, "run_id"),
        trigger_type: opt_text(row, "trigger_type"),
        principal_type: opt_text(row, "principal_type"),
        principal_id: opt_text(row, "principal_id"),
        started_at: opt_text(row, "started_at"),
        finished_at: opt_text(row, "finished_at"),
        next_retry_at: opt_text(row, "next_retry_at"),
        exit_code: opt_int(row, "exit_code"),
        failure_reason: parse_opt_failure(opt_text(row, "failure_reason"))?,
        inputs_summary: opt_text(row, "inputs_summary"),
        stage: None,
        progress: None,
    })
}

#[derive(Debug, Clone, Copy, Default)]
struct TaskStats {
    stopping: u32,
    running: u32,
    waiting_retry: u32,
    active: u32,
    queued: u32,
}

fn task_summary_kind(available: bool, stats: &TaskStats, terminal_attention: bool) -> SummaryKind {
    if !available {
        SummaryKind::Unavailable
    } else if stats.stopping > 0 {
        SummaryKind::Stopping
    } else if stats.running > 0 {
        SummaryKind::Running
    } else if stats.waiting_retry > 0 || stats.queued > 0 {
        SummaryKind::Waiting
    } else if terminal_attention {
        SummaryKind::Attention
    } else {
        SummaryKind::Idle
    }
}

fn service_summary_kind(
    available: bool,
    session_state: Option<ServiceState>,
    chain_state: Option<&str>,
) -> SummaryKind {
    if !available {
        return SummaryKind::Unavailable;
    }
    match session_state {
        Some(ServiceState::Stopping) => SummaryKind::Stopping,
        Some(ServiceState::Ready) => SummaryKind::Running,
        Some(ServiceState::Starting) | Some(ServiceState::RunningNotReady) => {
            SummaryKind::Waiting
        }
        Some(ServiceState::Crashed)
        | Some(ServiceState::StartFailed)
        | Some(ServiceState::RestartFailed)
        | Some(ServiceState::WaitingRestart) => SummaryKind::Attention,
        Some(ServiceState::Stopped) | None => {
            if chain_state == Some("waiting_restart") {
                SummaryKind::Attention
            } else {
                SummaryKind::Idle
            }
        }
    }
}

fn service_session_active(state: ServiceState) -> bool {
    matches!(
        state,
        ServiceState::Starting
            | ServiceState::Ready
            | ServiceState::RunningNotReady
            | ServiceState::WaitingRestart
            | ServiceState::Stopping
    )
}

fn effective_service_state(
    current_session: Option<&ServiceSessionDto>,
    chain: Option<&RecoveryChainDto>,
) -> ServiceState {
    match current_session {
        Some(session) => session.state,
        None => {
            if chain.is_some_and(|chain| chain.state == "waiting_restart") {
                ServiceState::WaitingRestart
            } else {
                ServiceState::Stopped
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Activity mapping
// ---------------------------------------------------------------------------

struct ActivityResolver<'a> {
    db: &'a Database,
    /// registration id -> (kind, removed)
    scripts: HashMap<String, (String, bool)>,
    /// task definition id -> registration id
    tasks: HashMap<String, String>,
    /// service definition id -> registration id
    services: HashMap<String, String>,
    /// request id -> registration id
    requests: HashMap<String, String>,
    /// execution id -> (registration id, request id)
    executions: HashMap<String, (String, String)>,
    /// attempt id -> (registration id, request id)
    attempts: HashMap<String, (String, String)>,
}

impl<'a> ActivityResolver<'a> {
    fn new(db: &'a Database) -> Result<Self, ReadModelError> {
        let mut scripts = HashMap::new();
        for row in db.read_json(
            "SELECT id, kind, removed_at FROM registered_scripts",
            &[],
        )? {
            let id = text_or(&row, "id");
            scripts.insert(
                id,
                (text_or(&row, "kind"), opt_text(&row, "removed_at").is_some()),
            );
        }
        let mut tasks = HashMap::new();
        for row in db.read_json("SELECT id, registration_id FROM task_definitions", &[])? {
            tasks.insert(text_or(&row, "id"), text_or(&row, "registration_id"));
        }
        let mut services = HashMap::new();
        for row in db.read_json("SELECT id, registration_id FROM service_definitions", &[])? {
            services.insert(text_or(&row, "id"), text_or(&row, "registration_id"));
        }
        Ok(Self {
            db,
            scripts,
            tasks,
            services,
            requests: HashMap::new(),
            executions: HashMap::new(),
            attempts: HashMap::new(),
        })
    }

    fn is_removed(&self, registration_id: &Option<String>) -> bool {
        registration_id
            .as_ref()
            .and_then(|id| self.scripts.get(id))
            .is_some_and(|(_, removed)| *removed)
    }

    /// Route for a registration: live detail route, or the read-only history
    /// route once the registration has been removed (doc/04 §4.1/§4.5).
    fn route(&self, registration_id: &str) -> Option<String> {
        let (kind, removed) = self.scripts.get(registration_id)?;
        if *removed {
            return Some(format!("/history/removed/{registration_id}"));
        }
        match kind.as_str() {
            "task" => Some(format!("/tasks/{registration_id}")),
            "service" => Some(format!("/services/{registration_id}")),
            "plugin" => Some(format!("/plugins/{registration_id}")),
            _ => None,
        }
    }

    fn registration_of_request(
        &mut self,
        request_id: &str,
    ) -> Result<Option<String>, ReadModelError> {
        if let Some(reg) = self.requests.get(request_id) {
            return Ok(Some(reg.clone()));
        }
        let rows = self.db.read_json(
            "SELECT registration_id FROM task_requests WHERE id = ?1",
            &[&request_id],
        )?;
        let reg = rows.first().and_then(|row| opt_text(row, "registration_id"));
        if let Some(reg) = &reg {
            self.requests.insert(request_id.to_string(), reg.clone());
        }
        Ok(reg)
    }

    fn registration_of_execution(
        &mut self,
        execution_id: &str,
    ) -> Result<Option<String>, ReadModelError> {
        if let Some((reg, _)) = self.executions.get(execution_id) {
            return Ok(Some(reg.clone()));
        }
        let rows = self.db.read_json(
            "SELECT t.registration_id AS registration_id, e.request_id AS request_id
             FROM executions e JOIN task_definitions t ON t.id = e.task_id
             WHERE e.id = ?1",
            &[&execution_id],
        )?;
        let found = rows.first().map(|row| {
            (
                text_or(row, "registration_id"),
                text_or(row, "request_id"),
            )
        });
        if let Some((reg, request_id)) = &found {
            self.executions
                .insert(execution_id.to_string(), (reg.clone(), request_id.clone()));
        }
        Ok(found.map(|(reg, _)| reg))
    }

    fn registration_of_attempt(
        &mut self,
        attempt_id: &str,
    ) -> Result<Option<String>, ReadModelError> {
        if let Some((reg, _)) = self.attempts.get(attempt_id) {
            return Ok(Some(reg.clone()));
        }
        let rows = self.db.read_json(
            "SELECT t.registration_id AS registration_id, e.request_id AS request_id
             FROM attempts a
             JOIN executions e ON e.id = a.execution_id
             JOIN task_definitions t ON t.id = e.task_id
             WHERE a.id = ?1",
            &[&attempt_id],
        )?;
        let found = rows.first().map(|row| {
            (
                text_or(row, "registration_id"),
                text_or(row, "request_id"),
            )
        });
        if let Some((reg, request_id)) = &found {
            self.attempts
                .insert(attempt_id.to_string(), (reg.clone(), request_id.clone()));
        }
        Ok(found.map(|(reg, _)| reg))
    }

    fn resolve_notification(&mut self, payload: Option<&Value>) -> (Option<String>, Option<String>) {
        let entity_type = payload
            .and_then(|p| p.get("entityType"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let entity_id = payload
            .and_then(|p| p.get("entityId"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let (registration_id, route) = match entity_type {
            "task" => {
                // `NotificationActivation::task` stores the registration id.
                let route = self.route(entity_id);
                let reg = route.as_ref().map(|_| entity_id.to_string());
                (reg, route)
            }
            "service" => {
                // Host-generated service notifications carry the service
                // definition id; accept a registration id too.
                let reg = self
                    .services
                    .get(entity_id)
                    .cloned()
                    .or_else(|| {
                        self.scripts
                            .get(entity_id)
                            .filter(|(kind, _)| kind == "service")
                            .map(|_| entity_id.to_string())
                    });
                let route = reg.as_deref().and_then(|id| self.route(id));
                (reg, route)
            }
            "gateway" => (None, Some("/gateway".to_string())),
            "activity" | "system" => (None, Some("/activity".to_string())),
            _ => (None, None),
        };
        // Payloads written by the notification dispatcher record the host
        // activation route; use it when entity resolution found no route.
        let route = route.or_else(|| {
            payload
                .and_then(|p| p.get("route"))
                .and_then(Value::as_str)
                .filter(|route| route.starts_with('/'))
                .map(str::to_string)
        });
        (registration_id, route)
    }

    fn map_row(&mut self, row: &ReadRow) -> Result<ActivityItem, ReadModelError> {
        let id = opt_int(row, "id").unwrap_or(0);
        let entity_type = text_or(row, "entity_type");
        let entity_id = text_or(row, "entity_id");
        let kind = text_or(row, "kind");
        let message = text_or(row, "message");
        let created_at = text_or(row, "created_at");
        let payload = opt_text(row, "payload_json").and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
        let category = activity_category(&entity_type);

        let (registration_id, navigate_to) = match entity_type.as_str() {
            "request" => {
                let reg = self.registration_of_request(&entity_id)?;
                let nav = reg.as_deref().and_then(|id| self.route(id));
                (reg, nav)
            }
            "execution" => {
                let reg = self.registration_of_execution(&entity_id)?;
                let nav = reg.as_deref().and_then(|id| self.route(id));
                (reg, nav)
            }
            "attempt" => {
                let reg = self.registration_of_attempt(&entity_id)?;
                let nav = reg.as_deref().and_then(|id| self.route(id));
                (reg, nav)
            }
            "service" => {
                // Service Activity rows normally carry the service definition
                // id; registration lifecycle rows (`registration_created`,
                // `registration_updated`, ...) carry the registration id.
                let reg = self
                    .services
                    .get(&entity_id)
                    .cloned()
                    .or_else(|| {
                        self.scripts
                            .get(&entity_id)
                            .filter(|(kind, _)| kind == "service")
                            .map(|_| entity_id.clone())
                    });
                let nav = reg.as_deref().and_then(|id| self.route(id));
                (reg, nav)
            }
            "task" => {
                // Registration lifecycle rows use the registration id; other
                // task rows may reference the task definition id.
                let reg = self
                    .scripts
                    .get(&entity_id)
                    .filter(|(kind, _)| kind == "task")
                    .map(|_| entity_id.clone())
                    .or_else(|| self.tasks.get(&entity_id).cloned());
                let nav = reg.as_deref().and_then(|id| self.route(id));
                (reg, nav)
            }
            "plugin" => {
                if self.scripts.contains_key(&entity_id) {
                    (Some(entity_id.clone()), self.route(&entity_id))
                } else {
                    (None, None)
                }
            }
            "gateway" => (None, Some("/gateway".to_string())),
            "protocol" => (None, None),
            "notify" | "notification" => self.resolve_notification(payload.as_ref()),
            _ => (None, Some("/activity".to_string())),
        };

        let severity = activity_severity(&entity_type, &kind, payload.as_ref());
        Ok(ActivityItem {
            id,
            category,
            severity,
            entity_type,
            entity_id,
            registration_id,
            kind,
            message,
            created_at,
            navigate_to,
            payload,
        })
    }
}

fn activity_category(entity_type: &str) -> ActivityCategory {
    match entity_type {
        "request" | "execution" | "attempt" | "task" => ActivityCategory::Task,
        "service" => ActivityCategory::Service,
        "plugin" => ActivityCategory::Plugin,
        "gateway" => ActivityCategory::Gateway,
        "notify" | "notification" => ActivityCategory::Notify,
        "protocol" => ActivityCategory::Protocol,
        _ => ActivityCategory::System,
    }
}

/// Escapes `%`, `_` and `\` so user search terms are matched literally inside
/// a `LIKE ? ESCAPE '\'` pattern.
fn like_pattern(query: &str) -> String {
    let mut pattern = String::with_capacity(query.len() + 2);
    pattern.push('%');
    for ch in query.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            pattern.push('\\');
        }
        pattern.push(ch);
    }
    pattern.push('%');
    pattern
}

fn activity_severity(
    entity_type: &str,
    kind: &str,
    payload: Option<&Value>,
) -> ActivitySeverity {
    if matches!(entity_type, "notify" | "notification") {
        return match payload
            .and_then(|p| p.get("level"))
            .and_then(Value::as_str)
        {
            Some("error") => ActivitySeverity::Error,
            Some("warning") => ActivitySeverity::Warning,
            _ => ActivitySeverity::Info,
        };
    }
    let lower = kind.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|needle| lower.contains(needle));
    if has(&[
        "failed",
        "failure",
        "exhausted",
        "error",
        "crashed",
        "timed_out",
        "timeout",
        "interrupted",
        "degraded",
    ]) {
        ActivitySeverity::Error
    } else if has(&[
        "retry", "waiting", "restart", "cancel", "skip", "replaced", "stopping", "queue",
        "warning",
    ]) {
        ActivitySeverity::Warning
    } else {
        ActivitySeverity::Info
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn models() -> ReadModels {
        ReadModels::new(Arc::new(Database::open_in_memory().unwrap()))
    }

    fn insert_activity(db: &Database, entity_type: &str, entity_id: &str, kind: &str, payload: Option<Value>) {
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO activities (entity_type, entity_id, kind, message, payload_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, '2026-01-01T00:00:00.000Z')",
                params![
                    entity_type,
                    entity_id,
                    kind,
                    format!("message-{kind}"),
                    payload.map(|p| p.to_string())
                ],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn insert_script(
        db: &Database,
        id: &str,
        kind: &str,
        manifest_id: &str,
        name: &str,
        manifest_json: Option<Value>,
        removed: bool,
    ) {
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO registered_scripts
                    (id, path, manifest_id, name, version, kind, manifest_json,
                     trusted, available, removed_at, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, '1.0.0', ?5, ?6, 1, 1, ?7,
                         '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')",
                params![
                    id,
                    format!("C:\\Scripts\\{id}"),
                    manifest_id,
                    name,
                    kind,
                    manifest_json.map(|value| value.to_string()),
                    if removed {
                        Some("2026-01-02T00:00:00.000Z")
                    } else {
                        None
                    },
                ],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn insert_activity_message(
        db: &Database,
        entity_type: &str,
        entity_id: &str,
        kind: &str,
        message: &str,
        payload: Option<Value>,
    ) -> i64 {
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO activities (entity_type, entity_id, kind, message, payload_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, '2026-01-01T00:00:00.000Z')",
                params![
                    entity_type,
                    entity_id,
                    kind,
                    message,
                    payload.map(|p| p.to_string())
                ],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .unwrap()
    }

    #[test]
    fn appearance_defaults_match_first_start_migration_and_updates_bump_revision() {
        let models = models();
        let initial = models.appearance_settings().unwrap();
        assert_eq!(initial.theme, "system");
        assert_eq!(initial.preferred_light_theme, "notion-linear");
        assert_eq!(initial.preferred_dark_theme, "cyberpunk-2077");
        assert_eq!(initial.density, "comfortable");

        let updated = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                theme: Some("cyberpunk-2077".to_string()),
                density: Some("compact".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(updated.theme, "cyberpunk-2077");
        assert_eq!(updated.density, "compact");
        assert_eq!(updated.preferred_light_theme, "notion-linear");
        assert!(updated.revision > initial.revision);

        let reread = models.appearance_settings().unwrap();
        assert_eq!(reread.theme, "cyberpunk-2077");
        assert_eq!(reread.density, "compact");
        assert_eq!(reread.revision, updated.revision);
    }

    #[test]
    fn appearance_update_rejects_unknown_or_non_builtin_values_without_writing() {
        let models = models();
        let before = models.appearance_settings().unwrap();

        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                theme: Some("tokyo-night".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);

        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                theme: Some("plugin:com.example:dark".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);

        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                preferred_light_theme: Some("system".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);

        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                density: Some("cozy".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);

        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest::default())
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);

        // A partially invalid update must not persist its valid fields.
        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                density: Some("compact".to_string()),
                theme: Some("tokyo-night".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);

        let after = models.appearance_settings().unwrap();
        assert_eq!(after.theme, before.theme);
        assert_eq!(after.density, before.density);
        assert_eq!(after.revision, before.revision);
    }

    fn insert_theme_plugin(
        db: &Database,
        id: &str,
        manifest_id: &str,
        themes: Value,
        enabled_themes: Value,
    ) {
        insert_plugin_row(
            db,
            id,
            manifest_id,
            "Theme Plugin",
            json!({ "themes": themes }),
            json!({
                "sidebarPages": {},
                "dashboardWidgets": {},
                "detailTabs": {},
                "detailActions": {},
                "themes": enabled_themes
            }),
            json!([]),
        );
    }

    #[test]
    fn plugin_theme_settings_persist_while_registered_and_enabled_and_reject_when_removed() {
        let db = Arc::new(Database::open_in_memory().unwrap());
        let models = ReadModels::new(db.clone());
        insert_theme_plugin(
            &db,
            "p-theme",
            "home.example.theme",
            json!([
                {
                    "id": "dawn",
                    "name": "Dawn",
                    "appearance": "light",
                    "extends": "notion-linear",
                    "file": "themes/dawn.json"
                },
                {
                    "id": "midnight",
                    "name": "Midnight",
                    "appearance": "dark",
                    "extends": "cyberpunk-2077",
                    "file": "themes/midnight.json"
                }
            ]),
            json!({ "dawn": true, "midnight": true }),
        );

        let saved = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                theme: Some("plugin:home.example.theme:midnight".to_string()),
                preferred_light_theme: Some("plugin:home.example.theme:dawn".to_string()),
                preferred_dark_theme: Some("plugin:home.example.theme:midnight".to_string()),
                density: None,
            })
            .unwrap();
        assert_eq!(saved.theme, "plugin:home.example.theme:midnight");
        assert_eq!(saved.preferred_light_theme, "plugin:home.example.theme:dawn");
        assert_eq!(saved.preferred_dark_theme, "plugin:home.example.theme:midnight");

        // The plugin theme IDs round-trip through the persisted settings store.
        let reread = models.appearance_settings().unwrap();
        assert_eq!(reread.theme, saved.theme);
        assert_eq!(reread.preferred_light_theme, saved.preferred_light_theme);
        assert_eq!(reread.preferred_dark_theme, saved.preferred_dark_theme);

        // Unknown, malformed, and disabled plugin themes are rejected without writes.
        for bad in [
            "plugin:home.example.other:midnight",
            "plugin:home.example.theme:missing",
            "plugin:home.example.theme",
            "plugin::midnight",
            "plugin:home.example.theme:midnight:extra",
        ] {
            let before = models.appearance_settings().unwrap();
            let err = models
                .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                    theme: Some(bad.to_string()),
                    ..Default::default()
                })
                .unwrap_err();
            assert_eq!(err.code, ReadModelErrorCode::Validation, "theme={bad}");
            assert_eq!(models.appearance_settings().unwrap().revision, before.revision);
        }
        db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE registered_scripts SET enabled_slots_json = ?1 WHERE id = 'p-theme'",
                params![json!({
                    "sidebarPages": {},
                    "dashboardWidgets": {},
                    "detailTabs": {},
                    "detailActions": {},
                    "themes": { "dawn": true, "midnight": false }
                })
                .to_string()],
            )?;
            Ok(())
        })
        .unwrap();
        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                theme: Some("plugin:home.example.theme:midnight".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);

        // Removing (archiving) the plugin removes its themes from the selectable set.
        db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE registered_scripts
                 SET removed_at = '2026-01-02T00:00:00.000Z'
                 WHERE id = 'p-theme'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        let before_removed = models.appearance_settings().unwrap();
        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                theme: Some("plugin:home.example.theme:dawn".to_string()),
                preferred_light_theme: Some("plugin:home.example.theme:dawn".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);
        let after_removed = models.appearance_settings().unwrap();
        assert_eq!(after_removed.theme, before_removed.theme);
        assert_eq!(
            after_removed.preferred_light_theme,
            before_removed.preferred_light_theme
        );
        assert_eq!(after_removed.revision, before_removed.revision);
    }

    #[test]
    fn plugin_preferred_themes_must_match_slot_appearance_while_builtins_are_unchanged() {
        let db = Arc::new(Database::open_in_memory().unwrap());
        let models = ReadModels::new(db.clone());
        insert_theme_plugin(
            &db,
            "p-theme",
            "home.example.theme",
            json!([
                {
                    "id": "dawn",
                    "name": "Dawn",
                    "appearance": "light",
                    "extends": "notion-linear",
                    "file": "themes/dawn.json"
                },
                {
                    "id": "midnight",
                    "name": "Midnight",
                    "appearance": "dark",
                    "extends": "cyberpunk-2077",
                    "file": "themes/midnight.json"
                }
            ]),
            json!({ "dawn": true, "midnight": true }),
        );

        // A dark plugin theme cannot fill preferredLightTheme and a light one
        // cannot fill preferredDarkTheme.
        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                preferred_light_theme: Some("plugin:home.example.theme:midnight".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);
        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                preferred_dark_theme: Some("plugin:home.example.theme:dawn".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);

        // Matching plugin themes are accepted in their semantic slot.
        let saved = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                preferred_light_theme: Some("plugin:home.example.theme:dawn".to_string()),
                preferred_dark_theme: Some("plugin:home.example.theme:midnight".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(saved.preferred_light_theme, "plugin:home.example.theme:dawn");
        assert_eq!(saved.preferred_dark_theme, "plugin:home.example.theme:midnight");

        // The explicit preference accepts either plugin appearance as-is.
        let explicit = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                theme: Some("plugin:home.example.theme:dawn".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(explicit.theme, "plugin:home.example.theme:dawn");

        // Built-in preferred theme behavior is unchanged: both built-ins remain
        // accepted in either slot, and `system` is still rejected there.
        let builtin = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                preferred_light_theme: Some("cyberpunk-2077".to_string()),
                preferred_dark_theme: Some("notion-linear".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(builtin.preferred_light_theme, "cyberpunk-2077");
        assert_eq!(builtin.preferred_dark_theme, "notion-linear");
        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                preferred_light_theme: Some("system".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);
        let err = models
            .update_appearance_settings(&UpdateAppearanceSettingsRequest {
                preferred_dark_theme: Some("plugin:home.example.missing:dawn".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(err.code, ReadModelErrorCode::Validation);
    }

    #[test]
    fn notification_cursor_counts_unread_and_is_monotonic() {
        let models = models();
        let db = models.database();
        let baseline = models.shell_navigation().unwrap();
        assert_eq!(baseline.unread_notification_count, 0);
        assert_eq!(baseline.latest_notification_id, None);

        insert_activity(&db, "notify", "reg-1", "notification", Some(json!({"level": "warning"})));
        insert_activity(&db, "request", "req-1", "request_started", None);
        insert_activity(&db, "notify", "reg-1", "notification", Some(json!({"level": "error"})));

        let nav = models.shell_navigation().unwrap();
        assert_eq!(nav.unread_notification_count, 2);
        assert!(nav.latest_notification_id.is_some());
        let latest = nav.latest_notification_id.unwrap();

        // Marking through the first notification leaves the second unread.
        let partial = models.mark_notifications_read(Some(latest - 1)).unwrap();
        assert_eq!(partial.read_through_id, latest - 1);
        assert_eq!(partial.unread_notification_count, 1);

        // Cursor never moves backwards, and ids past the latest are clamped.
        let clamped = models.mark_notifications_read(Some(1_000_000)).unwrap();
        assert_eq!(clamped.read_through_id, latest);
        assert_eq!(clamped.unread_notification_count, 0);
        let backwards = models.mark_notifications_read(Some(1)).unwrap();
        assert_eq!(backwards.read_through_id, latest);
        assert_eq!(backwards.unread_notification_count, 0);

        // New notifications after the cursor become unread again.
        insert_activity(&db, "notify", "reg-2", "notification", Some(json!({"level": "info"})));
        let nav = models.shell_navigation().unwrap();
        assert_eq!(nav.unread_notification_count, 1);
        assert!(nav.latest_notification_id.unwrap() > latest);

        let all = models.mark_notifications_read(None).unwrap();
        assert_eq!(all.unread_notification_count, 0);
        assert_eq!(all.latest_notification_id, nav.latest_notification_id);
    }

    #[test]
    fn activity_page_maps_categories_severity_routes_and_filters() {
        let models = models();
        let db = models.database();
        insert_activity(&db, "notify", "reg-1", "notification", Some(json!({"level": "warning"})));
        insert_activity(&db, "gateway", "gateway", "gateway_error", None);
        insert_activity(&db, "protocol", "proto", "protocol_warning", None);
        insert_activity(&db, "custom_stream", "x", "something_happened", None);

        let page = models.activity_page(&ActivityQuery::default()).unwrap();
        assert_eq!(page.items.len(), 4);
        // Newest first.
        assert!(page.items[0].id > page.items[3].id);
        let by_kind = |kind: &str| page.items.iter().find(|item| item.kind == kind).unwrap();

        let notify = by_kind("notification");
        assert_eq!(notify.category, ActivityCategory::Notify);
        assert_eq!(notify.severity, ActivitySeverity::Warning);
        // Unresolvable registration -> no fabricated route.
        assert_eq!(notify.navigate_to, None);

        let gateway = by_kind("gateway_error");
        assert_eq!(gateway.category, ActivityCategory::Gateway);
        assert_eq!(gateway.severity, ActivitySeverity::Error);
        assert_eq!(gateway.navigate_to.as_deref(), Some("/gateway"));

        assert_eq!(by_kind("protocol_warning").category, ActivityCategory::Protocol);
        let system = by_kind("something_happened");
        assert_eq!(system.category, ActivityCategory::System);
        assert_eq!(system.navigate_to.as_deref(), Some("/activity"));

        // Category + severity filters, and id-cursor pagination.
        let only_notify = models
            .activity_page(&ActivityQuery {
                category: Some(ActivityCategory::Notify),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(only_notify.items.len(), 1);
        assert_eq!(only_notify.items[0].id, notify.id);

        let errors = models
            .activity_page(&ActivityQuery {
                severity: Some(ActivitySeverity::Error),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(errors.items.len(), 1);
        assert_eq!(errors.items[0].id, gateway.id);

        let newest = page.items[0].id;
        let older = models
            .activity_page(&ActivityQuery {
                before_id: Some(newest),
                limit: Some(2),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(older.items.len(), 2);
        assert!(older.items.iter().all(|item| item.id < newest));
        assert_eq!(older.next_cursor, Some(older.items[1].id));
    }

    #[test]
    fn archived_registration_detail_returns_snapshot_and_paginated_activities() {
        let models = models();
        let db = models.database();
        insert_script(
            &db,
            "reg-arch",
            "task",
            "demo.backup",
            "Daily Backup",
            Some(json!({ "icon": "bolt", "description": "Nightly backup" })),
            true,
        );
        insert_script(&db, "reg-other", "task", "demo.other", "Other", None, true);
        insert_script(&db, "reg-live", "task", "demo.live", "Live", None, false);
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO task_requests
                    (id, registration_id, trigger_type, principal_type, principal_id,
                     package_generation, outcome, status, created_at, updated_at)
                 VALUES ('req-arch', 'reg-arch', 'manual', 'user', 'local', 0,
                         'started', 'started', '2026-01-01T00:00:00.000Z',
                         '2026-01-01T00:00:00.000Z')",
                [],
            )?;
            Ok(())
        })
        .unwrap();

        insert_activity_message(
            &db,
            "task",
            "reg-arch",
            "registration_created",
            "Registered",
            Some(json!({ "manifestId": "demo.backup", "version": "1.0.0" })),
        );
        insert_activity_message(
            &db,
            "request",
            "req-arch",
            "request_admitted",
            "Admitted",
            Some(json!({ "registrationId": "reg-arch" })),
        );
        insert_activity_message(
            &db,
            "task",
            "reg-arch",
            "registration_archived",
            "Archived",
            Some(json!({ "kind": "task", "manifestId": "demo.backup" })),
        );
        insert_activity_message(
            &db,
            "task",
            "reg-other",
            "registration_archived",
            "Other archived",
            None,
        );

        let detail = models
            .archived_registration_detail("reg-arch", None, Some(2))
            .unwrap();
        assert_eq!(detail.registration_id, "reg-arch");
        assert_eq!(detail.name, "Daily Backup");
        assert_eq!(detail.kind, "task");
        assert_eq!(detail.manifest_id, "demo.backup");
        assert_eq!(detail.version.as_deref(), Some("1.0.0"));
        assert_eq!(detail.path, "C:\\Scripts\\reg-arch");
        assert_eq!(detail.removed_at, "2026-01-02T00:00:00.000Z");
        assert_eq!(detail.created_at, "2026-01-01T00:00:00.000Z");
        assert_eq!(detail.updated_at, "2026-01-01T00:00:00.000Z");
        assert_eq!(detail.icon.as_deref(), Some("bolt"));
        assert_eq!(detail.description.as_deref(), Some("Nightly backup"));

        // Only activities tied to this registration, newest first.
        assert_eq!(detail.activities.len(), 2);
        assert_eq!(detail.activities[0].kind, "registration_archived");
        assert_eq!(detail.activities[1].kind, "request_admitted");
        assert_eq!(
            detail.activities[1].registration_id.as_deref(),
            Some("reg-arch")
        );
        assert!(detail
            .activities
            .iter()
            .all(|item| item.kind != "Other archived" && item.entity_id != "reg-other"));

        // Cursor pagination continues with `id < cursor`.
        let cursor = detail.next_cursor.expect("next cursor");
        assert_eq!(cursor, detail.activities.last().unwrap().id);
        let second = models
            .archived_registration_detail("reg-arch", Some(cursor), Some(2))
            .unwrap();
        assert_eq!(second.activities.len(), 1);
        assert_eq!(second.activities[0].kind, "registration_created");
        assert_eq!(second.next_cursor, None);

        // Live and missing registrations are rejected as not_found.
        let live = models
            .archived_registration_detail("reg-live", None, None)
            .unwrap_err();
        assert_eq!(live.code, ReadModelErrorCode::NotFound);
        let missing = models
            .archived_registration_detail("missing", None, None)
            .unwrap_err();
        assert_eq!(missing.code, ReadModelErrorCode::NotFound);
        let negative = models
            .archived_registration_detail("reg-arch", Some(-1), None)
            .unwrap_err();
        assert_eq!(negative.code, ReadModelErrorCode::Validation);
    }

    #[test]
    fn search_matches_registrations_plugin_pages_and_activities_without_removed_rows() {
        let models = models();
        let db = models.database();
        insert_script(&db, "reg-task", "task", "demo.backup", "Daily Backup", None, false);
        insert_script(&db, "reg-service", "service", "demo.media", "Media Server", None, false);
        insert_script(
            &db,
            "reg-plugin",
            "plugin",
            "demo.studio",
            "Studio Plugin",
            Some(json!({
                "contributions": {
                    "sidebarPages": [{
                        "id": "canvas",
                        "title": "Studio Canvas",
                        "icon": "sparkles"
                    }]
                }
            })),
            false,
        );
        insert_script(
            &db,
            "reg-removed",
            "task",
            "demo.removed",
            "Removed Backup",
            None,
            true,
        );
        insert_activity_message(
            &db,
            "notify",
            "reg-task",
            "notification",
            "Backup failed",
            Some(json!({
                "level": "error",
                "entityType": "task",
                "entityId": "reg-task"
            })),
        );
        insert_activity_message(
            &db,
            "gateway",
            "gateway",
            "gateway_error",
            "Gateway stopped",
            None,
        );

        let backup = models.search_shell(" backup ", None).unwrap();
        assert_eq!(backup.query, "backup");
        assert!(!backup.truncated);
        let entries: Vec<(&str, &str, &str)> = backup
            .results
            .iter()
            .map(|item| (item.category.as_str(), item.id.as_str(), item.path.as_str()))
            .collect();
        assert!(entries.contains(&("registration", "reg-task", "/tasks/reg-task")));
        let activity = backup
            .results
            .iter()
            .find(|item| item.category == "activity")
            .unwrap();
        assert_eq!(activity.title, "Backup failed");
        assert_eq!(activity.path, "/tasks/reg-task");
        assert!(!backup
            .results
            .iter()
            .any(|item| item.id == "reg-removed" || item.title.contains("Removed")));

        let canvas = models.search_shell("canvas", None).unwrap();
        assert_eq!(canvas.results.len(), 1);
        let page = &canvas.results[0];
        assert_eq!(page.category, "pluginPage");
        assert_eq!(page.title, "Studio Canvas");
        assert_eq!(page.path, "/plugins/reg-plugin/canvas");
        assert_eq!(page.icon.as_deref(), Some("sparkles"));
        assert_eq!(page.kind.as_deref(), Some("plugin"));

        let studio = models.search_shell("studio plugin", None).unwrap();
        assert!(studio
            .results
            .iter()
            .any(|item| item.category == "registration" && item.id == "reg-plugin"));
        assert!(studio
            .results
            .iter()
            .any(|item| item.category == "pluginPage"
                && item.path == "/plugins/reg-plugin/canvas"));

        let limited = models.search_shell("studio", Some(1)).unwrap();
        assert_eq!(limited.results.len(), 1);
        assert!(limited.truncated);

        let empty = models.search_shell("   ", None).unwrap();
        assert!(empty.results.is_empty());
        assert!(!empty.truncated);

        // LIKE wildcards are matched literally, not as wildcards.
        let wildcard = models.search_shell("%", None).unwrap();
        assert!(wildcard.results.is_empty());
    }

    #[test]
    fn notification_page_paginates_and_persists_per_id_read_state() {
        let empty_models = models();
        let empty = empty_models
            .notification_page(&NotificationQuery::default())
            .unwrap();
        assert!(empty.items.is_empty());
        assert_eq!(empty.next_cursor, None);
        assert_eq!(empty.unread_count, 0);
        assert_eq!(empty.latest_notification_id, None);

        let models = models();
        let db = models.database();
        insert_script(&db, "reg-task", "task", "demo.backup", "Daily Backup", None, false);
        let first = insert_activity_message(
            &db,
            "notify",
            "reg-1",
            "notification",
            "First",
            Some(json!({
                "level": "warning",
                "entityType": "task",
                "entityId": "reg-task"
            })),
        );
        let other = insert_activity_message(
            &db,
            "request",
            "req-1",
            "request_started",
            "Request started",
            None,
        );
        let second = insert_activity_message(
            &db,
            "notify",
            "reg-1",
            "notification",
            "Second",
            Some(json!({
                "level": "error",
                "title": "Backup failed",
                "message": "exit code 1",
                "entityType": "task",
                "entityId": "reg-task"
            })),
        );
        let third = insert_activity_message(
            &db,
            "notification",
            "sys",
            "notification",
            "Third",
            Some(json!({"level": "info"})),
        );

        let page = models.notification_page(&NotificationQuery::default()).unwrap();
        assert_eq!(page.items.len(), 3);
        assert_eq!(page.unread_count, 3);
        assert_eq!(page.latest_notification_id, Some(third));
        assert!(page.items.iter().all(|item| item.id != other));
        assert_eq!(page.items[0].id, third);
        assert!(!page.items[0].read);

        let second_item = page.items.iter().find(|item| item.id == second).unwrap();
        assert_eq!(second_item.title, "Backup failed");
        assert_eq!(second_item.body.as_deref(), Some("exit code 1"));
        assert_eq!(second_item.level, ActivitySeverity::Error);
        assert_eq!(second_item.target_path.as_deref(), Some("/tasks/reg-task"));
        let first_item = page.items.iter().find(|item| item.id == first).unwrap();
        assert_eq!(first_item.title, "First");
        assert_eq!(first_item.body, None);
        assert_eq!(first_item.level, ActivitySeverity::Warning);
        assert_eq!(first_item.target_path.as_deref(), Some("/tasks/reg-task"));

        let page1 = models
            .notification_page(&NotificationQuery {
                limit: Some(2),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(page1.items.len(), 2);
        assert_eq!(page1.items[0].id, third);
        assert_eq!(page1.items[1].id, second);
        assert_eq!(page1.next_cursor, Some(second));
        assert_eq!(page1.unread_count, 3);
        let page2 = models
            .notification_page(&NotificationQuery {
                before_id: Some(second),
                limit: Some(2),
            })
            .unwrap();
        assert_eq!(page2.items.len(), 1);
        assert_eq!(page2.items[0].id, first);
        assert_eq!(page2.next_cursor, None);
        assert_eq!(page2.unread_count, 3);
        // The non-notification activity remains outside the notification page.
        let after_scan = models
            .notification_page(&NotificationQuery {
                before_id: Some(first),
                ..Default::default()
            })
            .unwrap();
        assert!(after_scan.items.is_empty());

        let before_revision = db.current_revision().unwrap();
        let read = models.mark_notification_ids_read(&[second]).unwrap();
        assert_eq!(read.unread_notification_count, 2);
        assert_eq!(read.read_through_id, 0);
        assert_eq!(read.latest_notification_id, Some(third));
        assert!(read.revision > before_revision);
        assert_eq!(models.shell_navigation().unwrap().unread_notification_count, 2);
        assert_eq!(
            models
                .activity_page(&ActivityQuery::default())
                .unwrap()
                .unread_notifications,
            2
        );
        let after = models.notification_page(&NotificationQuery::default()).unwrap();
        assert_eq!(after.unread_count, 2);
        assert!(after.items.iter().find(|item| item.id == second).unwrap().read);
        assert!(!after.items.iter().find(|item| item.id == third).unwrap().read);
        assert!(!after.items.iter().find(|item| item.id == first).unwrap().read);

        let same = models.mark_notification_ids_read(&[second]).unwrap();
        assert_eq!(same.revision, read.revision, "idempotent mark must not write");
        assert_eq!(same.unread_notification_count, 2);

        assert_eq!(
            models
                .mark_notification_ids_read(&[other])
                .unwrap_err()
                .code,
            ReadModelErrorCode::Validation
        );
        assert_eq!(
            models
                .mark_notification_ids_read(&[9_999_999])
                .unwrap_err()
                .code,
            ReadModelErrorCode::NotFound
        );
        assert_eq!(
            models.mark_notification_ids_read(&[-1]).unwrap_err().code,
            ReadModelErrorCode::Validation
        );
        assert_eq!(
            models
                .notification_page(&NotificationQuery {
                    before_id: Some(-1),
                    ..Default::default()
                })
                .unwrap_err()
                .code,
            ReadModelErrorCode::Validation
        );
        // A batch with one invalid id is atomic: the valid id is not marked.
        assert!(models.mark_notification_ids_read(&[first, other]).is_err());
        let after_batch = models.notification_page(&NotificationQuery::default()).unwrap();
        assert!(!after_batch.items.iter().find(|item| item.id == first).unwrap().read);
        assert_eq!(after_batch.unread_count, 2);

        let all = models.mark_notifications_read(None).unwrap();
        assert_eq!(all.unread_notification_count, 0);
        let after_all = models.notification_page(&NotificationQuery::default()).unwrap();
        assert!(after_all.items.iter().all(|item| item.read));

        let fourth = insert_activity_message(
            &db,
            "notify",
            "reg-2",
            "notification",
            "Fourth",
            Some(json!({"level": "info"})),
        );
        assert_eq!(models.shell_navigation().unwrap().unread_notification_count, 1);
        let with_fourth = models.notification_page(&NotificationQuery::default()).unwrap();
        assert!(!with_fourth.items.iter().find(|item| item.id == fourth).unwrap().read);
    }

    #[test]
    fn missing_details_return_not_found() {
        let models = models();
        assert_eq!(
            models.task_detail("missing").unwrap_err().code,
            ReadModelErrorCode::NotFound
        );
        assert_eq!(
            models.service_detail("missing").unwrap_err().code,
            ReadModelErrorCode::NotFound
        );
        assert_eq!(
            models.execution_detail("missing").unwrap_err().code,
            ReadModelErrorCode::NotFound
        );
    }

    fn insert_plugin_row(
        db: &Database,
        id: &str,
        manifest_id: &str,
        name: &str,
        contributions: Value,
        enabled_slots: Value,
        widget_order: Value,
    ) {
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO registered_scripts
                    (id, path, manifest_id, name, version, kind, manifest_json,
                     trusted, available, contributions_json, permissions_json,
                     enabled_slots_json, widget_order_json, authorized_targets_json,
                     created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, '1.0.0', 'plugin', NULL,
                         1, 1, ?5, '[\"actions\"]', ?6, ?7, '[]',
                         '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')",
                params![
                    id,
                    format!("C:\\Plugins\\{id}"),
                    manifest_id,
                    name,
                    contributions.to_string(),
                    enabled_slots.to_string(),
                    widget_order.to_string(),
                ],
            )?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn plugin_sidebar_entries_and_dashboard_widgets_resolve_enabled_slots_and_order() {
        let db = Arc::new(Database::open_in_memory().unwrap());
        let models = ReadModels::new(db.clone());
        insert_plugin_row(
            &db,
            "p-alpha",
            "home.example.alpha",
            "Alpha",
            json!({
                "uiRoot": "ui",
                "sidebarPages": [
                    {"id": "a1", "title": "Alpha One", "icon": "sparkles", "order": 20,
                     "renderer": "declarative", "actionId": "act"},
                    {"id": "a2", "title": "Alpha Two", "order": 10,
                     "renderer": "declarative", "actionId": "act"}
                ],
                "dashboardWidgets": [
                    {"id": "w1", "title": "Widget One", "size": "sm",
                     "renderer": "declarative", "actionId": "act", "refreshSeconds": 60},
                    {"id": "w2", "title": "Widget Two", "size": "md",
                     "renderer": "declarative", "actionId": "act"}
                ]
            }),
            json!({
                "sidebarPages": {"a1": true, "a2": true},
                "dashboardWidgets": {"w1": true, "w2": true},
                "detailTabs": {}, "detailActions": {}, "themes": {}
            }),
            json!(["w2", "w1"]),
        );
        insert_plugin_row(
            &db,
            "p-beta",
            "home.example.beta",
            "Beta",
            json!({
                "sidebarPages": [
                    {"id": "b1", "title": "Beta One", "order": 15,
                     "renderer": "declarative", "actionId": "act"},
                    {"id": "b2", "title": "Beta Disabled", "order": 1,
                     "renderer": "declarative", "actionId": "act"}
                ],
                "dashboardWidgets": [
                    {"id": "bw1", "title": "Beta Widget", "size": "lg",
                     "renderer": "declarative", "actionId": "act"},
                    {"id": "bw2", "title": "Beta Disabled Widget", "size": "sm",
                     "renderer": "declarative", "actionId": "act"}
                ]
            }),
            json!({
                "sidebarPages": {"b1": true, "b2": false},
                "dashboardWidgets": {"bw1": true, "bw2": false},
                "detailTabs": {}, "detailActions": {}, "themes": {}
            }),
            json!(["bw1", "bw2"]),
        );
        insert_plugin_row(
            &db,
            "p-removed",
            "home.example.removed",
            "Removed Plugin",
            json!({"sidebarPages": [{"id": "r1", "title": "Removed", "renderer": "declarative", "actionId": "act"}]}),
            json!({
                "sidebarPages": {"r1": true},
                "dashboardWidgets": {}, "detailTabs": {}, "detailActions": {}, "themes": {}
            }),
            json!([]),
        );
        insert_plugin_row(
            &db,
            "p-unavailable",
            "home.example.unavailable",
            "Unavailable Plugin",
            json!({
                "sidebarPages": [{"id": "u1", "title": "Unavailable Page", "order": 30,
                                  "renderer": "declarative", "actionId": "act"}],
                "dashboardWidgets": [{"id": "uw1", "title": "Unavailable Widget", "size": "sm",
                                      "renderer": "declarative", "actionId": "act"}]
            }),
            json!({
                "sidebarPages": {"u1": true},
                "dashboardWidgets": {"uw1": true},
                "detailTabs": {}, "detailActions": {}, "themes": {}
            }),
            json!(["uw1"]),
        );
        db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE registered_scripts SET removed_at = '2026-01-02T00:00:00.000Z'
                 WHERE id = 'p-removed'",
                [],
            )?;
            tx.execute(
                "UPDATE registered_scripts SET available = 0 WHERE id = 'p-unavailable'",
                [],
            )?;
            Ok(())
        })
        .unwrap();

        let navigation = models.shell_navigation().unwrap();
        let entries = &navigation.plugin_sidebar_entries;
        // Enabled pages from live registrations, sorted by order ascending.
        assert_eq!(
            entries
                .iter()
                .map(|entry| (entry.registration_id.as_str(), entry.view_id.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("p-alpha", "a2"),
                ("p-beta", "b1"),
                ("p-alpha", "a1"),
                ("p-unavailable", "u1"),
            ]
        );
        assert_eq!(entries[0].title, "Alpha Two");
        assert_eq!(entries[0].icon, None);
        assert!(entries[0].available);
        assert_eq!(entries[1].title, "Beta One");
        assert_eq!(entries[2].icon.as_deref(), Some("sparkles"));
        assert!(!entries[3].available);

        let dashboard = models.dashboard().unwrap();
        let widgets = &dashboard.dashboard_widgets;
        assert_eq!(widgets.len(), 3);
        let slots: Vec<(&str, &str)> = widgets
            .iter()
            .map(|widget| {
                (
                    widget["registrationId"].as_str().unwrap(),
                    widget["slotId"].as_str().unwrap(),
                )
            })
            .collect();
        // Widget order follows widgetOrder per plugin; unavailable/disabled excluded.
        assert_eq!(
            slots,
            vec![
                ("p-alpha", "w2"),
                ("p-alpha", "w1"),
                ("p-beta", "bw1"),
            ]
        );
        assert_eq!(widgets[0]["title"], "Widget Two");
        assert_eq!(widgets[0]["size"], "md");
        assert_eq!(widgets[0]["manifestId"], "home.example.alpha");
        assert_eq!(widgets[0]["pluginName"], "Alpha");
        assert_eq!(widgets[0]["available"], json!(true));
        assert_eq!(widgets[1]["refreshSeconds"], 60);
        assert_eq!(widgets[2]["size"], "lg");
    }

    #[test]
    fn registered_plugins_appear_in_navigation_items_and_sidebar_entries() {
        let db = Arc::new(Database::open_in_memory().unwrap());
        let models = ReadModels::new(db.clone());
        insert_plugin_row(
            &db,
            "p-visible",
            "home.example.visible",
            "Visible Plugin",
            json!({
                "sidebarPages": [
                    {"id": "main", "title": "Main Page", "order": 5,
                     "renderer": "declarative", "actionId": "act"}
                ],
                "dashboardWidgets": [
                    {"id": "w1", "title": "Widget", "size": "sm",
                     "renderer": "declarative", "actionId": "act"}
                ]
            }),
            json!({
                "sidebarPages": {"main": true},
                "dashboardWidgets": {"w1": true},
                "detailTabs": {}, "detailActions": {}, "themes": {}
            }),
            json!(["w1"]),
        );
        insert_plugin_row(
            &db,
            "p-disabled",
            "home.example.disabled",
            "Disabled Plugin",
            json!({
                "sidebarPages": [{"id": "page", "renderer": "declarative", "actionId": "act"}]
            }),
            json!({
                "sidebarPages": {"page": true},
                "dashboardWidgets": {}, "detailTabs": {}, "detailActions": {}, "themes": {}
            }),
            json!([]),
        );
        db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE registered_scripts SET available = 0 WHERE id = 'p-disabled'",
                [],
            )?;
            Ok(())
        })
        .unwrap();

        let navigation = models.shell_navigation().unwrap();
        let plugin_items: Vec<&NavigationItem> = navigation
            .items
            .iter()
            .filter(|item| item.kind == "plugin")
            .collect();
        assert_eq!(plugin_items.len(), 2);
        let visible = plugin_items
            .iter()
            .find(|item| item.id == "p-visible")
            .expect("registered plugin must appear in navigation items");
        assert_eq!(visible.manifest_id, "home.example.visible");
        assert_eq!(visible.name, "Visible Plugin");
        assert!(visible.available);
        assert_eq!(visible.summary_kind, SummaryKind::Idle);
        assert_eq!(visible.active_count, 0);
        assert!(!visible.queued);
        assert!(!visible.attention);
        let disabled = plugin_items
            .iter()
            .find(|item| item.id == "p-disabled")
            .unwrap();
        assert!(!disabled.available);
        assert_eq!(disabled.summary_kind, SummaryKind::Unavailable);

        // Sidebar page contributions remain projected for enabled slots, so
        // the sidebar "扩展插件" group and overview plugin widgets (which filter
        // navigation items by kind === 'plugin') both receive registrations.
        assert_eq!(navigation.plugin_sidebar_entries.len(), 2);
        let entry = navigation
            .plugin_sidebar_entries
            .iter()
            .find(|entry| entry.registration_id == "p-visible")
            .expect("enabled sidebar page must remain projected");
        assert_eq!(entry.view_id, "main");
        assert_eq!(entry.title, "Main Page");
        assert!(entry.available);
    }
}
