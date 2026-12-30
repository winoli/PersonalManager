//! Notification router (doc/01 搂6.6.1, doc/02 搂6.7/搂13.1/搂15):
//! per-source rate limiting, ordered route matching, global quiet-hours
//! suppression (with error pass-through), target-channel sliding-window rate
//! limiting, bounded asynchronous external delivery with timeout/retry and
//! `notification_deliveries` diagnostics.
//!
//! Activity persistence stays in `bootstrap::lifecycle::NotificationRuntime`:
//! this module never inserts into `activities` and never re-emits notification
//! events from delivery failures, so a failing webhook cannot recurse or
//! flood history.

use crate::application::task_service::Clock;
use crate::infrastructure::channels::{
    delete_channel_row, insert_channel, load_channel, load_channels, protect_credentials,
    send_with_retry, update_channel_row, validate_channel_params, validate_credentials,
    ChannelError, ChannelType, HttpTransport, NotificationChannelInput,
    NotificationChannelView, OutgoingMessage, SendOutcome, StoredChannel,
    MAX_CHANNEL_NAME_CHARS, MAX_TIMEOUT_SECONDS,
};
use crate::infrastructure::db::{Database, DbError, ReadRow};
use crate::platform::windows::credentials::SecretProtector;
use crate::platform::windows::notifications::{
    NotificationEntityType, NotificationEvent, NotificationLevel, NotificationSource,
};
use chrono::{DateTime, Duration as ChronoDuration, Timelike, Utc};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration as StdDuration, Instant};
use uuid::Uuid;

pub const QUIET_HOURS_KEY: &str = "quiet_hours";
pub const DEFAULT_DELIVERY_LIMIT: u32 = 50;
pub const MAX_DELIVERY_LIMIT: u32 = 200;
pub const MAX_ROUTE_NAME_CHARS: usize = 100;
pub const DEFAULT_SOURCE_RATE_LIMIT: usize = 5;
#[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
pub const DEFAULT_TARGET_RATE_LIMIT_PER_MINUTE: u32 = 20;
pub const DEFAULT_QUEUE_CAPACITY: usize = 64;
pub const MAX_TITLE_CHARS: usize = 200;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationRouterErrorCode {
    Validation,
    NotFound,
    Conflict,
    Storage,
    CredentialUnavailable,
    Unavailable,
}

impl NotificationRouterErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Validation => "validation",
            Self::NotFound => "not_found",
            Self::Conflict => "conflict",
            Self::Storage => "storage",
            Self::CredentialUnavailable => "credential_unavailable",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationRouterError {
    pub code: NotificationRouterErrorCode,
    pub message: String,
    pub detail: Option<String>,
    pub retryable: bool,
}

impl NotificationRouterError {
    pub fn new(code: NotificationRouterErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            detail: None,
            retryable: false,
        }
    }

    pub fn validation(message: impl Into<String>) -> Self {
        Self::new(NotificationRouterErrorCode::Validation, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(NotificationRouterErrorCode::NotFound, message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(NotificationRouterErrorCode::Conflict, message)
    }

    pub fn storage(message: impl Into<String>) -> Self {
        Self::new(NotificationRouterErrorCode::Storage, message)
    }

    pub fn credential_unavailable(message: impl Into<String>) -> Self {
        Self::new(NotificationRouterErrorCode::CredentialUnavailable, message)
            .with_detail("credential_unavailable")
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(NotificationRouterErrorCode::Unavailable, message).retryable(true)
    }

    fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    fn retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }
}

impl fmt::Display for NotificationRouterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for NotificationRouterError {}

impl From<DbError> for NotificationRouterError {
    fn from(error: DbError) -> Self {
        Self::storage(error.to_string())
    }
}

impl From<rusqlite::Error> for NotificationRouterError {
    fn from(error: rusqlite::Error) -> Self {
        Self::storage(error.to_string())
    }
}

impl From<ChannelError> for NotificationRouterError {
    fn from(error: ChannelError) -> Self {
        match error {
            ChannelError::Validation(message) => Self::validation(message),
            ChannelError::NotFound(message) => Self::not_found(message),
            ChannelError::Conflict(message) => Self::conflict(message),
            ChannelError::Credential(message) => Self::credential_unavailable(message),
            ChannelError::Transport(message) => Self::unavailable(message),
            ChannelError::Storage(message) => Self::storage(message),
        }
    }
}

// ---------------------------------------------------------------------------
// Routes
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum RouteSourceScope {
    #[default]
    All,
    Tasks,
    Services,
    GatewaySystem,
    Registrations,
}

impl RouteSourceScope {
    pub const ALL: [RouteSourceScope; 5] = [
        Self::All,
        Self::Tasks,
        Self::Services,
        Self::GatewaySystem,
        Self::Registrations,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Tasks => "tasks",
            Self::Services => "services",
            Self::GatewaySystem => "gateway_system",
            Self::Registrations => "registrations",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|scope| scope.as_str() == raw)
    }
}

fn default_true() -> bool {
    true
}

