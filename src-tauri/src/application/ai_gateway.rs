//! Local AI gateway application layer (doc/01 §6.11/§6.12, doc/02 §6.8/§6.9,
//! §13.1 v1.1, §19.3): AI providers with DPAPI-protected keys, logical model
//! routes, per-registration `ScriptAiPolicy`, external callers with hashed
//! bearer tokens and capability grants, gateway settings, daily quota
//! governance with local natural-day circuit breaking, run-scoped
//! `PM_AI_TOKEN` lifecycle and the unified `gateway_audit_ledger`.
//!
//! The HTTP listener itself lives in `interfaces/http` (Task 7.2). This module
//! owns the request admission/authorization/quota/failover/audit engine so it
//! is fully testable offline through an injected `HttpTransport`. Audit rows
//! store only summaries — never prompts, completions, request bodies or
//! credential material.
#![allow(dead_code)]

use crate::application::task_service::Clock;
use crate::infrastructure::channels::{
    HttpRequest, HttpTransport, TransportError, WinHttpTransport,
};
use crate::infrastructure::db::{Database, DbError, ReadRow};
use crate::platform::windows::credentials::{random_bytes, SecretProtector};
use crate::platform::windows::notifications::{
    NotificationActivation, NotificationEntityType, NotificationEvent, NotificationLevel,
    NotificationSource,
};
use crate::protocol::context_builder::AiGatewayContext;
use chrono::{DateTime, Duration as ChronoDuration, Local, SecondsFormat, TimeZone, Utc};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, Instant};
use uuid::Uuid;
use zeroize::Zeroize;

pub const GATEWAY_SETTINGS_KEY: &str = "gateway";
pub const CIRCUIT_STATE_KEY: &str = "ai_gateway_circuit_state";
pub const DEFAULT_GATEWAY_PORT: u16 = 17890;
pub const DEFAULT_PROVIDER_TIMEOUT_SECONDS: u32 = 60;
pub const DEFAULT_MAX_CONCURRENT_STREAMS: u32 = 4;
pub const DEFAULT_MAX_TOKENS_PER_REQUEST: u32 = 4096;
pub const DEFAULT_CONTROL_RPM_LIMIT: u32 = 60;
pub const DEFAULT_RUN_TOKEN_TTL_SECONDS: u64 = 12 * 3600;
pub const DEFAULT_AUDIT_LIMIT: u32 = 50;
pub const MAX_AUDIT_LIMIT: u32 = 200;
pub const MAX_PROVIDER_NAME_CHARS: usize = 100;
pub const MAX_CALLER_NAME_CHARS: usize = 100;

// Subdomain modules (phase 3 ai_gateway split); every public item is
// re-exported here so `application::ai_gateway::*` paths stay unchanged.
mod audit;
mod callers;
mod policy;
mod providers;
mod proxy;
mod quota;
mod routes;
mod tokens;

pub use audit::{AuditPrincipalType, GatewayAuditQuery, GatewayAuditRecord, GatewayEntryType};
pub use callers::{
    CallerScriptPermission, CallerScriptPermissionInput, CreatedExternalCaller,
    ExternalCallerInput, ExternalCallerView, GatewayCapability, PrincipalType,
};
pub use policy::ScriptAiPolicy;
pub use providers::{AiProviderInput, AiProviderView, ProviderTestResult};
pub use proxy::{DefaultAiTransport, ProxyResponse};
pub use quota::{GatewayPrincipalUsage, GatewayUsageSummary};
pub use routes::{ModelRouteInput, ModelRouteView, ModelTarget};
pub use tokens::{PreparedRunGateway, RunToken};

// ---------------------------------------------------------------------------
// Errors / tiny helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiGatewayErrorCode {
    Validation,
    NotFound,
    Conflict,
    Forbidden,
    Unauthorized,
    RateLimited,
    Storage,
    CredentialUnavailable,
    Unavailable,
}