fn default_min_level() -> NotificationLevel {
    NotificationLevel::Info
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct NotificationRouteInput {
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub sort_order: i64,
    #[serde(default)]
    pub source_scope: RouteSourceScope,
    #[serde(default)]
    pub source_registration_ids: Vec<String>,
    #[serde(default = "default_min_level")]
    pub min_level: NotificationLevel,
    pub target_channel_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct NotificationRoute {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub sort_order: i64,
    pub source_scope: RouteSourceScope,
    pub source_registration_ids: Vec<String>,
    pub min_level: NotificationLevel,
    pub target_channel_ids: Vec<String>,
    pub built_in: bool,
    pub created_at: String,
    pub updated_at: String,
}

// ---------------------------------------------------------------------------
// Quiet hours
// ---------------------------------------------------------------------------

fn default_quiet_start() -> String {
    "22:00".to_string()
}

fn default_quiet_end() -> String {
    "07:00".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct QuietHours {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_quiet_start")]
    pub start: String,
    #[serde(default = "default_quiet_end")]
    pub end: String,
    #[serde(default)]
    pub allow_error: bool,
}

impl Default for QuietHours {
    fn default() -> Self {
        Self {
            enabled: false,
            start: default_quiet_start(),
            end: default_quiet_end(),
            allow_error: false,
        }
    }
}

fn parse_hhmm(raw: &str) -> Result<u32, NotificationRouterError> {
    let bytes = raw.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return Err(NotificationRouterError::validation(
            "quiet hours times must use HH:MM",
        ));
    }
    let hour = raw[0..2]
        .parse::<u32>()
        .map_err(|_| NotificationRouterError::validation("invalid quiet-hours hour"))?;
    let minute = raw[3..5]
        .parse::<u32>()
        .map_err(|_| NotificationRouterError::validation("invalid quiet-hours minute"))?;
    if hour > 23 || minute > 59 {
        return Err(NotificationRouterError::validation(
            "quiet-hours time is out of range",
        ));
    }
    Ok(hour * 60 + minute)
}

impl QuietHours {
    pub fn validate(&self) -> Result<(), NotificationRouterError> {
        let start = parse_hhmm(&self.start)?;
        let end = parse_hhmm(&self.end)?;
        if start == end {
            return Err(NotificationRouterError::validation(
                "quiet hours start and end must differ",
            ));
        }
        Ok(())
    }

    /// True when `now_utc` falls inside the configured window in the current
    /// local system timezone. Windows spanning midnight (start > end) match
    /// the late evening and early morning ranges.
    pub fn is_active_at(&self, now_utc: DateTime<Utc>) -> bool {
        if !self.enabled {
            return false;
        }
        let (Ok(start), Ok(end)) = (parse_hhmm(&self.start), parse_hhmm(&self.end)) else {
            return false;
        };
        let local = now_utc.with_timezone(&chrono::Local);
        let minute = local.hour() * 60 + local.minute();
        if start < end {
            minute >= start && minute < end
        } else {
            minute >= start || minute < end
        }
    }
}

fn quiet_hours_suppress(
    quiet: &QuietHours,
    follow_quiet_hours: bool,
    level: NotificationLevel,
    now: DateTime<Utc>,
) -> bool {
    if !follow_quiet_hours || !quiet.is_active_at(now) {
        return false;
    }
    if quiet.allow_error && level == NotificationLevel::Error {
        return false;
    }
    true
}

// ---------------------------------------------------------------------------
// Deliveries
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryStatus {
    Delivered,
    Failed,
    RateLimited,
    SuppressedQuietHours,
    Skipped,
}

impl DeliveryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Delivered => "delivered",
            Self::Failed => "failed",
            Self::RateLimited => "rate_limited",
            Self::SuppressedQuietHours => "suppressed_quiet_hours",
            Self::Skipped => "skipped",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "delivered" => Some(Self::Delivered),
            "failed" => Some(Self::Failed),
            "rate_limited" => Some(Self::RateLimited),
            "suppressed_quiet_hours" => Some(Self::SuppressedQuietHours),
            "skipped" => Some(Self::Skipped),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryQuery {
    #[serde(default)]
    pub channel_id: Option<String>,
    #[serde(default)]
    pub status: Option<DeliveryStatus>,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct NotificationDeliveryRecord {
    pub id: i64,
    pub channel_id: String,
    pub channel_type: ChannelType,
    pub source_key: String,
    pub level: NotificationLevel,
    pub title: String,
    pub status: DeliveryStatus,
    pub attempts: u32,
    pub http_status: Option<u16>,
    pub error_summary: Option<String>,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub duration_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct TestNotificationResult {
    pub ok: bool,
    pub status: DeliveryStatus,
    pub attempts: u32,
    pub http_status: Option<u16>,
    pub error_summary: Option<String>,
    pub delivery_id: Option<i64>,
    pub channel_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DispatchOutcome {
    pub source_suppressed: bool,
    pub desktop: bool,
    pub matched_routes: usize,
    pub external_queued: usize,
    pub suppressed_quiet_hours: usize,
    pub rate_limited: usize,
    pub queue_full: usize,
}

// ---------------------------------------------------------------------------
// Router
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct NotificationRouterOptions {
    pub source_rate_limit: usize,
    pub source_rate_window: StdDuration,
    pub target_rate_window: StdDuration,
    pub queue_capacity: usize,
}

impl Default for NotificationRouterOptions {
    fn default() -> Self {
        Self {
            source_rate_limit: DEFAULT_SOURCE_RATE_LIMIT,
            source_rate_window: StdDuration::from_secs(60),
            target_rate_window: StdDuration::from_secs(60),
            queue_capacity: DEFAULT_QUEUE_CAPACITY,
        }
    }
}

struct DeliveryJob {
    channel: StoredChannel,
    message: OutgoingMessage,
}

struct NotificationRouterInner {
    db: Arc<Database>,
    clock: Arc<dyn Clock>,
    transport: Arc<dyn HttpTransport>,
    protector: Arc<dyn SecretProtector>,
    source_limit: usize,
    source_window: ChronoDuration,
    target_window: ChronoDuration,
    source_buckets: Mutex<HashMap<String, VecDeque<DateTime<Utc>>>>,
    target_buckets: Mutex<HashMap<String, VecDeque<DateTime<Utc>>>>,
    sender: Mutex<Option<SyncSender<DeliveryJob>>>,
    stop: Arc<AtomicBool>,
    done: Mutex<Option<mpsc::Receiver<()>>>,
    join: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Clone)]
pub struct NotificationRouter {
    inner: Arc<NotificationRouterInner>,
}

fn format_ts(at: DateTime<Utc>) -> String {
    use chrono::SecondsFormat;
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        text.chars().take(max).collect()
    }
}

fn level_rank(level: NotificationLevel) -> u8 {
    match level {
        NotificationLevel::Info => 0,
        NotificationLevel::Warning => 1,
        NotificationLevel::Error => 2,
    }
}

fn allow_sliding(
    buckets: &Mutex<HashMap<String, VecDeque<DateTime<Utc>>>>,
    key: &str,
    now: DateTime<Utc>,
    limit: usize,
    window: ChronoDuration,
) -> bool {
    let mut buckets = buckets
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let queue = buckets.entry(key.to_string()).or_default();
    while queue
        .front()
        .is_some_and(|stamp| now.signed_duration_since(*stamp) >= window)
    {
        queue.pop_front();
    }
    if queue.len() >= limit.max(1) {
        false
    } else {
        queue.push_back(now);
        true
    }
}

fn row_text(row: &ReadRow, key: &str) -> String {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn row_i64(row: &ReadRow, key: &str) -> i64 {
    row.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn string_array(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn parse_level_text(raw: &str) -> Option<NotificationLevel> {
    match raw {
        "info" => Some(NotificationLevel::Info),
        "warning" => Some(NotificationLevel::Warning),
        "error" => Some(NotificationLevel::Error),
        _ => None,
    }
}

fn route_from_row(row: &ReadRow) -> NotificationRoute {
    let scope_raw = row_text(row, "source_scope");
    let source_scope = RouteSourceScope::parse(&scope_raw).unwrap_or_default();
    let min_raw = row_text(row, "min_level");
    let min_level = parse_level_text(&min_raw).unwrap_or(NotificationLevel::Info);
    let source_ids: Value = serde_json::from_str(&row_text(row, "source_registration_ids_json"))
        .unwrap_or_else(|_| json!([]));
    let target_ids: Value = serde_json::from_str(&row_text(row, "target_channel_ids_json"))
        .unwrap_or_else(|_| json!([]));
    NotificationRoute {
        id: row_text(row, "id"),
        name: row_text(row, "name"),
        enabled: row_i64(row, "enabled") != 0,
        sort_order: row_i64(row, "sort_order"),
        source_scope,
        source_registration_ids: string_array(&source_ids),
        min_level,
        target_channel_ids: string_array(&target_ids),
        built_in: row_i64(row, "built_in") != 0,
        created_at: row_text(row, "created_at"),
        updated_at: row_text(row, "updated_at"),
    }
}

fn load_routes(db: &Database) -> Result<Vec<NotificationRoute>, NotificationRouterError> {
    let rows = db.read_json(
        "SELECT id, name, enabled, sort_order, source_scope,
                source_registration_ids_json, min_level, target_channel_ids_json,
                built_in, created_at, updated_at
         FROM notification_routes
         ORDER BY sort_order ASC, created_at ASC, id ASC",
        &[],
    )?;
    Ok(rows.iter().map(route_from_row).collect())
}

fn load_route(
    db: &Database,
    id: &str,
) -> Result<Option<NotificationRoute>, NotificationRouterError> {
    let rows = db.read_json(
        "SELECT id, name, enabled, sort_order, source_scope,
                source_registration_ids_json, min_level, target_channel_ids_json,
                built_in, created_at, updated_at
         FROM notification_routes WHERE id = ?1",
        &[&id],
    )?;
    Ok(rows.first().map(route_from_row))
}

fn insert_route_row(
    conn: &rusqlite::Connection,
    route: &NotificationRoute,
) -> Result<(), NotificationRouterError> {
    conn.execute(
        "INSERT INTO notification_routes
             (id, name, enabled, sort_order, source_scope,
              source_registration_ids_json, min_level, target_channel_ids_json,
              built_in, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            route.id,
            route.name,
            route.enabled as i64,
            route.sort_order,
            route.source_scope.as_str(),
            serde_json::to_string(&route.source_registration_ids)
                .unwrap_or_else(|_| "[]".to_string()),
            route.min_level.as_str(),
            serde_json::to_string(&route.target_channel_ids)
                .unwrap_or_else(|_| "[]".to_string()),
            route.built_in as i64,
            route.created_at,
            route.updated_at,
        ],
    )?;
    Ok(())
}

fn update_route_row(
    conn: &rusqlite::Connection,
    route: &NotificationRoute,
) -> Result<(), NotificationRouterError> {
    let changed = conn.execute(
        "UPDATE notification_routes
         SET name = ?2, enabled = ?3, sort_order = ?4, source_scope = ?5,
             source_registration_ids_json = ?6, min_level = ?7,
             target_channel_ids_json = ?8, updated_at = ?9
         WHERE id = ?1",
        params![
            route.id,
            route.name,
            route.enabled as i64,
            route.sort_order,
            route.source_scope.as_str(),
            serde_json::to_string(&route.source_registration_ids)
                .unwrap_or_else(|_| "[]".to_string()),
            route.min_level.as_str(),
            serde_json::to_string(&route.target_channel_ids)
                .unwrap_or_else(|_| "[]".to_string()),
            route.updated_at,
        ],
    )?;
    if changed != 1 {
        return Err(NotificationRouterError::not_found(format!(
            "notification route `{}` not found",
            route.id
        )));
    }
    Ok(())
}

struct NewDelivery {
    channel_id: String,
    channel_type: ChannelType,
    source_key: String,
    level: NotificationLevel,
    title: String,
    status: DeliveryStatus,
    attempts: u32,
    http_status: Option<u16>,
    error_summary: Option<String>,
    started_at: String,
    finished_at: Option<String>,
    duration_ms: Option<i64>,
}

fn insert_delivery_record(
    db: &Database,
    record: &NewDelivery,
) -> Result<i64, NotificationRouterError> {
    let id = db.with_write_txn(|tx| {
        tx.execute(
            "INSERT INTO notification_deliveries
                 (channel_id, channel_type, source_key, level, title, status,
                  attempts, http_status, error_summary, started_at, finished_at,
                  duration_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                record.channel_id,
                record.channel_type.as_str(),
                record.source_key,
                record.level.as_str(),
                record.title,
                record.status.as_str(),
                record.attempts as i64,
                record.http_status.map(|status| status as i64),
                record.error_summary,
                record.started_at,
                record.finished_at,
                record.duration_ms,
            ],
        )?;
        Ok(tx.last_insert_rowid())
    })?;
    Ok(id)
}

struct PerformOutcome {
    delivery_id: Option<i64>,
    ok: bool,
    attempts: u32,
    http_status: Option<u16>,
    error_summary: Option<String>,
}

fn perform_delivery(
    db: &Database,
    clock: &dyn Clock,
    transport: &dyn HttpTransport,
    protector: &dyn SecretProtector,
    channel: &StoredChannel,
    message: &OutgoingMessage,
) -> PerformOutcome {
    let started_at = clock.now();
    let started = Instant::now();
    let credentials = channel.decrypt_credentials(protector);
    let outcome: SendOutcome = match credentials {
        Ok(credentials) => {
            send_with_retry(channel, message, credentials.as_ref(), transport)
        }
        Err(error) => SendOutcome {
            ok: false,
            attempts: 0,
            http_status: None,
            error_summary: Some(truncate_chars(&error.to_string(), 500)),
        },
    };
    let finished_at = clock.now();
    let duration_ms = started.elapsed().as_millis().min(i64::MAX as u128) as i64;
    let status = if outcome.ok {
        DeliveryStatus::Delivered
    } else {
        DeliveryStatus::Failed
    };
    let record = NewDelivery {
        channel_id: channel.id.clone(),
        channel_type: channel.channel_type,
        source_key: message.source_key.clone(),
        level: message.level,
        title: truncate_chars(&message.title, MAX_TITLE_CHARS),
        status,
        attempts: outcome.attempts,
        http_status: outcome.http_status,
        error_summary: outcome.error_summary.clone(),
        started_at: format_ts(started_at),
        finished_at: Some(format_ts(finished_at)),
        duration_ms: Some(duration_ms),
    };
    let delivery_id = insert_delivery_record(db, &record)
        .map_err(|error| {
            tracing::warn!(
                channel_id = %channel.id,
                error = %error,
                "failed to persist notification delivery result"
            );
        })
        .ok();
    if !outcome.ok {
        tracing::warn!(
            channel_id = %channel.id,
            channel_type = %channel.channel_type,
            attempts = outcome.attempts,
            error = outcome.error_summary.as_deref().unwrap_or("unknown delivery error"),
            "notification delivery failed"
        );
    }
    PerformOutcome {
        delivery_id,
        ok: outcome.ok,
        attempts: outcome.attempts,
        http_status: outcome.http_status,
        error_summary: outcome.error_summary,
    }
}

fn outgoing_from_event(event: &NotificationEvent, now: DateTime<Utc>) -> OutgoingMessage {
    OutgoingMessage {
        title: event.title.clone(),
        message: event.message.clone(),
        level: event.level,
        source_key: event.source.bucket_key(),
        entity_type: event.activation.entity_type.as_str().to_string(),
        entity_id: event.activation.entity_id.clone(),
        run_id: event.activation.run_id.clone(),
        timestamp: format_ts(now),
        is_test: false,
    }
}

impl NotificationRouter {
    pub fn new(
        db: Arc<Database>,
        clock: Arc<dyn Clock>,
        transport: Arc<dyn HttpTransport>,
        protector: Arc<dyn SecretProtector>,
    ) -> Self {
        Self::with_options(db, clock, transport, protector, NotificationRouterOptions::default())
    }

    pub fn with_options(
        db: Arc<Database>,
        clock: Arc<dyn Clock>,
        transport: Arc<dyn HttpTransport>,
        protector: Arc<dyn SecretProtector>,
        options: NotificationRouterOptions,
    ) -> Self {
        let queue_capacity = options.queue_capacity.max(1);
        let (sender, receiver) = mpsc::sync_channel::<DeliveryJob>(queue_capacity);
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker_db = db.clone();
        let worker_clock = clock.clone();
        let worker_transport = transport.clone();
        let worker_protector = protector.clone();
        let join = thread::Builder::new()
            .name("pm-channel-delivery".to_string())
            .spawn(move || {
                loop {
                    if worker_stop.load(Ordering::SeqCst) {
                        break;
                    }
                    match receiver.recv_timeout(StdDuration::from_millis(20)) {
                        Ok(job) => {
                            if worker_stop.load(Ordering::SeqCst) {
                                break;
                            }
                            let _ = perform_delivery(
                                worker_db.as_ref(),
                                worker_clock.as_ref(),
                                worker_transport.as_ref(),
                                worker_protector.as_ref(),
                                &job.channel,
                                &job.message,
                            );
                        }
                        Err(RecvTimeoutError::Timeout) => continue,
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
                let _ = done_tx.send(());
            })
            .expect("failed to start notification channel delivery worker");
        let source_window = ChronoDuration::from_std(options.source_rate_window)
            .unwrap_or_else(|_| ChronoDuration::seconds(60));
        let target_window = ChronoDuration::from_std(options.target_rate_window)
            .unwrap_or_else(|_| ChronoDuration::seconds(60));
        Self {
            inner: Arc::new(NotificationRouterInner {
                db,
                clock,
                transport,
                protector,
                source_limit: options.source_rate_limit.max(1),
                source_window,
                target_window,
                source_buckets: Mutex::new(HashMap::new()),
                target_buckets: Mutex::new(HashMap::new()),
                sender: Mutex::new(Some(sender)),
                stop,
                done: Mutex::new(Some(done_rx)),
                join: Mutex::new(Some(join)),
            }),
        }
    }

    // -- Channel CRUD ------------------------------------------------------

    pub fn list_channels(&self) -> Result<Vec<NotificationChannelView>, NotificationRouterError> {
        Ok(load_channels(&self.inner.db)?
            .iter()
            .map(StoredChannel::view)
            .collect())
    }

    pub fn get_channel(
        &self,
        channel_id: &str,
    ) -> Result<NotificationChannelView, NotificationRouterError> {
        let channel = load_channel(&self.inner.db, channel_id)?
            .ok_or_else(|| NotificationRouterError::not_found(format!("channel `{channel_id}` not found")))?;
        Ok(channel.view())
    }

    pub fn create_channel(
        &self,
        input: NotificationChannelInput,
    ) -> Result<NotificationChannelView, NotificationRouterError> {
        let input = validate_channel_input(input)?;
        let existing = load_channels(&self.inner.db)?;
        if input.channel_type == ChannelType::WindowsNative
            && existing
                .iter()
                .any(|channel| channel.channel_type == ChannelType::WindowsNative)
        {
            return Err(NotificationRouterError::conflict(
                "the built-in windows_native channel already exists",
            )
            .with_detail("windows_native_exists"));
        }
        let now = format_ts(self.inner.clock.now());
        let credential_ciphertext = match input.credentials.as_ref() {
            Some(credentials) if !credentials.is_empty() && !input.clear_credentials => {
                Some(protect_credentials(self.inner.protector.as_ref(), credentials)?)
            }
            _ => None,
        };
        let stored = StoredChannel {
            id: Uuid::new_v4().to_string(),
            name: input.name,
            channel_type: input.channel_type,
            enabled: input.enabled,
            params_json: input.params.to_string(),
            credential_ciphertext,
            timeout_seconds: input.timeout_seconds,
            rate_limit_per_minute: input.rate_limit_per_minute,
            follow_quiet_hours: input.follow_quiet_hours,
            built_in: input.channel_type == ChannelType::WindowsNative,
            created_at: now.clone(),
            updated_at: now,
        };
        self.inner
            .db
            .with_write_txn(|tx| insert_channel(tx, &stored).map_err(channel_err_to_db))?;
        Ok(stored.view())
    }

    pub fn update_channel(
        &self,
        channel_id: &str,
        input: NotificationChannelInput,
    ) -> Result<NotificationChannelView, NotificationRouterError> {
        let existing = load_channel(&self.inner.db, channel_id)?
            .ok_or_else(|| NotificationRouterError::not_found(format!("channel `{channel_id}` not found")))?;
        if existing.channel_type != input.channel_type {
            return Err(NotificationRouterError::validation(
                "channel type cannot be changed after creation",
            ));
        }
        let input = validate_channel_input(input)?;
        if input.clear_credentials && input.credentials.is_some() {
            return Err(NotificationRouterError::validation(
                "clearCredentials and credentials cannot both be supplied",
            ));
        }
        let credential_ciphertext = if input.clear_credentials {
            None
        } else if let Some(credentials) = input.credentials.as_ref() {
            if credentials.is_empty() {
                existing.credential_ciphertext.clone()
            } else {
                Some(protect_credentials(self.inner.protector.as_ref(), credentials)?)
            }
        } else {
            existing.credential_ciphertext.clone()
        };
        let updated = StoredChannel {
            id: existing.id,
            name: input.name,
            channel_type: existing.channel_type,
            enabled: input.enabled,
            params_json: input.params.to_string(),
            credential_ciphertext,
            timeout_seconds: input.timeout_seconds,
            rate_limit_per_minute: input.rate_limit_per_minute,
            follow_quiet_hours: input.follow_quiet_hours,
            built_in: existing.built_in,
            created_at: existing.created_at,
            updated_at: format_ts(self.inner.clock.now()),
        };
        self.inner
            .db
            .with_write_txn(|tx| update_channel_row(tx, &updated).map_err(channel_err_to_db))?;
        Ok(updated.view())
    }

    pub fn set_channel_enabled(
        &self,
        channel_id: &str,
        enabled: bool,
    ) -> Result<NotificationChannelView, NotificationRouterError> {
        let existing = load_channel(&self.inner.db, channel_id)?
            .ok_or_else(|| NotificationRouterError::not_found(format!("channel `{channel_id}` not found")))?;
        let input = NotificationChannelInput {
            name: existing.name.clone(),
            channel_type: existing.channel_type,
            enabled,
            params: existing.params(),
            credentials: None,
            clear_credentials: false,
            timeout_seconds: existing.timeout_seconds,
            rate_limit_per_minute: existing.rate_limit_per_minute,
            follow_quiet_hours: existing.follow_quiet_hours,
        };
        self.update_channel(channel_id, input)
    }

    pub fn delete_channel(&self, channel_id: &str) -> Result<(), NotificationRouterError> {
        let existing = load_channel(&self.inner.db, channel_id)?
            .ok_or_else(|| NotificationRouterError::not_found(format!("channel `{channel_id}` not found")))?;
        if existing.built_in {
            return Err(NotificationRouterError::conflict(
                "the built-in channel cannot be deleted",
            )
            .with_detail("built_in_channel"));
        }
        let now = format_ts(self.inner.clock.now());
        let mut route_updates = Vec::new();
        for mut route in load_routes(&self.inner.db)? {
            if route.target_channel_ids.iter().any(|id| id == channel_id) {
                route.target_channel_ids.retain(|id| id != channel_id);
                route.updated_at = now.clone();
                route_updates.push(route);
            }
        }
        self.inner.db.with_write_txn(|tx| {
            delete_channel_row(tx, channel_id).map_err(channel_err_to_db)?;
            for route in &route_updates {
                update_route_row(tx, route).map_err(router_err_to_db)?;
            }
            Ok(())
        })?;
        Ok(())
    }

    // -- Route CRUD --------------------------------------------------------

    pub fn list_routes(&self) -> Result<Vec<NotificationRoute>, NotificationRouterError> {
        load_routes(&self.inner.db)
    }

    pub fn get_route(&self, route_id: &str) -> Result<NotificationRoute, NotificationRouterError> {
        load_route(&self.inner.db, route_id)?
            .ok_or_else(|| NotificationRouterError::not_found(format!("notification route `{route_id}` not found")))
    }

    pub fn create_route(
        &self,
        input: NotificationRouteInput,
    ) -> Result<NotificationRoute, NotificationRouterError> {
        let input = self.validate_route_input(input)?;
        let now = format_ts(self.inner.clock.now());
        let route = NotificationRoute {
            id: Uuid::new_v4().to_string(),
            name: input.name,
            enabled: input.enabled,
            sort_order: input.sort_order,
            source_scope: input.source_scope,
            source_registration_ids: input.source_registration_ids,
            min_level: input.min_level,
            target_channel_ids: input.target_channel_ids,
            built_in: false,
            created_at: now.clone(),
            updated_at: now,
        };
        self.inner
            .db
            .with_write_txn(|tx| insert_route_row(tx, &route).map_err(router_err_to_db))?;
        Ok(route)
    }

    pub fn update_route(
        &self,
        route_id: &str,
        input: NotificationRouteInput,
    ) -> Result<NotificationRoute, NotificationRouterError> {
        let existing = self.get_route(route_id)?;
        let input = self.validate_route_input(input)?;
        let updated = NotificationRoute {
            id: existing.id,
            name: input.name,
            enabled: input.enabled,
            sort_order: input.sort_order,
            source_scope: input.source_scope,
            source_registration_ids: input.source_registration_ids,
            min_level: input.min_level,
            target_channel_ids: input.target_channel_ids,
            built_in: existing.built_in,
            created_at: existing.created_at,
            updated_at: format_ts(self.inner.clock.now()),
        };
        self.inner
            .db
            .with_write_txn(|tx| update_route_row(tx, &updated).map_err(router_err_to_db))?;
        Ok(updated)
    }

    pub fn delete_route(&self, route_id: &str) -> Result<(), NotificationRouterError> {
        let existing = self.get_route(route_id)?;
        if existing.built_in {
            return Err(NotificationRouterError::conflict(
                "the built-in fallback route cannot be deleted",
            )
            .with_detail("built_in_route"));
        }
        self.inner.db.with_write_txn(|tx| {
            let changed = tx.execute(
                "DELETE FROM notification_routes WHERE id = ?1",
                params![route_id],
            )?;
            if changed != 1 {
                return Err(DbError::Msg(format!(
                    "notification route `{route_id}` not found"
                )));
            }
            Ok(())
        })?;
        Ok(())
    }

    fn validate_route_input(
        &self,
        input: NotificationRouteInput,
    ) -> Result<NotificationRouteInput, NotificationRouterError> {
        let name = input.name.trim().to_string();
        if name.is_empty() || name.chars().count() > MAX_ROUTE_NAME_CHARS {
            return Err(NotificationRouterError::validation(format!(
                "route name must contain 1..={MAX_ROUTE_NAME_CHARS} characters"
            )));
        }
        let mut targets = Vec::new();
        for raw in &input.target_channel_ids {
            let id = raw.trim();
            if id.is_empty() {
                return Err(NotificationRouterError::validation(
                    "targetChannelIds must not contain empty ids",
                ));
            }
            if !targets.iter().any(|existing: &String| existing == id) {
                targets.push(id.to_string());
            }
        }
        if targets.is_empty() {
            return Err(NotificationRouterError::validation(
                "a notification route needs at least one target channel",
            ));
        }
        for target in &targets {
            if load_channel(&self.inner.db, target)?.is_none() {
                return Err(NotificationRouterError::validation(format!(
                    "target channel `{target}` does not exist"
                )));
            }
        }
        let mut source_ids = Vec::new();
        if input.source_scope == RouteSourceScope::Registrations {
            for raw in &input.source_registration_ids {
                let id = raw.trim();
                if id.is_empty() {
                    return Err(NotificationRouterError::validation(
                        "sourceRegistrationIds must not contain empty ids",
                    ));
                }
                if !source_ids.iter().any(|existing: &String| existing == id) {
                    source_ids.push(id.to_string());
                }
            }
            if source_ids.is_empty() {
                return Err(NotificationRouterError::validation(
                    "the registrations source scope requires at least one registration id",
                ));
            }
        }
        Ok(NotificationRouteInput {
            name,
            enabled: input.enabled,
            sort_order: input.sort_order,
            source_scope: input.source_scope,
            source_registration_ids: source_ids,
            min_level: input.min_level,
            target_channel_ids: targets,
        })
    }

    // -- Quiet hours -------------------------------------------------------

    pub fn get_quiet_hours(&self) -> Result<QuietHours, NotificationRouterError> {
        let rows = self.inner.db.read_json(
            "SELECT value_json FROM settings WHERE key = ?1",
            &[&QUIET_HOURS_KEY],
        )?;
        let Some(raw) = rows
            .first()
            .and_then(|row| row.get("value_json"))
            .and_then(Value::as_str)
        else {
            return Ok(QuietHours::default());
        };
        serde_json::from_str::<QuietHours>(raw)
            .map_err(|error| NotificationRouterError::storage(format!("invalid quiet_hours setting: {error}")))
    }

    pub fn set_quiet_hours(&self, quiet: QuietHours) -> Result<QuietHours, NotificationRouterError> {
        quiet.validate()?;
        let encoded = serde_json::to_string(&quiet)
            .map_err(|error| NotificationRouterError::storage(error.to_string()))?;
        self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO settings (key, value_json) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
                params![QUIET_HOURS_KEY, encoded],
            )?;
            Ok(())
        })?;
        Ok(quiet)
    }

    // -- Deliveries --------------------------------------------------------

    pub fn list_deliveries(
        &self,
        query: DeliveryQuery,
    ) -> Result<Vec<NotificationDeliveryRecord>, NotificationRouterError> {
        let limit = query.limit.unwrap_or(DEFAULT_DELIVERY_LIMIT).clamp(1, MAX_DELIVERY_LIMIT);
        let mut sql = String::from(
            "SELECT id, channel_id, channel_type, source_key, level, title, status,
                    attempts, http_status, error_summary, started_at, finished_at,
                    duration_ms
             FROM notification_deliveries WHERE 1 = 1",
        );
        let mut binds: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(channel_id) = &query.channel_id {
            sql.push_str(" AND channel_id = ?");
            binds.push(rusqlite::types::Value::Text(channel_id.clone()));
        }
        if let Some(status) = query.status {
            sql.push_str(" AND status = ?");
            binds.push(rusqlite::types::Value::Text(status.as_str().to_string()));
        }
        sql.push_str(" ORDER BY id DESC LIMIT ?");
        binds.push(rusqlite::types::Value::Integer(limit as i64));
        let refs: Vec<&dyn rusqlite::ToSql> = binds
            .iter()
            .map(|value| value as &dyn rusqlite::ToSql)
            .collect();
        let rows = self.inner.db.read_json(&sql, &refs)?;
        let mut records = Vec::with_capacity(rows.len());
        for row in &rows {
            let channel_type_raw = row_text(row, "channel_type");
            let channel_type = ChannelType::parse(&channel_type_raw).ok_or_else(|| {
                NotificationRouterError::storage(format!(
                    "unknown delivery channel_type `{channel_type_raw}`"
                ))
            })?;
            let status_raw = row_text(row, "status");
            let status = DeliveryStatus::parse(&status_raw).ok_or_else(|| {
                NotificationRouterError::storage(format!("unknown delivery status `{status_raw}`"))
            })?;
            let level_raw = row_text(row, "level");
            let level = parse_level_text(&level_raw).ok_or_else(|| {
                NotificationRouterError::storage(format!("unknown delivery level `{level_raw}`"))
            })?;
            records.push(NotificationDeliveryRecord {
                id: row_i64(row, "id"),
                channel_id: row_text(row, "channel_id"),
                channel_type,
                source_key: row_text(row, "source_key"),
                level,
                title: row_text(row, "title"),
                status,
                attempts: row_i64(row, "attempts").max(0) as u32,
                http_status: row
                    .get("http_status")
                    .and_then(Value::as_i64)
                    .map(|value| value as u16),
                error_summary: row
                    .get("error_summary")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                started_at: row_text(row, "started_at"),
                finished_at: row
                    .get("finished_at")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                duration_ms: row.get("duration_ms").and_then(Value::as_i64),
            });
        }
        Ok(records)
    }

    fn record_suppressed(
        &self,
        channel: &StoredChannel,
        event: &NotificationEvent,
        now: DateTime<Utc>,
        status: DeliveryStatus,
        error_summary: String,
    ) -> Result<i64, NotificationRouterError> {
        let ts = format_ts(now);
        insert_delivery_record(
            &self.inner.db,
            &NewDelivery {
                channel_id: channel.id.clone(),
                channel_type: channel.channel_type,
                source_key: event.source.bucket_key(),
                level: event.level,
                title: truncate_chars(&event.title, MAX_TITLE_CHARS),
                status,
                attempts: 0,
                http_status: None,
                error_summary: Some(truncate_chars(&error_summary, 500)),
                started_at: ts.clone(),
                finished_at: Some(ts),
                duration_ms: Some(0),
            },
        )
    }

    // -- Dispatch / routing ------------------------------------------------

    /// Source-level sliding-window rate limit (per registration / external
    /// caller / `system` bucket), then routes. Suppressed events still keep
    /// their persisted Activity row (written by `NotificationRuntime`).
    pub fn dispatch(
        &self,
        event: &NotificationEvent,
        now: DateTime<Utc>,
    ) -> Result<DispatchOutcome, NotificationRouterError> {
        let source_key = event.source.bucket_key();
        let allowed = allow_sliding(
            &self.inner.source_buckets,
            &source_key,
            now,
            self.inner.source_limit,
            self.inner.source_window,
        );
        if !allowed {
            return Ok(DispatchOutcome {
                source_suppressed: true,
                ..DispatchOutcome::default()
            });
        }
        self.route(event, now)
    }

    /// Route matching + quiet hours + target-channel rate limit + non-blocking
    /// enqueue. Does not apply the source-level limit (call `dispatch`).
    pub fn route(
        &self,
        event: &NotificationEvent,
        now: DateTime<Utc>,
    ) -> Result<DispatchOutcome, NotificationRouterError> {
        let routes = load_routes(&self.inner.db)?;
        let quiet = self.get_quiet_hours()?;
        let source_registration_id = match &event.source {
            NotificationSource::Registration(id) => Some(id.as_str()),
            _ => None,
        };
        let source_kind = source_registration_id.and_then(|id| {
            self.inner
                .db
                .read_json(
                    "SELECT kind FROM registered_scripts WHERE id = ?1",
                    &[&id],
                )
                .ok()
                .and_then(|rows| {
                    rows.first()
                        .and_then(|row| row.get("kind"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
        });

        let mut target_ids: Vec<String> = Vec::new();
        let mut matched_routes = 0usize;
        for route in &routes {
            if !route.enabled {
                continue;
            }
            if level_rank(event.level) < level_rank(route.min_level) {
                continue;
            }
            if !route_matches(
                route,
                event,
                source_registration_id,
                source_kind.as_deref(),
            ) {
                continue;
            }
            matched_routes += 1;
            for target in &route.target_channel_ids {
                if !target_ids.iter().any(|existing| existing == target) {
                    target_ids.push(target.clone());
                }
            }
        }
        let mut outcome = DispatchOutcome {
            matched_routes,
            ..DispatchOutcome::default()
        };
        if target_ids.is_empty() {
            return Ok(outcome);
        }

        let message = outgoing_from_event(event, now);
        for channel_id in target_ids {
            let Some(channel) = load_channel(&self.inner.db, &channel_id)? else {
                continue;
            };
            if !channel.enabled {
                continue;
            }
            let quiet_suppressed = quiet_hours_suppress(
                &quiet,
                channel.follow_quiet_hours,
                event.level,
                now,
            );
            if channel.channel_type == ChannelType::WindowsNative {
                if quiet_suppressed {
                    outcome.suppressed_quiet_hours += 1;
                } else {
                    outcome.desktop = true;
                }
                continue;
            }
            if quiet_suppressed {
                outcome.suppressed_quiet_hours += 1;
                let _ = self.record_suppressed(
                    &channel,
                    event,
                    now,
                    DeliveryStatus::SuppressedQuietHours,
                    "quiet hours active; delivery suppressed".to_string(),
                )?;
                continue;
            }
            let rate_limit = channel.rate_limit_per_minute.max(1) as usize;
            if !allow_sliding(
                &self.inner.target_buckets,
                &channel.id,
                now,
                rate_limit,
                self.inner.target_window,
            ) {
                outcome.rate_limited += 1;
                let _ = self.record_suppressed(
                    &channel,
                    event,
                    now,
                    DeliveryStatus::RateLimited,
                    format!("channel rate limit of {rate_limit} messages per minute exceeded"),
                )?;
                continue;
            }
            let sender = self
                .inner
                .sender
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            let Some(sender) = sender else {
                outcome.queue_full += 1;
                let _ = self.record_suppressed(
                    &channel,
                    event,
                    now,
                    DeliveryStatus::Skipped,
                    "delivery queue is unavailable".to_string(),
                )?;
                continue;
            };
            match sender.try_send(DeliveryJob {
                channel: channel.clone(),
                message: message.clone(),
            }) {
                Ok(()) => outcome.external_queued += 1,
                Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                    outcome.queue_full += 1;
                    let _ = self.record_suppressed(
                        &channel,
                        event,
                        now,
                        DeliveryStatus::Skipped,
                        "delivery queue is full".to_string(),
                    )?;
                }
            }
        }
        Ok(outcome)
    }

    /// Synchronous user-triggered test send. Runs on the IPC blocking pool,
    /// bypasses quiet hours / rate limits / enabled flag, uses the same
    /// transport and retry policy, and records the attempt. For
    /// `windows_native` no OS toast is shown 鈥?the test is answered locally so
    /// tests and users never get an unsolicited desktop notification.
    pub fn test_send(
        &self,
        channel_id: &str,
    ) -> Result<TestNotificationResult, NotificationRouterError> {
        let channel = load_channel(&self.inner.db, channel_id)?
            .ok_or_else(|| NotificationRouterError::not_found(format!("channel `{channel_id}` not found")))?;
        let now = self.inner.clock.now();
        let ts = format_ts(now);
        if channel.channel_type == ChannelType::WindowsNative {
            let delivery_id = insert_delivery_record(
                &self.inner.db,
                &NewDelivery {
                    channel_id: channel.id.clone(),
                    channel_type: channel.channel_type,
                    source_key: "test".to_string(),
                    level: NotificationLevel::Info,
                    title: "Test notification".to_string(),
                    status: DeliveryStatus::Delivered,
                    attempts: 0,
                    http_status: None,
                    error_summary: None,
                    started_at: ts.clone(),
                    finished_at: Some(ts),
                    duration_ms: Some(0),
                },
            )?;
            return Ok(TestNotificationResult {
                ok: true,
                status: DeliveryStatus::Delivered,
                attempts: 0,
                http_status: None,
                error_summary: None,
                delivery_id: Some(delivery_id),
                channel_id: channel.id,
            });
        }
        let message = OutgoingMessage {
            title: "Personal Manager test notification".to_string(),
            message: format!("This is a test message for channel {}.", channel.name),
            level: NotificationLevel::Info,
            source_key: "test".to_string(),
            entity_type: "system".to_string(),
            entity_id: channel.id.clone(),
            run_id: None,
            timestamp: ts,
            is_test: true,
        };
        let outcome = perform_delivery(
            self.inner.db.as_ref(),
            self.inner.clock.as_ref(),
            self.inner.transport.as_ref(),
            self.inner.protector.as_ref(),
            &channel,
            &message,
        );
        let status = if outcome.ok {
            DeliveryStatus::Delivered
        } else {
            DeliveryStatus::Failed
        };
        Ok(TestNotificationResult {
            ok: outcome.ok,
            status,
            attempts: outcome.attempts,
            http_status: outcome.http_status,
            error_summary: outcome.error_summary,
            delivery_id: outcome.delivery_id,
            channel_id: channel.id,
        })
    }

    pub fn shutdown(&self, timeout: StdDuration) -> bool {
        self.inner.stop.store(true, Ordering::SeqCst);
        let sender = self
            .inner
            .sender
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        drop(sender);
        let completed = match self
            .inner
            .done
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            Some(done) => !matches!(done.recv_timeout(timeout), Err(RecvTimeoutError::Timeout)),
            None => true,
        };
        if completed {
            if let Some(join) = self
                .inner
                .join
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
            {
                let _ = join.join();
            }
        } else {
            let _ = self
                .inner
                .join
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
        }
        completed
    }
}

fn route_matches(
    route: &NotificationRoute,
    event: &NotificationEvent,
    source_registration_id: Option<&str>,
    source_kind: Option<&str>,
) -> bool {
    match route.source_scope {
        RouteSourceScope::All => true,
        RouteSourceScope::Tasks => {
            event.activation.entity_type == NotificationEntityType::Task
                || source_kind == Some("task")
        }
        RouteSourceScope::Services => {
            event.activation.entity_type == NotificationEntityType::Service
                || source_kind == Some("service")
        }
        RouteSourceScope::GatewaySystem => {
            matches!(
                event.activation.entity_type,
                NotificationEntityType::Gateway
                    | NotificationEntityType::System
                    | NotificationEntityType::Activity
            ) || !matches!(event.source, NotificationSource::Registration(_))
        }
        RouteSourceScope::Registrations => source_registration_id.is_some_and(|id| {
            route
                .source_registration_ids
                .iter()
                .any(|allowed| allowed == id)
        }),
    }
}

fn validate_channel_input(
    input: NotificationChannelInput,
) -> Result<NotificationChannelInput, NotificationRouterError> {
    let name = input.name.trim().to_string();
    if name.is_empty() || name.chars().count() > MAX_CHANNEL_NAME_CHARS {
        return Err(NotificationRouterError::validation(format!(
            "channel name must contain 1..={MAX_CHANNEL_NAME_CHARS} characters"
        )));
    }
    if input.timeout_seconds == 0 || input.timeout_seconds > MAX_TIMEOUT_SECONDS {
        return Err(NotificationRouterError::validation(format!(
            "timeoutSeconds must be between 1 and {MAX_TIMEOUT_SECONDS}"
        )));
    }
    if input.rate_limit_per_minute == 0 || input.rate_limit_per_minute > 1000 {
        return Err(NotificationRouterError::validation(
            "rateLimitPerMinute must be between 1 and 1000",
        ));
    }
    let params = if input.params.is_null() {
        json!({})
    } else {
        input.params
    };
    validate_channel_params(input.channel_type, &params)?;
    if let Some(credentials) = input.credentials.as_ref() {
        validate_credentials(credentials)?;
        if input.channel_type == ChannelType::WindowsNative && !credentials.is_empty() {
            return Err(NotificationRouterError::validation(
                "windows_native does not accept credentials",
            ));
        }
    }
    Ok(NotificationChannelInput {
        name,
        channel_type: input.channel_type,
        enabled: input.enabled,
        params,
        credentials: input.credentials,
        clear_credentials: input.clear_credentials,
        timeout_seconds: input.timeout_seconds,
        rate_limit_per_minute: input.rate_limit_per_minute,
        follow_quiet_hours: input.follow_quiet_hours,
    })
}

fn channel_err_to_db(error: ChannelError) -> DbError {
    DbError::Msg(error.to_string())
}

fn router_err_to_db(error: NotificationRouterError) -> DbError {
    DbError::Msg(error.to_string())
}

// ---------------------------------------------------------------------------
// Tests (TDD): CRUD + credential safety, routes, deliveries, dual limits,
// quiet hours, failure diagnostics and test sends.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::config_service::ConfigService;
    use crate::infrastructure::channels::{
        ChannelCredentials, ChannelType, HttpRequest, HttpResponse, HttpTransport,
        NotificationChannelInput, TransportError,
    };
    use crate::infrastructure::channels::{DEFAULT_ROUTE_ID, WINDOWS_NATIVE_CHANNEL_ID};
    use crate::infrastructure::db::Database;
    use crate::platform::windows::notifications::NotificationActivation;
    use crate::platform::windows::credentials::{CredentialError, SecretProtector};
    use chrono::TimeZone;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};

    const T0: &str = "2026-01-01T00:00:00.000Z";

    struct TestClock {
        now: Mutex<DateTime<Utc>>,
    }

    impl TestClock {
        fn new() -> Self {
            Self {
                now: Mutex::new(T0.parse().unwrap()),
            }
        }

        fn set(&self, now: DateTime<Utc>) {
            *self.now.lock().unwrap() = now;
        }
    }

    impl Clock for TestClock {
        fn now(&self) -> DateTime<Utc> {
            *self.now.lock().unwrap()
        }
    }

    struct XorProtector;

    impl SecretProtector for XorProtector {
        fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            let mut out = b"DPAPI".to_vec();
            out.extend(plaintext.iter().map(|byte| byte ^ 0x5A));
            Ok(out)
        }

        fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            if !ciphertext.starts_with(b"DPAPI") {
                return Err(CredentialError::Unprotect("wrong envelope".into()));
            }
            Ok(ciphertext[5..].iter().map(|byte| byte ^ 0x5A).collect())
        }
    }

    struct FailingProtector;

    impl SecretProtector for FailingProtector {
        fn protect(&self, _plaintext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            Err(CredentialError::Protect("dpapi unavailable".into()))
        }

        fn unprotect(&self, _ciphertext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            Err(CredentialError::Unprotect("dpapi unavailable".into()))
        }
    }

    #[derive(Clone)]
    enum Reply {
        Ok(u16, &'static str),
        Timeout,
            #[allow(dead_code)] // 测试支撑：连接失败分支变体保留用于传输错误场景
    Connect,
        Hang(StdDuration),
    }

    struct ScriptedTransport {
        replies: Mutex<Vec<Reply>>,
        calls: Mutex<Vec<HttpRequest>>,
        calls_cv: Condvar,
        call_count: AtomicUsize,
    }

    impl ScriptedTransport {
        fn new(replies: Vec<Reply>) -> Arc<Self> {
            Arc::new(Self {
                replies: Mutex::new(replies),
                calls: Mutex::new(Vec::new()),
                calls_cv: Condvar::new(),
                call_count: AtomicUsize::new(0),
            })
        }

        #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
        fn calls(&self) -> Vec<HttpRequest> {
            self.calls.lock().unwrap().clone()
        }

        fn call_count(&self) -> usize {
            self.call_count.load(Ordering::SeqCst)
        }

        /// Wait for at least `expected` transport calls, driven by the
        /// worker's completion signal instead of polling an exact count.
        fn wait_for_calls(&self, expected: usize) {
            let deadline = Instant::now() + StdDuration::from_secs(60);
            let mut calls = self.calls.lock().unwrap();
            while calls.len() < expected {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    panic!(
                        "timed out waiting for {expected} external calls (observed {})",
                        calls.len()
                    );
                }
                let (guard, _) = self
                    .calls_cv
                    .wait_timeout(calls, remaining)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                calls = guard;
            }
        }
    }

    impl HttpTransport for ScriptedTransport {
        fn send(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
            {
                let mut calls = self.calls.lock().unwrap();
                calls.push(request.clone());
                self.call_count.store(calls.len(), Ordering::SeqCst);
                self.calls_cv.notify_all();
            }
            let mut replies = self.replies.lock().unwrap();
            let reply = if replies.is_empty() {
                Reply::Ok(200, "{\"ok\":true}")
            } else {
                replies.remove(0)
            };
            match reply {
                Reply::Ok(status, body) => Ok(HttpResponse {
                    status,
                    body: body.to_string(),
                }),
                Reply::Timeout => Err(TransportError::Timeout),
                Reply::Connect => Err(TransportError::Connect("refused".into())),
                Reply::Hang(duration) => {
                    std::thread::sleep(duration);
                    Err(TransportError::Timeout)
                }
            }
        }
    }

    fn router(transport: Arc<ScriptedTransport>) -> (NotificationRouter, Arc<TestClock>, Arc<Database>) {
        let db = Arc::new(Database::open_in_memory().unwrap());
        let clock = Arc::new(TestClock::new());
        let transport: Arc<dyn HttpTransport> = transport;
        let router = NotificationRouter::new(
            db.clone(),
            clock.clone(),
            transport,
            Arc::new(XorProtector),
        );
        (router, clock, db)
    }

    fn router_with(
        transport: Arc<ScriptedTransport>,
        options: NotificationRouterOptions,
    ) -> (NotificationRouter, Arc<TestClock>, Arc<Database>) {
        let db = Arc::new(Database::open_in_memory().unwrap());
        let clock = Arc::new(TestClock::new());
        let transport: Arc<dyn HttpTransport> = transport;
        let router = NotificationRouter::with_options(
            db.clone(),
            clock.clone(),
            transport,
            Arc::new(XorProtector),
            options,
        );
        (router, clock, db)
    }

    fn webhook_input(name: &str, url: &str) -> NotificationChannelInput {
        NotificationChannelInput::webhook(name, url)
    }

    fn event(
        source: NotificationSource,
        level: NotificationLevel,
        entity_type: NotificationEntityType,
        entity_id: &str,
    ) -> NotificationEvent {
        NotificationEvent {
            source,
            level,
            title: "Backup failed".to_string(),
            message: "exit code 1".to_string(),
            activation: NotificationActivation::new(entity_type, entity_id, Some("run-1".into())),
        }
    }

    fn registration_event(id: &str, level: NotificationLevel) -> NotificationEvent {
        event(
            NotificationSource::Registration(id.to_string()),
            level,
            NotificationEntityType::Task,
            "exec-1",
        )
    }

    fn wait_for<T>(label: &str, mut condition: impl FnMut() -> Option<T>) -> T {
        // Generous ceiling: under the full parallel test suite the async
        // delivery worker can be starved for a long time; the condition is
        // polled every 5ms so healthy runs still return in milliseconds.
        let deadline = Instant::now() + StdDuration::from_secs(60);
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

    fn local_utc(hour: u32, minute: u32) -> DateTime<Utc> {
        let date = chrono::NaiveDate::from_ymd_opt(2026, 6, 15).unwrap();
        let naive = date.and_hms_opt(hour, minute, 0).unwrap();
        match chrono::Local.from_local_datetime(&naive) {
            chrono::LocalResult::Single(local) => local.with_timezone(&Utc),
            chrono::LocalResult::Ambiguous(first, _) => first.with_timezone(&Utc),
            chrono::LocalResult::None => panic!("local time does not exist"),
        }
    }

    // -- Schema seed / CRUD / credentials ----------------------------------

    #[test]
    fn fresh_database_seeds_windows_channel_and_fallback_route() {
        let (router, _clock, _db) = router(ScriptedTransport::new(Vec::new()));
        let channels = router.list_channels().unwrap();
        assert_eq!(channels.len(), 1);
        let native = &channels[0];
        assert_eq!(native.id, WINDOWS_NATIVE_CHANNEL_ID);
        assert_eq!(native.channel_type, ChannelType::WindowsNative);
        assert!(native.enabled);
        assert!(native.built_in);
        assert!(!native.has_credentials);

        let routes = router.list_routes().unwrap();
        assert_eq!(routes.len(), 1);
        let fallback = &routes[0];
        assert_eq!(fallback.id, DEFAULT_ROUTE_ID);
        assert!(fallback.enabled);
        assert!(fallback.built_in);
        assert_eq!(fallback.source_scope, RouteSourceScope::All);
        assert_eq!(fallback.min_level, NotificationLevel::Info);
        assert_eq!(fallback.target_channel_ids, vec!["windows_native"]);

        assert_eq!(router.get_quiet_hours().unwrap(), QuietHours::default());
        // The quiet-hours default is not seeded into settings (first-start
        // appearance defaults stay exactly four rows).
        let rows = _db
            .read_json("SELECT COUNT(*) AS n FROM settings", &[])
            .unwrap();
        assert_eq!(rows[0]["n"], 4);
    }

    #[test]
    fn channel_crud_roundtrip_keeps_credentials_encrypted_and_redacted() {
        let (router, clock, db) = router(ScriptedTransport::new(Vec::new()));
        let credentials = ChannelCredentials {
            token: Some("plain-token-abc".to_string()),
            secret: Some("plain-secret-xyz".to_string()),
            device_key: None,
        };
        let mut input = webhook_input("Ops webhook", "https://hooks.example.test/ops");
        input.credentials = Some(credentials.clone());
        input.timeout_seconds = 15;
        input.rate_limit_per_minute = 30;
        input.follow_quiet_hours = false;
        let created = router.create_channel(input.clone()).unwrap();
        assert_eq!(created.name, "Ops webhook");
        assert_eq!(created.channel_type, ChannelType::Webhook);
        assert!(created.has_credentials);
        assert!(created.credentials_redacted);
        assert_eq!(created.timeout_seconds, 15);
        assert_eq!(created.rate_limit_per_minute, 30);
        assert!(!created.follow_quiet_hours);
        assert!(!created.built_in);
        let serialized_view = serde_json::to_string(&created).unwrap();
        assert!(!serialized_view.contains("plain-token-abc"));
        assert!(!serialized_view.contains("plain-secret-xyz"));
        assert!(!serialized_view.contains("ciphertext"));
        assert!(!serialized_view.contains("DPAPI"));

        // Raw row carries only ciphertext that does not contain the secret.
        let rows = db
            .read_json(
                "SELECT hex(credential_ciphertext) AS cipher, params_json FROM notification_channels WHERE id = ?1",
                &[&created.id],
            )
            .unwrap();
        let cipher_hex = rows[0]["cipher"].as_str().unwrap();
        let cipher_bytes = crate::infrastructure::channels::tests_hex_decode(cipher_hex);
        assert!(!cipher_bytes.is_empty());
        assert!(!cipher_bytes
            .windows(b"plain-token-abc".len())
            .any(|window| window == b"plain-token-abc"));
        assert!(cipher_bytes.starts_with(b"DPAPI"));
        let stored = load_channel(&db, &created.id).unwrap().unwrap();
        let decrypted = stored.decrypt_credentials(&XorProtector).unwrap().unwrap();
        assert_eq!(decrypted, credentials);
        assert!(!rows[0]["params_json"].as_str().unwrap().contains("plain-token"));

        // Update without credentials keeps the old ciphertext.
        let mut update = input.clone();
        update.name = "Ops webhook renamed".to_string();
        update.credentials = None;
        let updated = router.update_channel(&created.id, update.clone()).unwrap();
        assert_eq!(updated.name, "Ops webhook renamed");
        assert!(updated.has_credentials);
        let still_same = load_channel(&db, &created.id).unwrap().unwrap();
        assert_eq!(still_same.credential_ciphertext, stored.credential_ciphertext);
        assert_eq!(still_same.created_at, stored.created_at);
        assert_eq!(still_same.updated_at, updated.updated_at);

        // Replacing credentials swaps ciphertext; clearing drops it.
        clock.set("2026-01-01T00:00:05Z".parse().unwrap());
        let mut rotate = update.clone();
        rotate.credentials = Some(ChannelCredentials {
            token: Some("rotated-token".to_string()),
            secret: None,
            device_key: None,
        });
        let rotated = router.update_channel(&created.id, rotate).unwrap();
        assert!(rotated.has_credentials);
        let rotated_stored = load_channel(&db, &created.id).unwrap().unwrap();
        assert_ne!(
            rotated_stored.credential_ciphertext,
            stored.credential_ciphertext
        );
        assert_eq!(
            rotated_stored
                .decrypt_credentials(&XorProtector)
                .unwrap()
                .unwrap()
                .token
                .as_deref(),
            Some("rotated-token")
        );
        let mut clear = update;
        clear.credentials = None;
        clear.clear_credentials = true;
        let cleared = router.update_channel(&created.id, clear).unwrap();
        assert!(!cleared.has_credentials);
        assert!(load_channel(&db, &created.id)
            .unwrap()
            .unwrap()
            .credential_ciphertext
            .is_none());

        // List returns redacted views only; config export never leaks secrets.
        let listed = router.list_channels().unwrap();
        assert_eq!(listed.len(), 2);
        let export = ConfigService::new(&db).export_config().unwrap();
        let export_text = export.to_string();
        assert!(!export_text.contains("plain-token-abc"));
        assert!(!export_text.contains("plain-secret-xyz"));
        assert!(!export_text.contains("rotated-token"));

        router.delete_channel(&created.id).unwrap();
        assert!(matches!(
            router.get_channel(&created.id).unwrap_err().code,
            NotificationRouterErrorCode::NotFound
        ));
    }

    #[test]
    fn channel_validation_conflicts_and_credential_failure_boundaries() {
        let transport = ScriptedTransport::new(Vec::new());
        let db = Arc::new(Database::open_in_memory().unwrap());
        let clock = Arc::new(TestClock::new());
        let router = NotificationRouter::new(
            db.clone(),
            clock.clone(),
            transport,
            Arc::new(FailingProtector),
        );

        // Validation failures.
        let mut bad = webhook_input("", "https://hooks.example.test/x");
        assert_eq!(
            router.create_channel(bad.clone()).unwrap_err().code,
            NotificationRouterErrorCode::Validation
        );
        bad.name = "ok".to_string();
        bad.params = json!({});
        assert_eq!(
            router.create_channel(bad.clone()).unwrap_err().code,
            NotificationRouterErrorCode::Validation
        );
        bad.params = json!({"url": "https://hooks.example.test/x", "secret": "inline"});
        assert!(router.create_channel(bad.clone()).unwrap_err().message.contains("credential"));
        bad.params = json!({"url": "https://hooks.example.test/x"});
        bad.timeout_seconds = 0;
        assert_eq!(
            router.create_channel(bad.clone()).unwrap_err().code,
            NotificationRouterErrorCode::Validation
        );
        bad.timeout_seconds = 10;
        bad.rate_limit_per_minute = 0;
        assert_eq!(
            router.create_channel(bad.clone()).unwrap_err().code,
            NotificationRouterErrorCode::Validation
        );
        bad.rate_limit_per_minute = 20;

        // Built-in singleton cannot be recreated or deleted.
        let mut dup_native = bad.clone();
        dup_native.channel_type = ChannelType::WindowsNative;
        dup_native.params = json!({});
        let conflict = router.create_channel(dup_native).unwrap_err();
        assert_eq!(conflict.code, NotificationRouterErrorCode::Conflict);
        assert_eq!(conflict.detail.as_deref(), Some("windows_native_exists"));
        assert_eq!(
            router.delete_channel(WINDOWS_NATIVE_CHANNEL_ID).unwrap_err().code,
            NotificationRouterErrorCode::Conflict
        );

        // DPAPI unavailable fails closed: no row written with secret.
        let mut with_secret = bad.clone();
        with_secret.credentials = Some(ChannelCredentials {
            token: Some("must-not-store-plaintext".to_string()),
            ..Default::default()
        });
        let error = router.create_channel(with_secret.clone()).unwrap_err();
        assert_eq!(
            error.code,
            NotificationRouterErrorCode::CredentialUnavailable
        );
        assert_eq!(error.detail.as_deref(), Some("credential_unavailable"));
        let count = db
            .read_json("SELECT COUNT(*) AS n FROM notification_channels WHERE name = 'ok'", &[])
            .unwrap();
        assert_eq!(count[0]["n"], 0);

        // Channels without credentials still work while DPAPI is unavailable.
        let created = router.create_channel(bad.clone()).unwrap();
        assert!(!created.has_credentials);

        // Updating credentials fails and preserves the previous ciphertext;
        // updating other fields without credentials still succeeds.
        let mut update_with_secret = bad.clone();
        update_with_secret.name = "should not apply".to_string();
        update_with_secret.credentials = Some(ChannelCredentials {
            token: Some("cannot-protect".to_string()),
            ..Default::default()
        });
        assert_eq!(
            router
                .update_channel(&created.id, update_with_secret)
                .unwrap_err()
                .code,
            NotificationRouterErrorCode::CredentialUnavailable
        );
        let unchanged = load_channel(&db, &created.id).unwrap().unwrap();
        assert_eq!(unchanged.name, "ok");
        assert!(unchanged.credential_ciphertext.is_none());

        // Type changes are rejected.
        let mut change_type = bad;
        change_type.channel_type = ChannelType::Bark;
        assert_eq!(
            router.update_channel(&created.id, change_type).unwrap_err().code,
            NotificationRouterErrorCode::Validation
        );
    }

    #[test]
    fn protected_update_keeps_old_ciphertext_when_new_protection_fails() {
        let (router, _clock, db) = router(ScriptedTransport::new(Vec::new()));
        let mut input = webhook_input("Ops", "https://hooks.example.test/x");
        input.credentials = Some(ChannelCredentials {
            token: Some("first-token".to_string()),
            ..Default::default()
        });
        let created = router.create_channel(input.clone()).unwrap();
        let before = load_channel(&db, &created.id)
            .unwrap()
            .unwrap()
            .credential_ciphertext
            .unwrap();
        let failing = NotificationRouter::with_options(
            db.clone(),
            Arc::new(TestClock::new()),
            ScriptedTransport::new(Vec::new()),
            Arc::new(FailingProtector),
            NotificationRouterOptions::default(),
        );
        let mut rotate = input;
        rotate.credentials = Some(ChannelCredentials {
            token: Some("cannot-save".to_string()),
            ..Default::default()
        });
        assert_eq!(
            failing
                .update_channel(&created.id, rotate)
                .unwrap_err()
                .code,
            NotificationRouterErrorCode::CredentialUnavailable
        );
        let after = load_channel(&db, &created.id)
            .unwrap()
            .unwrap()
            .credential_ciphertext
            .unwrap();
        assert_eq!(before, after);
    }

    // -- Routes -------------------------------------------------------------

    #[test]
    fn route_crud_validates_targets_scopes_and_built_in_protection() {
        let (router, _clock, _db) = router(ScriptedTransport::new(Vec::new()));
        let channel = router
            .create_channel(webhook_input("Ops", "https://hooks.example.test/x"))
            .unwrap();

        let input = NotificationRouteInput {
            name: "Warnings to Ops".to_string(),
            enabled: true,
            sort_order: 10,
            source_scope: RouteSourceScope::Tasks,
            source_registration_ids: Vec::new(),
            min_level: NotificationLevel::Warning,
            target_channel_ids: vec![channel.id.clone(), channel.id.clone()],
        };
        let route = router.create_route(input.clone()).unwrap();
        assert_eq!(route.name, "Warnings to Ops");
        assert_eq!(route.sort_order, 10);
        assert_eq!(route.source_scope, RouteSourceScope::Tasks);
        assert_eq!(route.min_level, NotificationLevel::Warning);
        assert_eq!(route.target_channel_ids, vec![channel.id.clone()]);
        assert!(!route.built_in);
        let routes = router.list_routes().unwrap();
        assert!(routes.iter().any(|item| item.id == route.id));

        let invalid_target = NotificationRouteInput {
            target_channel_ids: vec!["missing".to_string()],
            ..input.clone()
        };
        assert_eq!(
            router.create_route(invalid_target).unwrap_err().code,
            NotificationRouterErrorCode::Validation
        );
        let empty_targets = NotificationRouteInput {
            target_channel_ids: Vec::new(),
            ..input.clone()
        };
        assert_eq!(
            router.create_route(empty_targets).unwrap_err().code,
            NotificationRouterErrorCode::Validation
        );
        let missing_registrations = NotificationRouteInput {
            source_scope: RouteSourceScope::Registrations,
            source_registration_ids: Vec::new(),
            ..input.clone()
        };
        assert_eq!(
            router.create_route(missing_registrations).unwrap_err().code,
            NotificationRouterErrorCode::Validation
        );

        let updated = router
            .update_route(
                &route.id,
                NotificationRouteInput {
                    name: "Critical to Ops".to_string(),
                    min_level: NotificationLevel::Error,
                    ..input.clone()
                },
            )
            .unwrap();
        assert_eq!(updated.name, "Critical to Ops");
        assert_eq!(updated.min_level, NotificationLevel::Error);
        assert_eq!(updated.id, route.id);

        assert_eq!(
            router.delete_route(DEFAULT_ROUTE_ID).unwrap_err().code,
            NotificationRouterErrorCode::Conflict
        );
        router.delete_route(&route.id).unwrap();
        assert_eq!(
            router.get_route(&route.id).unwrap_err().code,
            NotificationRouterErrorCode::NotFound
        );
    }

    #[test]
    fn deleting_channel_prunes_it_from_route_targets() {
        let (router, _clock, _db) = router(ScriptedTransport::new(Vec::new()));
        let channel = router
            .create_channel(webhook_input("Ops", "https://hooks.example.test/x"))
            .unwrap();
        let route = router
            .create_route(NotificationRouteInput {
                name: "Ops".to_string(),
                enabled: true,
                sort_order: 1,
                source_scope: RouteSourceScope::All,
                source_registration_ids: Vec::new(),
                min_level: NotificationLevel::Info,
                target_channel_ids: vec![WINDOWS_NATIVE_CHANNEL_ID.to_string(), channel.id.clone()],
            })
            .unwrap();
        router.delete_channel(&channel.id).unwrap();
        let after = router.get_route(&route.id).unwrap();
        assert_eq!(after.target_channel_ids, vec![WINDOWS_NATIVE_CHANNEL_ID.to_string()]);
    }

    #[test]
    fn routes_match_source_scopes_min_level_and_deduplicate_channels() {
        let transport = ScriptedTransport::new(Vec::new());
        let (router, _clock, _db) = router(transport.clone());
        let channel = router
            .create_channel(webhook_input("Ops", "https://hooks.example.test/x"))
            .unwrap();
        let route = |name: &str, scope: RouteSourceScope, ids: Vec<&str>, min_level: NotificationLevel| {
            NotificationRouteInput {
                name: name.to_string(),
                enabled: true,
                sort_order: 10,
                source_scope: scope,
                source_registration_ids: ids.into_iter().map(str::to_string).collect(),
                min_level,
                target_channel_ids: vec![channel.id.clone()],
            }
        };
        let tasks = router
            .create_route(route("tasks", RouteSourceScope::Tasks, vec![], NotificationLevel::Info))
            .unwrap();
        let services = router
            .create_route(route("services", RouteSourceScope::Services, vec![], NotificationLevel::Info))
            .unwrap();
        let gateway = router
            .create_route(route("gateway", RouteSourceScope::GatewaySystem, vec![], NotificationLevel::Info))
            .unwrap();
        let regs = router
            .create_route(route(
                "regs",
                RouteSourceScope::Registrations,
                vec!["reg-a"],
                NotificationLevel::Warning,
            ))
            .unwrap();

        // Info task event hits the tasks route plus the seeded fallback route.
        let outcome = router
            .dispatch(&registration_event("reg-a", NotificationLevel::Info), T0.parse().unwrap())
            .unwrap();
        assert_eq!(outcome.matched_routes, 2);
        // Warning reg-a hits tasks + regs + fallback, channel is deduplicated.
        let outcome = router
            .dispatch(&registration_event("reg-a", NotificationLevel::Warning), T0.parse().unwrap())
            .unwrap();
        assert_eq!(outcome.matched_routes, 3);
        assert_eq!(outcome.external_queued, 1);
        // Service event hits services + fallback only.
        let service_event = event(
            NotificationSource::Registration("reg-a".to_string()),
            NotificationLevel::Info,
            NotificationEntityType::Service,
            "svc-1",
        );
        let outcome = router
            .dispatch(&service_event, T0.parse().unwrap())
            .unwrap();
        assert_eq!(outcome.matched_routes, 2);
        // System event hits gateway/system + fallback.
        let system_event = event(
            NotificationSource::System,
            NotificationLevel::Info,
            NotificationEntityType::Gateway,
            "gateway",
        );
        let outcome = router
            .dispatch(&system_event, T0.parse().unwrap())
            .unwrap();
        assert_eq!(outcome.matched_routes, 2);
        // Warning for a different registration does not hit registrations list.
        let other = event(
            NotificationSource::Registration("reg-b".to_string()),
            NotificationLevel::Warning,
            NotificationEntityType::Task,
            "exec-2",
        );
        let outcome = router.dispatch(&other, T0.parse().unwrap()).unwrap();
        assert_eq!(outcome.matched_routes, 2);

        router.delete_route(&tasks.id).unwrap();
        router.delete_route(&services.id).unwrap();
        router.delete_route(&gateway.id).unwrap();
        router.delete_route(&regs.id).unwrap();
        wait_for("five external deliveries", || {
            (transport.call_count() == 5).then_some(())
        });
    }

    // -- Quiet hours --------------------------------------------------------

    #[test]
    fn quiet_hours_validation_and_error_pass_through() {
        let transport = ScriptedTransport::new(Vec::new());
        let (router, _clock, _db) = router(transport.clone());
        let channel = router
            .create_channel(webhook_input("Ops", "https://hooks.example.test/x"))
            .unwrap();
        router
            .create_route(NotificationRouteInput {
                name: "Ops all".to_string(),
                enabled: true,
                sort_order: 1,
                source_scope: RouteSourceScope::All,
                source_registration_ids: Vec::new(),
                min_level: NotificationLevel::Info,
                target_channel_ids: vec![
                    WINDOWS_NATIVE_CHANNEL_ID.to_string(),
                    channel.id.clone(),
                ],
            })
            .unwrap();

        let invalid = QuietHours {
            start: "25:00".to_string(),
            ..QuietHours::default()
        };
        assert_eq!(
            router.set_quiet_hours(invalid).unwrap_err().code,
            NotificationRouterErrorCode::Validation
        );
        let same = QuietHours {
            start: "08:00".to_string(),
            end: "08:00".to_string(),
            ..QuietHours::default()
        };
        assert_eq!(
            router.set_quiet_hours(same).unwrap_err().code,
            NotificationRouterErrorCode::Validation
        );

        let quiet = QuietHours {
            enabled: true,
            start: "11:00".to_string(),
            end: "13:00".to_string(),
            allow_error: false,
        };
        let saved = router.set_quiet_hours(quiet.clone()).unwrap();
        assert_eq!(saved, quiet);
        assert_eq!(router.get_quiet_hours().unwrap(), quiet);

        let during = local_utc(12, 0);
        let outside = local_utc(9, 0);
        assert!(quiet.is_active_at(during));
        assert!(!quiet.is_active_at(outside));

        // Inside quiet hours: both desktop and external are suppressed, but
        // the suppression is recorded for external diagnostics.
        let outcome = router
            .dispatch(&registration_event("reg-a", NotificationLevel::Warning), during)
            .unwrap();
        assert!(!outcome.desktop);
        assert_eq!(outcome.suppressed_quiet_hours, 2);
        assert_eq!(outcome.external_queued, 0);
        let deliveries = router.list_deliveries(DeliveryQuery::default()).unwrap();
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0].status, DeliveryStatus::SuppressedQuietHours);
        assert_eq!(deliveries[0].channel_id, channel.id);

        // Error pass-through config lets error through while warning is blocked.
        let quiet_error = QuietHours {
            allow_error: true,
            ..quiet.clone()
        };
        router.set_quiet_hours(quiet_error).unwrap();
        let warning = router
            .dispatch(&registration_event("reg-b", NotificationLevel::Warning), during)
            .unwrap();
        assert!(!warning.desktop);
        assert_eq!(warning.external_queued, 0);
        let error = router
            .dispatch(&registration_event("reg-c", NotificationLevel::Error), during)
            .unwrap();
        assert!(error.desktop);
        assert_eq!(error.external_queued, 1);

        // A channel that opts out of quiet hours still delivers; the desktop
        // channel keeps following quiet hours and stays suppressed.
        let mut update = NotificationChannelInput::webhook("Ops", "https://hooks.example.test/x");
        update.follow_quiet_hours = false;
        update.credentials = None;
        router.update_channel(&channel.id, update).unwrap();
        let outcome = router
            .dispatch(&registration_event("reg-d", NotificationLevel::Warning), during)
            .unwrap();
        assert!(!outcome.desktop);
        assert_eq!(outcome.external_queued, 1);

        // Outside quiet hours everything delivers again.
        let outcome = router
            .dispatch(&registration_event("reg-e", NotificationLevel::Info), outside)
            .unwrap();
        assert!(outcome.desktop);
        assert_eq!(outcome.external_queued, 1);
        wait_for("quiet-hours pass-through deliveries", || {
            (transport.call_count() >= 3).then_some(())
        });
    }

    #[test]
    fn quiet_hours_window_spanning_midnight_works() {
        let quiet = QuietHours {
            enabled: true,
            start: "22:00".to_string(),
            end: "07:00".to_string(),
            allow_error: false,
        };
        assert!(quiet.is_active_at(local_utc(23, 0)));
        assert!(quiet.is_active_at(local_utc(2, 0)));
        assert!(!quiet.is_active_at(local_utc(7, 0)));
        assert!(!quiet.is_active_at(local_utc(12, 0)));
        let disabled = QuietHours {
            enabled: false,
            ..quiet
        };
        assert!(!disabled.is_active_at(local_utc(23, 0)));
    }

    // -- Dual-layer rate limits --------------------------------------------

    #[test]
    fn source_level_limit_suppresses_all_channels_per_source_window() {
        let transport = ScriptedTransport::new(Vec::new());
        let (router, _clock, _db) = router_with(
            transport.clone(),
            NotificationRouterOptions {
                source_rate_limit: 2,
                source_rate_window: StdDuration::from_secs(60),
                target_rate_window: StdDuration::from_secs(60),
                queue_capacity: 16,
            },
        );
        let channel = router
            .create_channel(webhook_input("Ops", "https://hooks.example.test/x"))
            .unwrap();
        router
            .create_route(NotificationRouteInput {
                name: "Ops all".to_string(),
                enabled: true,
                sort_order: 1,
                source_scope: RouteSourceScope::All,
                source_registration_ids: Vec::new(),
                min_level: NotificationLevel::Info,
                target_channel_ids: vec![channel.id.clone()],
            })
            .unwrap();

        let now: DateTime<Utc> = T0.parse().unwrap();
        for _ in 0..2 {
            let outcome = router
                .dispatch(&registration_event("reg-a", NotificationLevel::Info), now)
                .unwrap();
            assert!(!outcome.source_suppressed);
            assert_eq!(outcome.external_queued, 1);
        }
        let suppressed = router
            .dispatch(&registration_event("reg-a", NotificationLevel::Info), now)
            .unwrap();
        assert!(suppressed.source_suppressed);
        assert_eq!(suppressed.external_queued, 0);
        // Another source has its own bucket.
        let other_source = router
            .dispatch(&registration_event("reg-b", NotificationLevel::Info), now)
            .unwrap();
        assert!(!other_source.source_suppressed);
        assert_eq!(other_source.external_queued, 1);
        // After the window elapses the original bucket accepts again.
        let later = now + ChronoDuration::seconds(61);
        let recovered = router
            .dispatch(&registration_event("reg-a", NotificationLevel::Info), later)
            .unwrap();
        assert!(!recovered.source_suppressed);
        assert_eq!(recovered.external_queued, 1);
        // Four deliveries were queued in total (two + reg-b + recovered);
        // wait for all of them via the transport signal instead of racing an
        // equality check on the worker's progress.
        transport.wait_for_calls(4);
        assert_eq!(transport.call_count(), 4);
    }

    #[test]
    fn target_channel_limit_slides_per_channel_and_advances_with_clock() {
        let transport = ScriptedTransport::new(Vec::new());
        let (router, _clock, _db) = router_with(
            transport.clone(),
            NotificationRouterOptions {
                source_rate_limit: 100,
                source_rate_window: StdDuration::from_secs(60),
                target_rate_window: StdDuration::from_secs(60),
                queue_capacity: 16,
            },
        );
        let mut input = webhook_input("Ops", "https://hooks.example.test/x");
        input.rate_limit_per_minute = 2;
        let channel = router.create_channel(input).unwrap();
        router
            .create_route(NotificationRouteInput {
                name: "Ops all".to_string(),
                enabled: true,
                sort_order: 1,
                source_scope: RouteSourceScope::All,
                source_registration_ids: Vec::new(),
                min_level: NotificationLevel::Info,
                target_channel_ids: vec![channel.id.clone()],
            })
            .unwrap();

        let now: DateTime<Utc> = T0.parse().unwrap();
        for index in 0..2 {
            let outcome = router
                .dispatch(
                    &registration_event(&format!("reg-{index}"), NotificationLevel::Info),
                    now,
                )
                .unwrap();
            assert_eq!(outcome.external_queued, 1, "first two accepted");
        }
        let limited = router
            .dispatch(
                &registration_event("reg-over", NotificationLevel::Info),
                now,
            )
            .unwrap();
        assert_eq!(limited.rate_limited, 1);
        assert_eq!(limited.external_queued, 0);
        let rows = router.list_deliveries(DeliveryQuery::default()).unwrap();
        let limited_record = rows
            .iter()
            .find(|record| record.status == DeliveryStatus::RateLimited)
            .expect("rate limit delivery record");
        assert!(limited_record
            .error_summary
            .as_deref()
            .unwrap()
            .contains("rate limit"));
        assert_eq!(limited_record.attempts, 0);

        // Advancing 60s clears the channel bucket.
        let later = now + ChronoDuration::seconds(60);
        let recovered = router
            .dispatch(&registration_event("reg-later", NotificationLevel::Info), later)
            .unwrap();
        assert_eq!(recovered.external_queued, 1);
        assert_eq!(recovered.rate_limited, 0);
        wait_for("three delivered calls", || {
            (transport.call_count() == 3).then_some(())
        });
    }

    // -- Delivery diagnostics / non-blocking / test send -------------------

    #[test]
    fn delivery_failure_is_non_blocking_retried_once_and_diagnosed() {
        let transport = ScriptedTransport::new(vec![
            Reply::Hang(StdDuration::from_millis(150)),
            Reply::Timeout,
        ]);
        let (router, _clock, db) = router(transport.clone());
        let mut input = webhook_input("Ops", "https://hooks.example.test/x");
        input.credentials = Some(ChannelCredentials {
            token: Some("very-secret-token".to_string()),
            ..Default::default()
        });
        let channel = router.create_channel(input).unwrap();
        router
            .create_route(NotificationRouteInput {
                name: "Ops all".to_string(),
                enabled: true,
                sort_order: 1,
                source_scope: RouteSourceScope::All,
                source_registration_ids: Vec::new(),
                min_level: NotificationLevel::Info,
                target_channel_ids: vec![channel.id.clone()],
            })
            .unwrap();

        let started = Instant::now();
        let outcome = router
            .dispatch(&registration_event("reg-a", NotificationLevel::Error), T0.parse().unwrap())
            .unwrap();
        let dispatch_elapsed = started.elapsed();
        assert_eq!(outcome.external_queued, 1);
        assert!(
            dispatch_elapsed < StdDuration::from_millis(100),
            "dispatch must not block on external HTTP: {dispatch_elapsed:?}"
        );
        let row = wait_for("failed delivery record", || {
            router
                .list_deliveries(DeliveryQuery::default())
                .ok()
                .and_then(|rows| rows.into_iter().find(|item| item.status == DeliveryStatus::Failed))
        });
        assert_eq!(row.channel_id, channel.id);
        assert_eq!(row.attempts, 2);
        assert_eq!(row.source_key, "registration:reg-a");
        assert_eq!(row.level, NotificationLevel::Error);
        assert!(row.started_at.starts_with("2026-01-01"));
        assert!(row.finished_at.is_some());
        assert!(row.error_summary.as_deref().unwrap().contains("timed out"));
        let summary = row.error_summary.unwrap();
        assert!(!summary.contains("very-secret-token"));
        assert_eq!(transport.call_count(), 2);
        // Router never writes Activity rows (NotificationRuntime owns them).
        let activities = db
            .read_json("SELECT COUNT(*) AS n FROM activities", &[])
            .unwrap();
        assert_eq!(activities[0]["n"], 0);
    }

    #[test]
    fn delivery_error_body_echoing_secret_is_redacted_in_record() {
        let transport = ScriptedTransport::new(vec![
            Reply::Ok(500, "echo very-secret-token in body"),
            Reply::Ok(500, "echo very-secret-token in body"),
        ]);
        let (router, _clock, _db) = router(transport);
        let mut input = webhook_input("Ops", "https://hooks.example.test/x");
        input.credentials = Some(ChannelCredentials {
            token: Some("very-secret-token".to_string()),
            ..Default::default()
        });
        let channel = router.create_channel(input).unwrap();
        router
            .create_route(NotificationRouteInput {
                name: "Ops all".to_string(),
                enabled: true,
                sort_order: 1,
                source_scope: RouteSourceScope::All,
                source_registration_ids: Vec::new(),
                min_level: NotificationLevel::Info,
                target_channel_ids: vec![channel.id],
            })
            .unwrap();
        router
            .dispatch(&registration_event("reg-a", NotificationLevel::Error), T0.parse().unwrap())
            .unwrap();
        let row = wait_for("redacted failed delivery", || {
            router
                .list_deliveries(DeliveryQuery::default())
                .ok()
                .and_then(|rows| rows.into_iter().next())
        });
        assert_eq!(row.status, DeliveryStatus::Failed);
        assert_eq!(row.attempts, 2);
        assert_eq!(row.http_status, Some(500));
        let summary = row.error_summary.unwrap();
        assert!(summary.contains("[redacted]"));
        assert!(!summary.contains("very-secret-token"));
    }

    #[test]
    fn test_send_covers_external_success_failure_and_windows_native_locally() {
        let transport = ScriptedTransport::new(vec![
            Reply::Ok(200, "{\"ok\":true}"),
            Reply::Timeout,
            Reply::Timeout,
        ]);
        let (router, _clock, db) = router(transport.clone());
        let local = router
            .create_channel(webhook_input("Ops", "https://hooks.example.test/x"))
            .unwrap();

        let first = router.test_send(&local.id).unwrap();
        assert!(first.ok);
        assert_eq!(first.status, DeliveryStatus::Delivered);
        assert_eq!(first.attempts, 1);
        assert_eq!(first.http_status, Some(200));
        assert_eq!(first.channel_id, local.id);
        assert!(first.delivery_id.is_some());
        assert_eq!(transport.call_count(), 1);

        let failed = router.test_send(&local.id).unwrap();
        assert!(!failed.ok);
        assert_eq!(failed.status, DeliveryStatus::Failed);
        assert_eq!(failed.attempts, 2);
        assert!(failed.error_summary.as_deref().unwrap().contains("timed out"));
        assert_eq!(transport.call_count(), 3);

        // windows_native test send never sends a real desktop toast.
        let native = router.test_send(WINDOWS_NATIVE_CHANNEL_ID).unwrap();
        assert!(native.ok);
        assert_eq!(native.status, DeliveryStatus::Delivered);
        assert_eq!(native.attempts, 0);
        assert!(native.delivery_id.is_some());
        assert_eq!(transport.call_count(), 3, "native test must not call HTTP");

        assert_eq!(
            router.test_send("missing").unwrap_err().code,
            NotificationRouterErrorCode::NotFound
        );

        let records = router.list_deliveries(DeliveryQuery::default()).unwrap();
        assert_eq!(records.len(), 3);
        assert_eq!(records[0].source_key, "test");
        let failed_records = router
            .list_deliveries(DeliveryQuery {
                channel_id: Some(local.id.clone()),
                status: Some(DeliveryStatus::Failed),
                limit: Some(10),
            })
            .unwrap();
        assert_eq!(failed_records.len(), 1);
        assert_eq!(failed_records[0].status, DeliveryStatus::Failed);
        let capped = router
            .list_deliveries(DeliveryQuery {
                limit: Some(1),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(capped.len(), 1);
        assert!(capped[0].id > failed_records[0].id);
        let _ = db;
    }

    #[test]
    fn test_send_bypasses_quiet_hours_and_records_credential_unavailable() {
        let transport = ScriptedTransport::new(vec![Reply::Ok(200, "{}")]);
        let (router, _clock, db) = router(transport.clone());
        let input = webhook_input("Ops", "https://hooks.example.test/x");
        let channel = router.create_channel(input).unwrap();
        let quiet = QuietHours {
            enabled: true,
            start: "11:00".to_string(),
            end: "13:00".to_string(),
            allow_error: false,
        };
        router.set_quiet_hours(quiet).unwrap();
        let result = router.test_send(&channel.id).unwrap();
        assert!(result.ok, "manual connectivity test ignores quiet hours");

        // A channel whose ciphertext cannot be unprotected reports explicit
        // credential unavailable rather than silently sending.
        let mut input_with_secret = webhook_input("Broken", "https://hooks.example.test/y");
        input_with_secret.credentials = Some(ChannelCredentials {
            token: Some("will-be-locked".to_string()),
            ..Default::default()
        });
        let broker = router.create_channel(input_with_secret).unwrap();
        let db2 = db.clone();
        let failing = NotificationRouter::with_options(
            db2,
            Arc::new(TestClock::new()),
            transport,
            Arc::new(FailingProtector),
            NotificationRouterOptions::default(),
        );
        let result = failing.test_send(&broker.id).unwrap();
        assert!(!result.ok);
        assert_eq!(result.status, DeliveryStatus::Failed);
        assert_eq!(result.attempts, 0);
        let summary = result.error_summary.unwrap();
        assert!(summary.contains("credential protection unavailable"));
        assert!(!summary.contains("will-be-locked"));
    }
}