impl AiGatewayErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Validation => "validation",
            Self::NotFound => "not_found",
            Self::Conflict => "conflict",
            Self::Forbidden => "forbidden",
            Self::Unauthorized => "unauthorized",
            Self::RateLimited => "rate_limited",
            Self::Storage => "storage",
            Self::CredentialUnavailable => "credential_unavailable",
            Self::Unavailable => "unavailable",
        }
    }

    pub fn status_code(self) -> u16 {
        match self {
            Self::Validation => 400,
            Self::NotFound => 404,
            Self::Conflict => 409,
            Self::Forbidden => 403,
            Self::Unauthorized => 401,
            Self::RateLimited => 429,
            Self::Storage => 500,
            Self::CredentialUnavailable => 503,
            Self::Unavailable => 502,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiGatewayError {
    pub code: AiGatewayErrorCode,
    pub message: String,
    pub detail: Option<String>,
    pub retryable: bool,
}

impl AiGatewayError {
    pub fn new(code: AiGatewayErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            detail: None,
            retryable: false,
        }
    }

    pub fn validation(message: impl Into<String>) -> Self {
        Self::new(AiGatewayErrorCode::Validation, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(AiGatewayErrorCode::NotFound, message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(AiGatewayErrorCode::Conflict, message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(AiGatewayErrorCode::Forbidden, message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(AiGatewayErrorCode::Unauthorized, message)
    }

    pub fn rate_limited(message: impl Into<String>) -> Self {
        Self::new(AiGatewayErrorCode::RateLimited, message)
    }

    pub fn storage(message: impl Into<String>) -> Self {
        Self::new(AiGatewayErrorCode::Storage, message)
    }

    pub fn credential_unavailable(message: impl Into<String>) -> Self {
        Self::new(AiGatewayErrorCode::CredentialUnavailable, message)
            .with_detail("credential_unavailable")
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(AiGatewayErrorCode::Unavailable, message).retryable()
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn retryable(mut self) -> Self {
        self.retryable = true;
        self
    }

    pub fn status_code(&self) -> u16 {
        self.code.status_code()
    }
}

impl fmt::Display for AiGatewayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for AiGatewayError {}

impl From<DbError> for AiGatewayError {
    fn from(error: DbError) -> Self {
        Self::storage(error.to_string())
    }
}

impl From<rusqlite::Error> for AiGatewayError {
    fn from(error: rusqlite::Error) -> Self {
        Self::storage(error.to_string())
    }
}

fn format_ts(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn default_true() -> bool {
    true
}

fn default_provider_timeout() -> u32 {
    DEFAULT_PROVIDER_TIMEOUT_SECONDS
}

fn default_control_rpm() -> u32 {
    DEFAULT_CONTROL_RPM_LIMIT
}

fn default_max_concurrent() -> u32 {
    DEFAULT_MAX_CONCURRENT_STREAMS
}

fn default_max_tokens() -> u32 {
    DEFAULT_MAX_TOKENS_PER_REQUEST
}

fn default_gateway_port() -> u16 {
    DEFAULT_GATEWAY_PORT
}

fn default_listen_host() -> String {
    "127.0.0.1".to_string()
}

fn empty_object() -> Value {
    json!({})
}

fn no_u32() -> u32 {
    0
}

fn no_u64() -> u64 {
    0
}

fn row_text(row: &ReadRow, key: &str) -> String {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn row_opt_text(row: &ReadRow, key: &str) -> Option<String> {
    row.get(key).and_then(Value::as_str).map(str::to_string)
}

fn row_i64(row: &ReadRow, key: &str) -> i64 {
    row.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn row_flag(row: &ReadRow, key: &str) -> bool {
    row_i64(row, key) != 0
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        text.chars().take(max).collect()
    }
}

fn sanitize_text(text: &str, max: usize) -> String {
    let cleaned: String = text
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    truncate_chars(cleaned.trim(), max)
}

fn decode_hex(hex: &str) -> Result<Vec<u8>, AiGatewayError> {
    if !hex.len().is_multiple_of(2) {
        return Err(AiGatewayError::storage("odd-length ciphertext hex"));
    }
    let bytes = hex.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        let high = (pair[0] as char)
            .to_digit(16)
            .ok_or_else(|| AiGatewayError::storage("invalid ciphertext hex"))?;
        let low = (pair[1] as char)
            .to_digit(16)
            .ok_or_else(|| AiGatewayError::storage("invalid ciphertext hex"))?;
        out.push(((high << 4) | low) as u8);
    }
    Ok(out)
}

fn sha256_hex(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn generate_token(prefix: &str) -> Result<String, AiGatewayError> {
    let bytes = random_bytes(32)
        .map_err(|error| AiGatewayError::credential_unavailable(error.to_string()))?;
    let mut out = String::with_capacity(prefix.len() + bytes.len() * 2);
    out.push_str(prefix);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    Ok(out)
}

fn local_day_info(now: DateTime<Utc>) -> (String, String, String) {
    let local = now.with_timezone(&Local);
    let date = local.date_naive();
    let start_naive = date.and_hms_opt(0, 0, 0).expect("midnight");
    let next_date = date.succ_opt().unwrap_or(date);
    let end_naive = next_date.and_hms_opt(0, 0, 0).expect("midnight");
    let start = Local
        .from_local_datetime(&start_naive)
        .earliest()
        .map(|local| local.with_timezone(&Utc))
        .unwrap_or(now);
    let end = Local
        .from_local_datetime(&end_naive)
        .earliest()
        .map(|local| local.with_timezone(&Utc))
        .unwrap_or(now);
    (
        date.format("%Y-%m-%d").to_string(),
        format_ts(start),
        format_ts(end),
    )
}

fn is_valid_alias(alias: &str) -> bool {
    let mut chars = alias.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() || alias.len() > 64 {
        return false;
    }
    chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '_' | '-'))
}

fn validate_http_url(raw: &str, field: &str) -> Result<(), AiGatewayError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AiGatewayError::validation(format!("{field} must not be empty")));
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|error| AiGatewayError::validation(format!("{field} is not a valid URL: {error}")))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(AiGatewayError::validation(format!(
            "{field} must be an http(s) URL with a host"
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(AiGatewayError::validation(format!(
            "{field} must not embed credentials in the URL; use the encrypted credential store"
        )));
    }
    Ok(())
}

fn join_url(base: &str, suffix: &str) -> String {
    format!("{}{}", base.trim_end_matches('/'), suffix)
}

fn sanitize_diagnostic(text: &str, secrets: &[&str]) -> String {
    let mut out = text.to_string();
    for secret in secrets {
        if !secret.is_empty() {
            out = out.replace(secret, "[redacted]");
        }
    }
    sanitize_text(&out, 300)
}

fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis().min(u64::MAX as u128) as u64
}

// ---------------------------------------------------------------------------
// Gateway settings
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewaySettings {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub auto_start: bool,
    #[serde(default = "default_gateway_port")]
    pub port: u16,
    #[serde(default = "default_listen_host")]
    pub listen_host: String,
}

impl Default for GatewaySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            auto_start: false,
            port: DEFAULT_GATEWAY_PORT,
            listen_host: default_listen_host(),
        }
    }
}

impl GatewaySettings {
    pub fn validate(&self) -> Result<(), AiGatewayError> {
        if !(1024..=65535).contains(&self.port) {
            return Err(AiGatewayError::validation(
                "gateway port must be within 1024..=65535",
            ));
        }
        if self.listen_host.trim() != "127.0.0.1" {
            return Err(AiGatewayError::validation(
                "gateway listenHost is locked to 127.0.0.1",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayStatus {
    pub settings: GatewaySettings,
    pub listen_address: String,
    pub active_run_tokens: usize,
    pub circuit_broken: bool,
    pub circuit_principals: Vec<String>,
    /// True only while the loopback HTTP listener is actually bound.
    #[serde(default)]
    pub listening: bool,
    /// Last listener bind/start error (if any); cleared on successful start/stop.
    #[serde(default)]
    pub bind_error: Option<String>,
}

// ---------------------------------------------------------------------------
// Principals / run tokens / proxy responses
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GatewayPrincipal {
    RunScoped {
        registration_id: String,
        run_id: String,
    },
    ExternalCaller {
        caller_id: String,
    },
    Plugin {
        registration_id: String,
    },
}

impl GatewayPrincipal {
    pub fn audit_type(&self) -> AuditPrincipalType {
        match self {
            Self::RunScoped { .. } => AuditPrincipalType::RunScopedScript,
            Self::ExternalCaller { .. } => AuditPrincipalType::ExternalCaller,
            Self::Plugin { .. } => AuditPrincipalType::Plugin,
        }
    }

    pub fn audit_id(&self) -> String {
        match self {
            Self::RunScoped { registration_id, .. } | Self::Plugin { registration_id } => {
                registration_id.clone()
            }
            Self::ExternalCaller { caller_id } => caller_id.clone(),
        }
    }

    pub fn quota_key(&self) -> String {
        match self {
            Self::RunScoped { registration_id, .. } => format!("registration:{registration_id}"),
            Self::Plugin { registration_id } => format!("registration:{registration_id}"),
            Self::ExternalCaller { caller_id } => format!("caller:{caller_id}"),
        }
    }

    pub fn target_registration_id(&self) -> Option<String> {
        match self {
            Self::RunScoped { registration_id, .. } | Self::Plugin { registration_id } => {
                Some(registration_id.clone())
            }
            Self::ExternalCaller { .. } => None,
        }
    }
}

/// Notification event sink used for the daily circuit-breaker warning
/// (doc/01 §6.11, doc/02 §15). Production wires this to NotificationRuntime so
/// Activity persistence and dispatcher rate limiting are reused unchanged.
pub trait GatewayNotificationSink: Send + Sync {
    fn publish(&self, event: NotificationEvent);
}

impl<F> GatewayNotificationSink for F
where
    F: Fn(NotificationEvent) + Send + Sync,
{
    fn publish(&self, event: NotificationEvent) {
        self(event);
    }
}

#[derive(Debug, Clone, Copy)]
pub struct AiGatewayOptions {
    pub run_token_ttl: StdDuration,
}

impl Default for AiGatewayOptions {
    fn default() -> Self {
        Self {
            run_token_ttl: StdDuration::from_secs(DEFAULT_RUN_TOKEN_TTL_SECONDS),
        }
    }
}

struct RunTokenEntry {
    registration_id: String,
    run_id: String,
    issued_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    revoked: bool,
}

#[derive(Default)]
struct DailyReservation {
    active_requests: u64,
    reserved_tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CircuitEntry {
    day: String,
    broken: bool,
}

struct AiGatewayInner {
    db: Arc<Database>,
    clock: Arc<dyn Clock>,
    transport: Arc<dyn HttpTransport>,
    protector: Arc<dyn SecretProtector>,
    options: AiGatewayOptions,
    run_tokens: Mutex<HashMap<String, RunTokenEntry>>,
    rpm_buckets: Mutex<HashMap<String, VecDeque<DateTime<Utc>>>>,
    control_rpm_buckets: Mutex<HashMap<String, VecDeque<DateTime<Utc>>>>,
    concurrency: Mutex<HashMap<String, usize>>,
    reservations: Mutex<HashMap<String, DailyReservation>>,
    notification_sink: Mutex<Option<Arc<dyn GatewayNotificationSink>>>,
}

#[derive(Clone)]
pub struct AiGateway {
    inner: Arc<AiGatewayInner>,
}

impl AiGateway {
    pub fn new(
        db: Arc<Database>,
        clock: Arc<dyn Clock>,
        transport: Arc<dyn HttpTransport>,
        protector: Arc<dyn SecretProtector>,
    ) -> Self {
        Self::with_options(db, clock, transport, protector, AiGatewayOptions::default())
    }

    pub fn with_options(
        db: Arc<Database>,
        clock: Arc<dyn Clock>,
        transport: Arc<dyn HttpTransport>,
        protector: Arc<dyn SecretProtector>,
        options: AiGatewayOptions,
    ) -> Self {
        Self {
            inner: Arc::new(AiGatewayInner {
                db,
                clock,
                transport,
                protector,
                options,
                run_tokens: Mutex::new(HashMap::new()),
                rpm_buckets: Mutex::new(HashMap::new()),
                control_rpm_buckets: Mutex::new(HashMap::new()),
                concurrency: Mutex::new(HashMap::new()),
                reservations: Mutex::new(HashMap::new()),
                notification_sink: Mutex::new(None),
            }),
        }
    }

    pub fn set_notification_sink(&self, sink: Arc<dyn GatewayNotificationSink>) {
        *self
            .inner
            .notification_sink
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(sink);
    }

    // -- Gateway settings --------------------------------------------------

    pub fn get_gateway_settings(&self) -> Result<GatewaySettings, AiGatewayError> {
        let rows = self.inner.db.read_json(
            "SELECT value_json FROM settings WHERE key = ?1",
            &[&GATEWAY_SETTINGS_KEY],
        )?;
        let Some(raw) = rows
            .first()
            .and_then(|row| row.get("value_json"))
            .and_then(Value::as_str)
        else {
            return Ok(GatewaySettings::default());
        };
        serde_json::from_str::<GatewaySettings>(raw).map_err(|error| {
            AiGatewayError::storage(format!("invalid gateway setting: {error}"))
        })
    }

    pub fn update_gateway_settings(
        &self,
        settings: GatewaySettings,
    ) -> Result<GatewaySettings, AiGatewayError> {
        settings.validate()?;
        let encoded = serde_json::to_string(&settings)
            .map_err(|error| AiGatewayError::storage(error.to_string()))?;
        self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO settings (key, value_json) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
                params![GATEWAY_SETTINGS_KEY, encoded],
            )?;
            Ok(())
        })?;
        Ok(settings)
    }

    pub fn get_gateway_status(&self) -> Result<GatewayStatus, AiGatewayError> {
        let settings = self.get_gateway_settings()?;
        let now = self.inner.clock.now();
        let (day, _, _) = local_day_info(now);
        let circuit = self.load_circuit_state()?;
        let mut principals: Vec<String> = circuit
            .into_iter()
            .filter(|(_, entry)| entry.day == day && entry.broken)
            .map(|(key, _)| key)
            .collect();
        principals.sort();
        Ok(GatewayStatus {
            listen_address: format!("127.0.0.1:{}", settings.port),
            settings,
            active_run_tokens: self.active_run_token_count(),
            circuit_broken: !principals.is_empty(),
            circuit_principals: principals,
            listening: false,
            bind_error: None,
        })
    }
}

// ---------------------------------------------------------------------------
// Tests (TDD): config CRUD, credentials, routes, tokens, quotas, audit.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
