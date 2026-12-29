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

/// Per-principal usage for the current local natural day (doc/04 §4.10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayPrincipalUsage {
    pub principal_id: String,
    pub principal_name: Option<String>,
    pub requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// `None` when unlimited or no quota policy is configured.
    pub daily_request_limit: Option<u64>,
    pub daily_token_limit: Option<u64>,
}

/// Today's forwarded request and token totals plus per-principal quota usage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayUsageSummary {
    pub date: String,
    pub total_requests: u64,
    pub error_requests: u64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub principals: Vec<GatewayPrincipalUsage>,
}

// ---------------------------------------------------------------------------
// Providers / routes / policies
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiProviderInput {
    pub name: String,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default)]
    pub clear_api_key: bool,
    #[serde(default = "default_provider_timeout")]
    pub timeout_seconds: u32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub models: Vec<String>,
}

impl AiProviderInput {
    pub fn new(name: impl Into<String>, base_url: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            base_url: base_url.into(),
            api_key: None,
            clear_api_key: false,
            timeout_seconds: DEFAULT_PROVIDER_TIMEOUT_SECONDS,
            enabled: true,
            models: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiProviderView {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub timeout_seconds: u32,
    pub enabled: bool,
    pub models: Vec<String>,
    pub has_api_key: bool,
    pub credentials_redacted: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderTestResult {
    pub ok: bool,
    pub status_code: Option<u16>,
    pub latency_ms: u64,
    pub error_summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelTarget {
    pub provider_id: String,
    pub model: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRouteInput {
    pub alias: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub targets: Vec<ModelTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelRouteView {
    pub id: String,
    pub alias: String,
    pub enabled: bool,
    pub targets: Vec<ModelTarget>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptAiPolicy {
    pub registration_id: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default)]
    pub allowed_models: Vec<String>,
    #[serde(default = "default_max_concurrent")]
    pub max_concurrent_streams: u32,
    #[serde(default = "no_u32")]
    pub rpm_limit: u32,
    #[serde(default = "no_u64")]
    pub daily_request_limit: u64,
    #[serde(default = "no_u64")]
    pub daily_token_limit: u64,
    #[serde(default = "default_max_tokens")]
    pub max_tokens_per_request: u32,
    #[serde(default)]
    pub updated_at: String,
}

impl ScriptAiPolicy {
    pub fn disabled(registration_id: impl Into<String>) -> Self {
        Self {
            registration_id: registration_id.into(),
            enabled: false,
            default_model: None,
            allowed_models: Vec::new(),
            max_concurrent_streams: DEFAULT_MAX_CONCURRENT_STREAMS,
            rpm_limit: 0,
            daily_request_limit: 0,
            daily_token_limit: 0,
            max_tokens_per_request: DEFAULT_MAX_TOKENS_PER_REQUEST,
            updated_at: String::new(),
        }
    }
}

struct QuotaConfig {
    default_model: Option<String>,
    allowed_models: Vec<String>,
    max_concurrent_streams: u32,
    rpm_limit: u32,
    daily_request_limit: u64,
    daily_token_limit: u64,
    max_tokens_per_request: u32,
}

#[allow(clippy::too_many_arguments)]
fn normalize_quota_config(
    enabled: bool,
    require_models_when_enabled: bool,
    default_model: Option<String>,
    allowed_models: Vec<String>,
    max_concurrent_streams: u32,
    rpm_limit: u32,
    daily_request_limit: u64,
    daily_token_limit: u64,
    max_tokens_per_request: u32,
) -> Result<QuotaConfig, AiGatewayError> {
    let mut models: Vec<String> = Vec::new();
    for raw in allowed_models {
        let model = raw.trim();
        if !is_valid_alias(model) {
            return Err(AiGatewayError::validation(format!(
                "allowedModels entry `{model}` must match ^[a-z][a-z0-9._-]{{0,63}}$"
            )));
        }
        if !models.iter().any(|existing| existing == model) {
            models.push(model.to_string());
        }
    }
    let default_model = match default_model {
        Some(raw) => {
            let trimmed = raw.trim();
            if !is_valid_alias(trimmed) {
                return Err(AiGatewayError::validation(format!(
                    "defaultModel `{trimmed}` must match ^[a-z][a-z0-9._-]{{0,63}}$"
                )));
            }
            if !models.iter().any(|existing| existing == trimmed) {
                return Err(AiGatewayError::validation(
                    "defaultModel must be part of allowedModels",
                ));
            }
            Some(trimmed.to_string())
        }
        None => None,
    };
    if enabled && require_models_when_enabled && models.is_empty() {
        return Err(AiGatewayError::validation(
            "an enabled policy requires at least one allowed model",
        ));
    }
    if !(1..=64).contains(&max_concurrent_streams) {
        return Err(AiGatewayError::validation(
            "maxConcurrentStreams must be within 1..=64",
        ));
    }
    if rpm_limit > 1_000_000 {
        return Err(AiGatewayError::validation(
            "rpmLimit must be within 0..=1000000",
        ));
    }
    if daily_request_limit > i64::MAX as u64 {
        return Err(AiGatewayError::validation(
            "dailyRequestLimit is too large",
        ));
    }
    if daily_token_limit > i64::MAX as u64 {
        return Err(AiGatewayError::validation("dailyTokenLimit is too large"));
    }
    if !(1..=1_000_000).contains(&max_tokens_per_request) {
        return Err(AiGatewayError::validation(
            "maxTokensPerRequest must be within 1..=1000000",
        ));
    }
    Ok(QuotaConfig {
        default_model,
        allowed_models: models,
        max_concurrent_streams,
        rpm_limit,
        daily_request_limit,
        daily_token_limit,
        max_tokens_per_request,
    })
}

// ---------------------------------------------------------------------------
// External callers / permissions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalType {
    ExternalCaller,
    Plugin,
}

impl PrincipalType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExternalCaller => "external_caller",
            Self::Plugin => "plugin",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "external_caller" => Some(Self::ExternalCaller),
            "plugin" => Some(Self::Plugin),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GatewayCapability {
    Read,
    Trigger,
    Stop,
}

impl GatewayCapability {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Trigger => "trigger",
            Self::Stop => "stop",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCallerInput {
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_control_rpm")]
    pub control_rpm_limit: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default)]
    pub allowed_models: Vec<String>,
    #[serde(default = "default_max_concurrent")]
    pub max_concurrent_streams: u32,
    #[serde(default = "no_u32")]
    pub rpm_limit: u32,
    #[serde(default = "no_u64")]
    pub daily_request_limit: u64,
    #[serde(default = "no_u64")]
    pub daily_token_limit: u64,
    #[serde(default = "default_max_tokens")]
    pub max_tokens_per_request: u32,
}

impl ExternalCallerInput {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            enabled: true,
            control_rpm_limit: DEFAULT_CONTROL_RPM_LIMIT,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCallerView {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub control_rpm_limit: u32,
    pub token_prefix: String,
    pub has_token: bool,
    pub default_model: Option<String>,
    pub allowed_models: Vec<String>,
    pub max_concurrent_streams: u32,
    pub rpm_limit: u32,
    pub daily_request_limit: u64,
    pub daily_token_limit: u64,
    pub max_tokens_per_request: u32,
    pub last_active_at: Option<String>,
    pub credentials_redacted: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedExternalCaller {
    pub caller: ExternalCallerView,
    /// Plaintext bearer token shown exactly once; never persisted or logged.
    pub token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallerScriptPermissionInput {
    pub principal_type: PrincipalType,
    pub principal_id: String,
    pub registration_id: String,
    #[serde(default)]
    pub read: bool,
    #[serde(default)]
    pub trigger: bool,
    #[serde(default)]
    pub stop: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CallerScriptPermission {
    pub principal_type: PrincipalType,
    pub principal_id: String,
    pub registration_id: String,
    pub read: bool,
    pub trigger: bool,
    pub stop: bool,
    pub updated_at: String,
}

// ---------------------------------------------------------------------------
// Audit ledger
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GatewayEntryType {
    AiProxy,
    HttpApi,
    Mcp,
    PluginBridge,
}

impl GatewayEntryType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AiProxy => "ai_proxy",
            Self::HttpApi => "http_api",
            Self::Mcp => "mcp",
            Self::PluginBridge => "plugin_bridge",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "ai_proxy" => Some(Self::AiProxy),
            "http_api" => Some(Self::HttpApi),
            "mcp" => Some(Self::Mcp),
            "plugin_bridge" => Some(Self::PluginBridge),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditPrincipalType {
    RunScopedScript,
    ExternalCaller,
    Plugin,
    System,
}

impl AuditPrincipalType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RunScopedScript => "run_scoped_script",
            Self::ExternalCaller => "external_caller",
            Self::Plugin => "plugin",
            Self::System => "system",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "run_scoped_script" => Some(Self::RunScopedScript),
            "external_caller" => Some(Self::ExternalCaller),
            "plugin" => Some(Self::Plugin),
            "system" => Some(Self::System),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayAuditQuery {
    #[serde(default)]
    pub principal_id: Option<String>,
    #[serde(default)]
    pub entry_type: Option<GatewayEntryType>,
    #[serde(default)]
    pub only_errors: Option<bool>,
    #[serde(default)]
    pub before_id: Option<i64>,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayAuditRecord {
    pub id: i64,
    pub created_at: String,
    pub principal_type: AuditPrincipalType,
    pub principal_id: String,
    pub entry_type: GatewayEntryType,
    pub action: String,
    pub target_model: Option<String>,
    pub target_registration_id: Option<String>,
    pub upstream_provider: Option<String>,
    pub upstream_model: Option<String>,
    pub duration_ms: Option<u64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub status_code: u16,
    pub error_code: Option<String>,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunToken {
    pub token: String,
    pub token_hash: String,
    pub registration_id: String,
    pub run_id: String,
    pub issued_at: String,
    pub expires_at: String,
}

#[derive(Clone)]
pub struct PreparedRunGateway {
    pub context: AiGatewayContext,
    pub token: RunToken,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyResponse {
    pub status_code: u16,
    pub body: String,
    pub content_type: String,
    pub upstream_provider: Option<String>,
    pub upstream_model: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub streamed: bool,
    pub error_code: Option<String>,
    pub audit_id: Option<i64>,
}

impl ProxyResponse {
    pub fn json_body(&self) -> Option<Value> {
        serde_json::from_str(&self.body).ok()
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

// ---------------------------------------------------------------------------
// Stored rows
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct StoredProvider {
    id: String,
    name: String,
    base_url: String,
    api_key_ciphertext: Option<Vec<u8>>,
    timeout_seconds: u32,
    enabled: bool,
    models: Vec<String>,
    created_at: String,
    updated_at: String,
}

impl StoredProvider {
    fn has_api_key(&self) -> bool {
        self.api_key_ciphertext.is_some()
    }

    fn view(&self) -> AiProviderView {
        AiProviderView {
            id: self.id.clone(),
            name: self.name.clone(),
            base_url: self.base_url.clone(),
            timeout_seconds: self.timeout_seconds,
            enabled: self.enabled,
            models: self.models.clone(),
            has_api_key: self.has_api_key(),
            credentials_redacted: true,
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
        }
    }

    fn decrypt_api_key(
        &self,
        protector: &dyn SecretProtector,
    ) -> Result<Option<String>, AiGatewayError> {
        let Some(ciphertext) = &self.api_key_ciphertext else {
            return Ok(None);
        };
        let mut plaintext = protector.unprotect(ciphertext).map_err(|error| {
            AiGatewayError::credential_unavailable(format!(
                "provider API key unavailable: {error}"
            ))
        })?;
        let result = String::from_utf8(plaintext.clone()).map_err(|_| {
            AiGatewayError::credential_unavailable("provider API key is not valid UTF-8")
        });
        plaintext.zeroize();
        result.map(Some)
    }
}

#[derive(Debug, Clone)]
struct StoredRoute {
    id: String,
    alias: String,
    enabled: bool,
    targets: Vec<ModelTarget>,
    created_at: String,
    updated_at: String,
}

impl StoredRoute {
    fn view(&self) -> ModelRouteView {
        ModelRouteView {
            id: self.id.clone(),
            alias: self.alias.clone(),
            enabled: self.enabled,
            targets: self.targets.clone(),
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
        }
    }
}

#[derive(Debug, Clone)]
struct StoredCaller {
    id: String,
    name: String,
    enabled: bool,
    token_hash: Option<String>,
    token_prefix: String,
    control_rpm_limit: u32,
    default_model: Option<String>,
    allowed_models: Vec<String>,
    max_concurrent_streams: u32,
    rpm_limit: u32,
    daily_request_limit: u64,
    daily_token_limit: u64,
    max_tokens_per_request: u32,
    last_active_at: Option<String>,
    created_at: String,
    updated_at: String,
}

impl StoredCaller {
    fn view(&self) -> ExternalCallerView {
        ExternalCallerView {
            id: self.id.clone(),
            name: self.name.clone(),
            enabled: self.enabled,
            control_rpm_limit: self.control_rpm_limit,
            token_prefix: self.token_prefix.clone(),
            has_token: self.token_hash.is_some(),
            default_model: self.default_model.clone(),
            allowed_models: self.allowed_models.clone(),
            max_concurrent_streams: self.max_concurrent_streams,
            rpm_limit: self.rpm_limit,
            daily_request_limit: self.daily_request_limit,
            daily_token_limit: self.daily_token_limit,
            max_tokens_per_request: self.max_tokens_per_request,
            last_active_at: self.last_active_at.clone(),
            credentials_redacted: true,
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
        }
    }
}

fn provider_from_row(row: &ReadRow) -> Result<StoredProvider, AiGatewayError> {
    let key_hex = row_text(row, "api_key_hex");
    let api_key_ciphertext = if key_hex.is_empty() {
        None
    } else {
        Some(decode_hex(&key_hex)?)
    };
    let models_value: Value =
        serde_json::from_str(&row_text(row, "models_json")).unwrap_or_else(|_| json!([]));
    let models = models_value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    Ok(StoredProvider {
        id: row_text(row, "id"),
        name: row_text(row, "name"),
        base_url: row_text(row, "base_url"),
        api_key_ciphertext,
        timeout_seconds: row_i64(row, "timeout_seconds").max(1) as u32,
        enabled: row_flag(row, "enabled"),
        models,
        created_at: row_text(row, "created_at"),
        updated_at: row_text(row, "updated_at"),
    })
}

const PROVIDER_SELECT: &str = "SELECT id, name, base_url, \
    COALESCE(hex(api_key_ciphertext), '') AS api_key_hex, timeout_seconds, enabled, \
    models_json, created_at, updated_at FROM ai_providers";

fn load_providers(db: &Database) -> Result<Vec<StoredProvider>, AiGatewayError> {
    let sql = format!("{PROVIDER_SELECT} ORDER BY created_at, id");
    let rows = db.read_json(&sql, &[])?;
    rows.iter().map(provider_from_row).collect()
}

fn load_provider(db: &Database, id: &str) -> Result<Option<StoredProvider>, AiGatewayError> {
    let sql = format!("{PROVIDER_SELECT} WHERE id = ?1");
    let rows = db.read_json(&sql, &[&id])?;
    match rows.first() {
        Some(row) => provider_from_row(row).map(Some),
        None => Ok(None),
    }
}

fn route_from_row(row: &ReadRow) -> Result<StoredRoute, AiGatewayError> {
    let targets_value: Value =
        serde_json::from_str(&row_text(row, "targets_json")).unwrap_or_else(|_| json!([]));
    let targets: Vec<ModelTarget> = serde_json::from_value(targets_value).map_err(|error| {
        AiGatewayError::storage(format!("invalid model route targets: {error}"))
    })?;
    Ok(StoredRoute {
        id: row_text(row, "id"),
        alias: row_text(row, "alias"),
        enabled: row_flag(row, "enabled"),
        targets,
        created_at: row_text(row, "created_at"),
        updated_at: row_text(row, "updated_at"),
    })
}

const ROUTE_SELECT: &str = "SELECT id, alias, targets_json, enabled, created_at, updated_at \
    FROM ai_model_routes";

fn load_routes(db: &Database) -> Result<Vec<StoredRoute>, AiGatewayError> {
    let sql = format!("{ROUTE_SELECT} ORDER BY created_at, id");
    let rows = db.read_json(&sql, &[])?;
    rows.iter().map(route_from_row).collect()
}

fn load_route(db: &Database, id: &str) -> Result<Option<StoredRoute>, AiGatewayError> {
    let sql = format!("{ROUTE_SELECT} WHERE id = ?1");
    let rows = db.read_json(&sql, &[&id])?;
    match rows.first() {
        Some(row) => route_from_row(row).map(Some),
        None => Ok(None),
    }
}

fn load_route_by_alias(db: &Database, alias: &str) -> Result<Option<StoredRoute>, AiGatewayError> {
    let sql = format!("{ROUTE_SELECT} WHERE alias = ?1");
    let rows = db.read_json(&sql, &[&alias])?;
    match rows.first() {
        Some(row) => route_from_row(row).map(Some),
        None => Ok(None),
    }
}

fn caller_from_row(row: &ReadRow) -> Result<StoredCaller, AiGatewayError> {
    let models_value: Value =
        serde_json::from_str(&row_text(row, "allowed_models_json")).unwrap_or_else(|_| json!([]));
    let allowed_models = models_value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let token_hash = row_opt_text(row, "token_hash").filter(|value| !value.is_empty());
    Ok(StoredCaller {
        id: row_text(row, "id"),
        name: row_text(row, "name"),
        enabled: row_flag(row, "enabled"),
        token_hash,
        token_prefix: row_text(row, "token_prefix"),
        control_rpm_limit: row_i64(row, "control_rpm_limit").max(1) as u32,
        default_model: row_opt_text(row, "default_model"),
        allowed_models,
        max_concurrent_streams: row_i64(row, "max_concurrent_streams").max(1) as u32,
        rpm_limit: row_i64(row, "rpm_limit").max(0) as u32,
        daily_request_limit: row_i64(row, "daily_request_limit").max(0) as u64,
        daily_token_limit: row_i64(row, "daily_token_limit").max(0) as u64,
        max_tokens_per_request: row_i64(row, "max_tokens_per_request").max(1) as u32,
        last_active_at: row_opt_text(row, "last_active_at"),
        created_at: row_text(row, "created_at"),
        updated_at: row_text(row, "updated_at"),
    })
}

const CALLER_SELECT: &str = "SELECT id, name, enabled, COALESCE(token_hash, '') AS token_hash, \
    token_prefix, control_rpm_limit, default_model, allowed_models_json, \
    max_concurrent_streams, rpm_limit, daily_request_limit, daily_token_limit, \
    max_tokens_per_request, last_active_at, created_at, updated_at FROM external_callers";

fn load_callers(db: &Database) -> Result<Vec<StoredCaller>, AiGatewayError> {
    let sql = format!("{CALLER_SELECT} ORDER BY created_at, id");
    let rows = db.read_json(&sql, &[])?;
    rows.iter().map(caller_from_row).collect()
}

fn load_caller(db: &Database, id: &str) -> Result<Option<StoredCaller>, AiGatewayError> {
    let sql = format!("{CALLER_SELECT} WHERE id = ?1");
    let rows = db.read_json(&sql, &[&id])?;
    match rows.first() {
        Some(row) => caller_from_row(row).map(Some),
        None => Ok(None),
    }
}

fn load_caller_by_token_hash(
    db: &Database,
    token_hash: &str,
) -> Result<Option<StoredCaller>, AiGatewayError> {
    let sql = format!("{CALLER_SELECT} WHERE token_hash = ?1");
    let rows = db.read_json(&sql, &[&token_hash])?;
    match rows.first() {
        Some(row) => caller_from_row(row).map(Some),
        None => Ok(None),
    }
}

fn policy_from_row(row: &ReadRow) -> Result<ScriptAiPolicy, AiGatewayError> {
    let models_value: Value =
        serde_json::from_str(&row_text(row, "allowed_models_json")).unwrap_or_else(|_| json!([]));
    let allowed_models = models_value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    Ok(ScriptAiPolicy {
        registration_id: row_text(row, "registration_id"),
        enabled: row_flag(row, "enabled"),
        default_model: row_opt_text(row, "default_model"),
        allowed_models,
        max_concurrent_streams: row_i64(row, "max_concurrent_streams").max(1) as u32,
        rpm_limit: row_i64(row, "rpm_limit").max(0) as u32,
        daily_request_limit: row_i64(row, "daily_request_limit").max(0) as u64,
        daily_token_limit: row_i64(row, "daily_token_limit").max(0) as u64,
        max_tokens_per_request: row_i64(row, "max_tokens_per_request").max(1) as u32,
        updated_at: row_text(row, "updated_at"),
    })
}

fn load_policy(
    db: &Database,
    registration_id: &str,
) -> Result<Option<ScriptAiPolicy>, AiGatewayError> {
    let rows = db.read_json(
        "SELECT registration_id, enabled, default_model, allowed_models_json,
                max_concurrent_streams, rpm_limit, daily_request_limit,
                daily_token_limit, max_tokens_per_request, updated_at
         FROM script_ai_policies WHERE registration_id = ?1",
        &[&registration_id],
    )?;
    match rows.first() {
        Some(row) => policy_from_row(row).map(Some),
        None => Ok(None),
    }
}

fn permission_from_row(row: &ReadRow) -> Result<CallerScriptPermission, AiGatewayError> {
    let principal_raw = row_text(row, "principal_type");
    let principal_type = PrincipalType::parse(&principal_raw).ok_or_else(|| {
        AiGatewayError::storage(format!("invalid principal_type `{principal_raw}`"))
    })?;
    Ok(CallerScriptPermission {
        principal_type,
        principal_id: row_text(row, "principal_id"),
        registration_id: row_text(row, "registration_id"),
        read: row_flag(row, "can_read"),
        trigger: row_flag(row, "can_trigger"),
        stop: row_flag(row, "can_stop"),
        updated_at: row_text(row, "updated_at"),
    })
}

fn audit_from_row(row: &ReadRow) -> Result<GatewayAuditRecord, AiGatewayError> {
    let principal_raw = row_text(row, "principal_type");
    let principal_type = AuditPrincipalType::parse(&principal_raw).ok_or_else(|| {
        AiGatewayError::storage(format!("invalid audit principal_type `{principal_raw}`"))
    })?;
    let entry_raw = row_text(row, "entry_type");
    let entry_type = GatewayEntryType::parse(&entry_raw).ok_or_else(|| {
        AiGatewayError::storage(format!("invalid audit entry_type `{entry_raw}`"))
    })?;
    let opt_u64 = |key: &str| -> Option<u64> {
        row.get(key)
            .and_then(Value::as_i64)
            .filter(|value| *value >= 0)
            .map(|value| value as u64)
    };
    Ok(GatewayAuditRecord {
        id: row_i64(row, "id"),
        created_at: row_text(row, "created_at"),
        principal_type,
        principal_id: row_text(row, "principal_id"),
        entry_type,
        action: row_text(row, "action"),
        target_model: row_opt_text(row, "target_model"),
        target_registration_id: row_opt_text(row, "target_registration_id"),
        upstream_provider: row_opt_text(row, "upstream_provider"),
        upstream_model: row_opt_text(row, "upstream_model"),
        duration_ms: opt_u64("duration_ms"),
        input_tokens: opt_u64("input_tokens"),
        output_tokens: opt_u64("output_tokens"),
        status_code: row_i64(row, "status_code").clamp(100, 599) as u16,
        error_code: row_opt_text(row, "error_code"),
    })
}

// ---------------------------------------------------------------------------
// Audit insert helper
// ---------------------------------------------------------------------------

struct AuditInsert<'a> {
    principal_type: AuditPrincipalType,
    principal_id: &'a str,
    entry_type: GatewayEntryType,
    action: &'a str,
    target_model: Option<&'a str>,
    target_registration_id: Option<&'a str>,
    upstream_provider: Option<&'a str>,
    upstream_model: Option<&'a str>,
    duration_ms: Option<u64>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    status_code: u16,
    error_code: Option<&'a str>,
    created_at: &'a str,
}

fn insert_audit(db: &Database, insert: &AuditInsert<'_>) -> Result<i64, AiGatewayError> {
    let model = insert.target_model.map(|text| sanitize_text(text, 64));
    let registration = insert
        .target_registration_id
        .map(|text| sanitize_text(text, 128));
    let provider = insert.upstream_provider.map(|text| sanitize_text(text, 100));
    let upstream_model = insert.upstream_model.map(|text| sanitize_text(text, 200));
    let action = sanitize_text(insert.action, 100);
    let action = if action.is_empty() {
        "unknown".to_string()
    } else {
        action
    };
    let principal_id = sanitize_text(insert.principal_id, 128);
    let error_code = insert.error_code.map(|text| sanitize_text(text, 100));
    let id = db.with_write_txn(|tx| {
        tx.execute(
            "INSERT INTO gateway_audit_ledger
                 (created_at, principal_type, principal_id, entry_type, action,
                  target_model, target_registration_id, upstream_provider,
                  upstream_model, duration_ms, input_tokens, output_tokens,
                  status_code, error_code)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                insert.created_at,
                insert.principal_type.as_str(),
                principal_id,
                insert.entry_type.as_str(),
                action,
                model,
                registration,
                provider,
                upstream_model,
                insert.duration_ms.map(|value| value as i64),
                insert.input_tokens.map(|value| value as i64),
                insert.output_tokens.map(|value| value as i64),
                insert.status_code as i64,
                error_code,
            ],
        )?;
        Ok(tx.last_insert_rowid())
    })?;
    Ok(id)
}

// ---------------------------------------------------------------------------
// Proxy request helpers
// ---------------------------------------------------------------------------

const ACTION_CHAT_COMPLETIONS: &str = "chat.completions";
const ACTION_MODELS_LIST: &str = "models.list";

struct ProxyExecution {
    status_code: u16,
    body: String,
    content_type: String,
    upstream_provider: Option<String>,
    upstream_model: Option<String>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    error_code: Option<String>,
    forwarded: bool,
}

fn error_json_body(code: &str, message: &str) -> String {
    json!({
        "error": {
            "message": message,
            "type": "gateway_error",
            "code": code,
        }
    })
    .to_string()
}

fn error_response(
    status_code: u16,
    code: &str,
    message: &str,
    audit_id: Option<i64>,
) -> ProxyResponse {
    ProxyResponse {
        status_code,
        body: error_json_body(code, message),
        content_type: "application/json".to_string(),
        upstream_provider: None,
        upstream_model: None,
        input_tokens: None,
        output_tokens: None,
        streamed: false,
        error_code: Some(code.to_string()),
        audit_id,
    }
}

fn estimate_text_tokens(text: &str) -> u64 {
    let chars = text.chars().count() as u64;
    chars.div_ceil(4)
}

fn estimate_input_tokens(messages: &Value) -> u64 {
    let mut total = 2u64;
    if let Some(items) = messages.as_array() {
        for message in items {
            total += 4;
            match message {
                Value::Object(map) => {
                    for key in ["content", "name", "tool_calls"] {
                        if let Some(value) = map.get(key) {
                            total += estimate_value_text(value);
                        }
                    }
                }
                other => total += estimate_value_text(other),
            }
        }
    }
    total
}

fn estimate_value_text(value: &Value) -> u64 {
    match value {
        Value::String(text) => estimate_text_tokens(text),
        Value::Array(items) => items.iter().map(estimate_value_text).sum(),
        Value::Object(map) => map
            .iter()
            .filter(|(key, _)| !matches!(key.as_str(), "type" | "role" | "image_url"))
            .map(|(_, nested)| estimate_value_text(nested))
            .sum(),
        _ => 0,
    }
}

fn has_valid_sse_chunk(body: &str) -> bool {
    body.lines().any(|line| {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix("data:") {
            let payload = rest.trim();
            !payload.is_empty() && payload != "[DONE]"
        } else {
            false
        }
    })
}

fn usage_from_value(value: &Value) -> Option<(u64, u64)> {
    let usage = value.get("usage")?;
    if !usage.is_object() {
        return None;
    }
    let input = usage
        .get("prompt_tokens")
        .or_else(|| usage.get("input_tokens"))
        .and_then(Value::as_u64);
    let output = usage
        .get("completion_tokens")
        .or_else(|| usage.get("output_tokens"))
        .and_then(Value::as_u64);
    if input.is_none() && output.is_none() {
        let total = usage.get("total_tokens").and_then(Value::as_u64)?;
        return Some((0, total));
    }
    Some((input.unwrap_or(0), output.unwrap_or(0)))
}

fn usage_from_stream_body(body: &str) -> Option<(u64, u64)> {
    let mut found = None;
    for line in body.lines() {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix("data:") else {
            continue;
        };
        let payload = rest.trim();
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<Value>(payload) {
            if let Some(usage) = usage_from_value(&value) {
                found = Some(usage);
            }
        }
    }
    found
}

fn usage_from_body(body: &str, streamed: bool) -> Option<(u64, u64)> {
    if streamed {
        usage_from_stream_body(body)
    } else {
        serde_json::from_str::<Value>(body)
            .ok()
            .and_then(|value| usage_from_value(&value))
    }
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

fn allow_sliding(
    buckets: &Mutex<HashMap<String, VecDeque<DateTime<Utc>>>>,
    key: &str,
    now: DateTime<Utc>,
    limit: usize,
) -> bool {
    let mut buckets = buckets
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let queue = buckets.entry(key.to_string()).or_default();
    while queue
        .front()
        .is_some_and(|stamp| now.signed_duration_since(*stamp) >= ChronoDuration::seconds(60))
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

fn clear_sliding_key(buckets: &Mutex<HashMap<String, VecDeque<DateTime<Utc>>>>, key: &str) {
    let mut buckets = buckets
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    buckets.remove(key);
}

// ---------------------------------------------------------------------------
// AiGateway
// ---------------------------------------------------------------------------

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

    // -- Provider CRUD -----------------------------------------------------

    pub fn list_ai_providers(&self) -> Result<Vec<AiProviderView>, AiGatewayError> {
        Ok(load_providers(&self.inner.db)?
            .iter()
            .map(StoredProvider::view)
            .collect())
    }

    pub fn get_ai_provider(&self, provider_id: &str) -> Result<AiProviderView, AiGatewayError> {
        let provider = load_provider(&self.inner.db, provider_id)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("AI provider `{provider_id}` not found"))
        })?;
        Ok(provider.view())
    }

    pub fn create_ai_provider(
        &self,
        input: AiProviderInput,
    ) -> Result<AiProviderView, AiGatewayError> {
        let normalized = validate_provider_input(input)?;
        let now = format_ts(self.inner.clock.now());
        let ciphertext = match normalized.api_key.as_deref() {
            Some(key) if !normalized.clear_api_key => {
                Some(protect_provider_key(self.inner.protector.as_ref(), key)?)
            }
            _ => None,
        };
        let provider = StoredProvider {
            id: Uuid::new_v4().to_string(),
            name: normalized.name,
            base_url: normalized.base_url,
            api_key_ciphertext: ciphertext,
            timeout_seconds: normalized.timeout_seconds,
            enabled: normalized.enabled,
            models: normalized.models,
            created_at: now.clone(),
            updated_at: now,
        };
        self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO ai_providers
                     (id, name, base_url, api_key_ciphertext, timeout_seconds,
                      enabled, models_json, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    provider.id,
                    provider.name,
                    provider.base_url,
                    provider.api_key_ciphertext.as_deref(),
                    provider.timeout_seconds as i64,
                    provider.enabled as i64,
                    serde_json::to_string(&provider.models).unwrap_or_else(|_| "[]".into()),
                    provider.created_at,
                    provider.updated_at,
                ],
            )?;
            Ok(())
        })?;
        Ok(provider.view())
    }

    pub fn update_ai_provider(
        &self,
        provider_id: &str,
        input: AiProviderInput,
    ) -> Result<AiProviderView, AiGatewayError> {
        let existing = load_provider(&self.inner.db, provider_id)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("AI provider `{provider_id}` not found"))
        })?;
        let normalized = validate_provider_input(input)?;
        if normalized.clear_api_key && normalized.api_key.is_some() {
            return Err(AiGatewayError::validation(
                "clearApiKey and apiKey cannot both be supplied",
            ));
        }
        let ciphertext = if normalized.clear_api_key {
            None
        } else if let Some(key) = normalized.api_key.as_deref() {
            Some(protect_provider_key(self.inner.protector.as_ref(), key)?)
        } else {
            existing.api_key_ciphertext.clone()
        };
        let updated = StoredProvider {
            id: existing.id,
            name: normalized.name,
            base_url: normalized.base_url,
            api_key_ciphertext: ciphertext,
            timeout_seconds: normalized.timeout_seconds,
            enabled: normalized.enabled,
            models: normalized.models,
            created_at: existing.created_at,
            updated_at: format_ts(self.inner.clock.now()),
        };
        self.inner.db.with_write_txn(|tx| {
            let changed = tx.execute(
                "UPDATE ai_providers
                 SET name = ?2, base_url = ?3, api_key_ciphertext = ?4,
                     timeout_seconds = ?5, enabled = ?6, models_json = ?7,
                     updated_at = ?8
                 WHERE id = ?1",
                params![
                    updated.id,
                    updated.name,
                    updated.base_url,
                    updated.api_key_ciphertext.as_deref(),
                    updated.timeout_seconds as i64,
                    updated.enabled as i64,
                    serde_json::to_string(&updated.models).unwrap_or_else(|_| "[]".into()),
                    updated.updated_at,
                ],
            )?;
            if changed != 1 {
                return Err(DbError::Msg("AI provider not found".into()));
            }
            Ok(())
        })?;
        Ok(updated.view())
    }

    pub fn delete_ai_provider(&self, provider_id: &str) -> Result<(), AiGatewayError> {
        let existing = load_provider(&self.inner.db, provider_id)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("AI provider `{provider_id}` not found"))
        })?;
        for route in load_routes(&self.inner.db)? {
            if route
                .targets
                .iter()
                .any(|target| target.provider_id == existing.id)
            {
                return Err(AiGatewayError::conflict(
                    "AI provider is still referenced by a model route",
                )
                .with_detail("provider_in_use"));
            }
        }
        self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "DELETE FROM ai_providers WHERE id = ?1",
                params![provider_id],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    pub fn test_ai_provider(
        &self,
        provider_id: &str,
    ) -> Result<ProviderTestResult, AiGatewayError> {
        let provider = load_provider(&self.inner.db, provider_id)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("AI provider `{provider_id}` not found"))
        })?;
        let key = provider.decrypt_api_key(self.inner.protector.as_ref())?;
        validate_http_url(&provider.base_url, "baseUrl")?;
        let mut headers = vec![("Accept".to_string(), "application/json".to_string())];
        if let Some(key) = key.as_deref() {
            headers.push(("Authorization".to_string(), format!("Bearer {key}")));
        }
        let request = HttpRequest {
            method: "GET".to_string(),
            url: join_url(&provider.base_url, "/models"),
            headers,
            body: Vec::new(),
            timeout: StdDuration::from_secs(provider.timeout_seconds.max(1) as u64),
        };
        let started = Instant::now();
        let secret_refs: Vec<&str> = key.as_deref().into_iter().collect();
        match self.inner.transport.send(&request) {
            Ok(response) => {
                let latency_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
                if (200..300).contains(&response.status) {
                    Ok(ProviderTestResult {
                        ok: true,
                        status_code: Some(response.status),
                        latency_ms,
                        error_summary: None,
                    })
                } else {
                    Ok(ProviderTestResult {
                        ok: false,
                        status_code: Some(response.status),
                        latency_ms,
                        error_summary: Some(format!("HTTP {}", response.status)),
                    })
                }
            }
            Err(error) => Ok(ProviderTestResult {
                ok: false,
                status_code: None,
                latency_ms: started.elapsed().as_millis().min(u64::MAX as u128) as u64,
                error_summary: Some(sanitize_diagnostic(&error.to_string(), &secret_refs)),
            }),
        }
    }

    // -- Model routes ------------------------------------------------------

    pub fn list_ai_model_routes(&self) -> Result<Vec<ModelRouteView>, AiGatewayError> {
        Ok(load_routes(&self.inner.db)?
            .iter()
            .map(StoredRoute::view)
            .collect())
    }

    pub fn get_ai_model_route(&self, route_id: &str) -> Result<ModelRouteView, AiGatewayError> {
        let route = load_route(&self.inner.db, route_id)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("AI model route `{route_id}` not found"))
        })?;
        Ok(route.view())
    }

    pub fn create_ai_model_route(
        &self,
        input: ModelRouteInput,
    ) -> Result<ModelRouteView, AiGatewayError> {
        let normalized = self.validate_model_route(input, None)?;
        let now = format_ts(self.inner.clock.now());
        let route = StoredRoute {
            id: Uuid::new_v4().to_string(),
            alias: normalized.alias,
            enabled: normalized.enabled,
            targets: normalized.targets,
            created_at: now.clone(),
            updated_at: now,
        };
        self.inner
            .db
            .with_write_txn(|tx| insert_route_tx(tx, &route).map_err(|e| DbError::Msg(e.to_string())))?;
        Ok(route.view())
    }

    pub fn update_ai_model_route(
        &self,
        route_id: &str,
        input: ModelRouteInput,
    ) -> Result<ModelRouteView, AiGatewayError> {
        let existing = load_route(&self.inner.db, route_id)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("AI model route `{route_id}` not found"))
        })?;
        let normalized = self.validate_model_route(input, Some(&existing.id))?;
        let updated = StoredRoute {
            id: existing.id,
            alias: normalized.alias,
            enabled: normalized.enabled,
            targets: normalized.targets,
            created_at: existing.created_at,
            updated_at: format_ts(self.inner.clock.now()),
        };
        self.inner.db.with_write_txn(|tx| {
            let changed = tx.execute(
                "UPDATE ai_model_routes
                 SET alias = ?2, targets_json = ?3, enabled = ?4, updated_at = ?5
                 WHERE id = ?1",
                params![
                    updated.id,
                    updated.alias,
                    serde_json::to_string(&updated.targets).unwrap_or_else(|_| "[]".into()),
                    updated.enabled as i64,
                    updated.updated_at,
                ],
            )?;
            if changed != 1 {
                return Err(DbError::Msg("AI model route not found".into()));
            }
            Ok(())
        })?;
        Ok(updated.view())
    }

    pub fn delete_ai_model_route(&self, route_id: &str) -> Result<(), AiGatewayError> {
        let existing = load_route(&self.inner.db, route_id)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("AI model route `{route_id}` not found"))
        })?;
        self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "DELETE FROM ai_model_routes WHERE id = ?1",
                params![existing.id],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    fn validate_model_route(
        &self,
        input: ModelRouteInput,
        current_id: Option<&str>,
    ) -> Result<ModelRouteInput, AiGatewayError> {
        let alias = input.alias.trim().to_string();
        if !is_valid_alias(&alias) {
            return Err(AiGatewayError::validation(
                "model alias must match ^[a-z][a-z0-9._-]{0,63}$",
            ));
        }
        if let Some(existing) = load_route_by_alias(&self.inner.db, &alias)? {
            if current_id != Some(existing.id.as_str()) {
                return Err(AiGatewayError::conflict(format!(
                    "model alias `{alias}` already exists"
                ))
                .with_detail("alias_exists"));
            }
        }
        if input.targets.is_empty() {
            return Err(AiGatewayError::validation(
                "a model route needs at least one upstream target",
            ));
        }
        let mut targets = Vec::new();
        for raw in input.targets {
            let provider_id = raw.provider_id.trim().to_string();
            let model = raw.model.trim().to_string();
            if provider_id.is_empty() {
                return Err(AiGatewayError::validation(
                    "target providerId must not be empty",
                ));
            }
            if model.is_empty() || model.chars().count() > 200 {
                return Err(AiGatewayError::validation(
                    "target model must contain 1..=200 characters",
                ));
            }
            if load_provider(&self.inner.db, &provider_id)?.is_none() {
                return Err(AiGatewayError::validation(format!(
                    "target provider `{provider_id}` does not exist"
                )));
            }
            if targets
                .iter()
                .any(|existing: &ModelTarget| existing.provider_id == provider_id && existing.model == model)
            {
                return Err(AiGatewayError::validation(
                    "duplicate target provider/model in model route",
                ));
            }
            targets.push(ModelTarget { provider_id, model });
        }
        Ok(ModelRouteInput {
            alias,
            enabled: input.enabled,
            targets,
        })
    }

    pub fn resolve_model_route(&self, alias: &str) -> Result<ModelRouteView, AiGatewayError> {
        let route = load_route_by_alias(&self.inner.db, alias)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("logical model `{alias}` is not configured"))
        })?;
        if !route.enabled {
            return Err(AiGatewayError::not_found(format!(
                "logical model `{alias}` is disabled"
            )));
        }
        Ok(route.view())
    }

    // -- Script AI policies ------------------------------------------------

    pub fn get_script_ai_policy(
        &self,
        registration_id: &str,
    ) -> Result<Option<ScriptAiPolicy>, AiGatewayError> {
        load_policy(&self.inner.db, registration_id)
    }

    pub fn save_script_ai_policy(
        &self,
        policy: ScriptAiPolicy,
    ) -> Result<ScriptAiPolicy, AiGatewayError> {
        let registration_id = policy.registration_id.trim().to_string();
        let exists = self.inner.db.read_json(
            "SELECT id FROM registered_scripts WHERE id = ?1 AND removed_at IS NULL",
            &[&registration_id],
        )?;
        if exists.is_empty() {
            return Err(AiGatewayError::not_found(format!(
                "registration `{registration_id}` not found"
            )));
        }
        let quota = normalize_quota_config(
            policy.enabled,
            true,
            policy.default_model,
            policy.allowed_models,
            policy.max_concurrent_streams,
            policy.rpm_limit,
            policy.daily_request_limit,
            policy.daily_token_limit,
            policy.max_tokens_per_request,
        )?;
        let updated_at = format_ts(self.inner.clock.now());
        let saved = ScriptAiPolicy {
            registration_id: registration_id.clone(),
            enabled: policy.enabled,
            default_model: quota.default_model,
            allowed_models: quota.allowed_models,
            max_concurrent_streams: quota.max_concurrent_streams,
            rpm_limit: quota.rpm_limit,
            daily_request_limit: quota.daily_request_limit,
            daily_token_limit: quota.daily_token_limit,
            max_tokens_per_request: quota.max_tokens_per_request,
            updated_at: updated_at.clone(),
        };
        self.inner.db.with_write_txn(|tx| {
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
                    saved.registration_id,
                    saved.enabled as i64,
                    saved.default_model,
                    serde_json::to_string(&saved.allowed_models).unwrap_or_else(|_| "[]".into()),
                    saved.max_concurrent_streams as i64,
                    saved.rpm_limit as i64,
                    saved.daily_request_limit as i64,
                    saved.daily_token_limit as i64,
                    saved.max_tokens_per_request as i64,
                    updated_at,
                ],
            )?;
            Ok(())
        })?;
        self.refresh_circuit_recovery(
            &format!("registration:{registration_id}"),
            AuditPrincipalType::RunScopedScript,
            &registration_id,
            saved.daily_request_limit,
            saved.daily_token_limit,
        )?;
        Ok(saved)
    }

    pub fn delete_script_ai_policy(&self, registration_id: &str) -> Result<(), AiGatewayError> {
        self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "DELETE FROM script_ai_policies WHERE registration_id = ?1",
                params![registration_id],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    // -- External callers --------------------------------------------------

    pub fn list_external_callers(&self) -> Result<Vec<ExternalCallerView>, AiGatewayError> {
        Ok(load_callers(&self.inner.db)?
            .iter()
            .map(StoredCaller::view)
            .collect())
    }

    pub fn get_external_caller(&self, caller_id: &str) -> Result<ExternalCallerView, AiGatewayError> {
        let caller = load_caller(&self.inner.db, caller_id)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("external caller `{caller_id}` not found"))
        })?;
        Ok(caller.view())
    }

    pub fn create_external_caller(
        &self,
        input: ExternalCallerInput,
    ) -> Result<CreatedExternalCaller, AiGatewayError> {
        let normalized = validate_caller_input(input)?;
        let token = generate_token("pmx_")?;
        let token_hash = sha256_hex(&token);
        let token_prefix = token.chars().take(12).collect::<String>();
        let now = format_ts(self.inner.clock.now());
        let caller = StoredCaller {
            id: Uuid::new_v4().to_string(),
            name: normalized.name,
            enabled: normalized.enabled,
            token_hash: Some(token_hash),
            token_prefix,
            control_rpm_limit: normalized.control_rpm_limit,
            default_model: normalized.default_model,
            allowed_models: normalized.allowed_models,
            max_concurrent_streams: normalized.max_concurrent_streams,
            rpm_limit: normalized.rpm_limit,
            daily_request_limit: normalized.daily_request_limit,
            daily_token_limit: normalized.daily_token_limit,
            max_tokens_per_request: normalized.max_tokens_per_request,
            last_active_at: None,
            created_at: now.clone(),
            updated_at: now,
        };
        self.inner
            .db
            .with_write_txn(|tx| insert_caller_tx(tx, &caller).map_err(|e| DbError::Msg(e.to_string())))?;
        Ok(CreatedExternalCaller {
            caller: caller.view(),
            token,
        })
    }

    pub fn update_external_caller(
        &self,
        caller_id: &str,
        input: ExternalCallerInput,
    ) -> Result<ExternalCallerView, AiGatewayError> {
        let existing = load_caller(&self.inner.db, caller_id)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("external caller `{caller_id}` not found"))
        })?;
        let normalized = validate_caller_input(input)?;
        let updated = StoredCaller {
            id: existing.id,
            name: normalized.name,
            enabled: normalized.enabled,
            token_hash: existing.token_hash,
            token_prefix: existing.token_prefix,
            control_rpm_limit: normalized.control_rpm_limit,
            default_model: normalized.default_model,
            allowed_models: normalized.allowed_models,
            max_concurrent_streams: normalized.max_concurrent_streams,
            rpm_limit: normalized.rpm_limit,
            daily_request_limit: normalized.daily_request_limit,
            daily_token_limit: normalized.daily_token_limit,
            max_tokens_per_request: normalized.max_tokens_per_request,
            last_active_at: existing.last_active_at,
            created_at: existing.created_at,
            updated_at: format_ts(self.inner.clock.now()),
        };
        self.inner
            .db
            .with_write_txn(|tx| update_caller_tx(tx, &updated).map_err(|e| DbError::Msg(e.to_string())))?;
        self.refresh_circuit_recovery(
            &format!("caller:{caller_id}"),
            AuditPrincipalType::ExternalCaller,
            caller_id,
            updated.daily_request_limit,
            updated.daily_token_limit,
        )?;
        Ok(updated.view())
    }

    pub fn set_external_caller_enabled(
        &self,
        caller_id: &str,
        enabled: bool,
    ) -> Result<ExternalCallerView, AiGatewayError> {
        let existing = load_caller(&self.inner.db, caller_id)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("external caller `{caller_id}` not found"))
        })?;
        let updated_at = format_ts(self.inner.clock.now());
        self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE external_callers SET enabled = ?2, updated_at = ?3 WHERE id = ?1",
                params![caller_id, enabled as i64, updated_at],
            )?;
            Ok(())
        })?;
        let mut view = existing.view();
        view.enabled = enabled;
        view.updated_at = updated_at;
        Ok(view)
    }

    pub fn delete_external_caller(&self, caller_id: &str) -> Result<(), AiGatewayError> {
        load_caller(&self.inner.db, caller_id)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("external caller `{caller_id}` not found"))
        })?;
        self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "DELETE FROM caller_script_permissions
                 WHERE principal_type = 'external_caller' AND principal_id = ?1",
                params![caller_id],
            )?;
            tx.execute(
                "DELETE FROM external_callers WHERE id = ?1",
                params![caller_id],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    pub fn rotate_external_caller_token(
        &self,
        caller_id: &str,
    ) -> Result<CreatedExternalCaller, AiGatewayError> {
        let existing = load_caller(&self.inner.db, caller_id)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("external caller `{caller_id}` not found"))
        })?;
        let token = generate_token("pmx_")?;
        let token_hash = sha256_hex(&token);
        let token_prefix = token.chars().take(12).collect::<String>();
        let updated_at = format_ts(self.inner.clock.now());
        self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE external_callers
                 SET token_hash = ?2, token_prefix = ?3, updated_at = ?4
                 WHERE id = ?1",
                params![caller_id, token_hash, token_prefix, updated_at],
            )?;
            Ok(())
        })?;
        let mut view = existing.view();
        view.token_prefix = token_prefix;
        view.has_token = true;
        view.updated_at = updated_at;
        Ok(CreatedExternalCaller { caller: view, token })
    }

    pub fn revoke_external_caller_token(
        &self,
        caller_id: &str,
    ) -> Result<ExternalCallerView, AiGatewayError> {
        let existing = load_caller(&self.inner.db, caller_id)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("external caller `{caller_id}` not found"))
        })?;
        let updated_at = format_ts(self.inner.clock.now());
        self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE external_callers
                 SET token_hash = NULL, token_prefix = '', updated_at = ?2
                 WHERE id = ?1",
                params![caller_id, updated_at],
            )?;
            Ok(())
        })?;
        let mut view = existing.view();
        view.token_prefix = String::new();
        view.has_token = false;
        view.updated_at = updated_at;
        Ok(view)
    }

    // -- Caller script permissions ----------------------------------------

    pub fn list_caller_script_permissions(
        &self,
        principal_type: PrincipalType,
        principal_id: &str,
    ) -> Result<Vec<CallerScriptPermission>, AiGatewayError> {
        let rows = self.inner.db.read_json(
            "SELECT principal_type, principal_id, registration_id, can_read,
                    can_trigger, can_stop, updated_at
             FROM caller_script_permissions
             WHERE principal_type = ?1 AND principal_id = ?2
             ORDER BY registration_id",
            &[&principal_type.as_str(), &principal_id],
        )?;
        rows.iter().map(permission_from_row).collect()
    }

    pub fn set_caller_script_permission(
        &self,
        input: CallerScriptPermissionInput,
    ) -> Result<CallerScriptPermission, AiGatewayError> {
        let principal_id = input.principal_id.trim().to_string();
        let registration_id = input.registration_id.trim().to_string();
        match input.principal_type {
            PrincipalType::ExternalCaller => {
                if load_caller(&self.inner.db, &principal_id)?.is_none() {
                    return Err(AiGatewayError::not_found(format!(
                        "external caller `{principal_id}` not found"
                    )));
                }
            }
            PrincipalType::Plugin => {
                let rows = self.inner.db.read_json(
                    "SELECT id FROM registered_scripts
                     WHERE id = ?1 AND kind = 'plugin' AND removed_at IS NULL",
                    &[&principal_id],
                )?;
                if rows.is_empty() {
                    return Err(AiGatewayError::not_found(format!(
                        "plugin registration `{principal_id}` not found"
                    )));
                }
            }
        }
        let registration = self.inner.db.read_json(
            "SELECT id FROM registered_scripts WHERE id = ?1 AND removed_at IS NULL",
            &[&registration_id],
        )?;
        if registration.is_empty() {
            return Err(AiGatewayError::not_found(format!(
                "registration `{registration_id}` not found"
            )));
        }
        let updated_at = format_ts(self.inner.clock.now());
        self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO caller_script_permissions
                     (principal_type, principal_id, registration_id, can_read,
                      can_trigger, can_stop, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
                 ON CONFLICT(principal_type, principal_id, registration_id) DO UPDATE SET
                     can_read = excluded.can_read,
                     can_trigger = excluded.can_trigger,
                     can_stop = excluded.can_stop,
                     updated_at = excluded.updated_at",
                params![
                    input.principal_type.as_str(),
                    principal_id,
                    registration_id,
                    input.read as i64,
                    input.trigger as i64,
                    input.stop as i64,
                    updated_at,
                ],
            )?;
            Ok(())
        })?;
        Ok(CallerScriptPermission {
            principal_type: input.principal_type,
            principal_id,
            registration_id,
            read: input.read,
            trigger: input.trigger,
            stop: input.stop,
            updated_at,
        })
    }

    pub fn delete_caller_script_permission(
        &self,
        principal_type: PrincipalType,
        principal_id: &str,
        registration_id: &str,
    ) -> Result<(), AiGatewayError> {
        self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "DELETE FROM caller_script_permissions
                 WHERE principal_type = ?1 AND principal_id = ?2 AND registration_id = ?3",
                params![principal_type.as_str(), principal_id, registration_id],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    pub fn has_script_permission(
        &self,
        principal_type: PrincipalType,
        principal_id: &str,
        registration_id: &str,
        capability: GatewayCapability,
    ) -> Result<bool, AiGatewayError> {
        let rows = self.inner.db.read_json(
            "SELECT can_read, can_trigger, can_stop
             FROM caller_script_permissions
             WHERE principal_type = ?1 AND principal_id = ?2 AND registration_id = ?3",
            &[&principal_type.as_str(), &principal_id, &registration_id],
        )?;
        let Some(row) = rows.first() else {
            return Ok(false);
        };
        Ok(match capability {
            GatewayCapability::Read => row_flag(row, "can_read"),
            GatewayCapability::Trigger => row_flag(row, "can_trigger"),
            GatewayCapability::Stop => row_flag(row, "can_stop"),
        })
    }

    // -- Run-scoped tokens ------------------------------------------------

    pub fn issue_run_token(
        &self,
        registration_id: &str,
        run_id: &str,
    ) -> Result<RunToken, AiGatewayError> {
        let token = generate_token("pmai_")?;
        let token_hash = sha256_hex(&token);
        let issued_at = self.inner.clock.now();
        let ttl = ChronoDuration::from_std(self.inner.options.run_token_ttl)
            .unwrap_or_else(|_| ChronoDuration::seconds(DEFAULT_RUN_TOKEN_TTL_SECONDS as i64));
        let expires_at = issued_at + ttl;
        {
            let mut tokens = self
                .inner
                .run_tokens
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            // A re-issued run replaces previous live leases for the same run.
            for entry in tokens.values_mut() {
                if entry.run_id == run_id && entry.registration_id == registration_id {
                    entry.revoked = true;
                }
            }
            tokens.insert(
                token_hash.clone(),
                RunTokenEntry {
                    registration_id: registration_id.to_string(),
                    run_id: run_id.to_string(),
                    issued_at,
                    expires_at,
                    revoked: false,
                },
            );
        }
        Ok(RunToken {
            token,
            token_hash,
            registration_id: registration_id.to_string(),
            run_id: run_id.to_string(),
            issued_at: format_ts(issued_at),
            expires_at: format_ts(expires_at),
        })
    }

    pub fn revoke_run_token(&self, token: &str) -> bool {
        let hash = sha256_hex(token);
        let mut tokens = self
            .inner
            .run_tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match tokens.get_mut(&hash) {
            Some(entry) if !entry.revoked => {
                entry.revoked = true;
                true
            }
            _ => false,
        }
    }

    pub fn revoke_run(&self, run_id: &str) -> usize {
        let mut tokens = self
            .inner
            .run_tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut revoked = 0usize;
        for entry in tokens.values_mut() {
            if entry.run_id == run_id && !entry.revoked {
                entry.revoked = true;
                revoked += 1;
            }
        }
        revoked
    }

    pub fn revoke_registration(&self, registration_id: &str) -> usize {
        let mut tokens = self
            .inner
            .run_tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut revoked = 0usize;
        for entry in tokens.values_mut() {
            if entry.registration_id == registration_id && !entry.revoked {
                entry.revoked = true;
                revoked += 1;
            }
        }
        revoked
    }

    pub fn revoke_all_run_tokens(&self) -> usize {
        let mut tokens = self
            .inner
            .run_tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut revoked = 0usize;
        for entry in tokens.values_mut() {
            if !entry.revoked {
                entry.revoked = true;
                revoked += 1;
            }
        }
        revoked
    }

    pub fn active_run_token_count(&self) -> usize {
        let now = self.inner.clock.now();
        self.inner
            .run_tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .filter(|entry| !entry.revoked && entry.expires_at > now)
            .count()
    }

    /// Prepare the optional AI gateway context/env material for a managed
    /// process run. Only active gateway settings + an enabled ScriptAiPolicy
    /// grant any token; the token is bound to this run/registration and is
    /// revoked on process exit / application shutdown.
    pub fn prepare_run_gateway(
        &self,
        registration_id: &str,
        run_id: &str,
        manifest_allows_gateway: bool,
    ) -> Option<PreparedRunGateway> {
        if !manifest_allows_gateway {
            return None;
        }
        let settings = self.get_gateway_settings().ok()?;
        if !settings.enabled {
            return None;
        }
        let policy = self.get_script_ai_policy(registration_id).ok()??;
        if !policy.enabled || policy.allowed_models.is_empty() {
            return None;
        }
        let token = self.issue_run_token(registration_id, run_id).ok()?;
        let allowed_refs: Vec<&str> = policy.allowed_models.iter().map(String::as_str).collect();
        let base_url = format!("http://127.0.0.1:{}/v1", settings.port);
        let context = AiGatewayContext::new(
            base_url,
            policy.default_model.as_deref(),
            &allowed_refs,
            Some(&token.token),
        );
        Some(PreparedRunGateway { context, token })
    }

    // -- Authentication ----------------------------------------------------

    pub fn authenticate_bearer(
        &self,
        bearer_token: &str,
        entry: GatewayEntryType,
    ) -> Result<GatewayPrincipal, AiGatewayError> {
        let token = bearer_token.trim();
        if token.is_empty() {
            return Err(AiGatewayError::unauthorized("bearer token is missing")
                .with_detail("invalid_token"));
        }
        let hash = sha256_hex(token);
        {
            let tokens = self
                .inner
                .run_tokens
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(entry_record) = tokens.get(&hash) {
                if entry_record.revoked {
                    return Err(AiGatewayError::unauthorized("run-scoped token was revoked")
                        .with_detail("token_revoked"));
                }
                if entry_record.expires_at <= self.inner.clock.now() {
                    return Err(AiGatewayError::unauthorized("run-scoped token expired")
                        .with_detail("token_expired"));
                }
                if entry != GatewayEntryType::AiProxy {
                    return Err(AiGatewayError::forbidden(
                        "PM_AI_TOKEN is restricted to /v1/* model proxy endpoints",
                    )
                    .with_detail("token_scope_forbidden"));
                }
                return Ok(GatewayPrincipal::RunScoped {
                    registration_id: entry_record.registration_id.clone(),
                    run_id: entry_record.run_id.clone(),
                });
            }
        }
        let Some(caller) = load_caller_by_token_hash(&self.inner.db, &hash)? else {
            return Err(AiGatewayError::unauthorized("bearer token is not recognized")
                .with_detail("invalid_token"));
        };
        if !caller.enabled {
            return Err(AiGatewayError::unauthorized("external caller is disabled")
                .with_detail("caller_disabled"));
        }
        let now_ts = format_ts(self.inner.clock.now());
        let _ = self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE external_callers SET last_active_at = ?2 WHERE id = ?1",
                params![caller.id, now_ts],
            )?;
            Ok(())
        });
        Ok(GatewayPrincipal::ExternalCaller {
            caller_id: caller.id,
        })
    }

    /// Authenticate a control-plane request (HTTP API / MCP / plugin bridge).
    /// External caller control tokens share one `controlRpmLimit` bucket; a
    /// run-scoped `PM_AI_TOKEN` is rejected for these entry types.
    pub fn authorize_control_entry(
        &self,
        bearer_token: &str,
        entry: GatewayEntryType,
    ) -> Result<GatewayPrincipal, AiGatewayError> {
        let principal = self.authenticate_bearer(bearer_token, entry)?;
        if entry == GatewayEntryType::AiProxy {
            return Ok(principal);
        }
        if let GatewayPrincipal::ExternalCaller { caller_id } = &principal {
            let caller = load_caller(&self.inner.db, caller_id)?.ok_or_else(|| {
                AiGatewayError::unauthorized("external caller no longer exists")
                    .with_detail("invalid_token")
            })?;
            let now = self.inner.clock.now();
            let allowed = allow_sliding(
                &self.inner.control_rpm_buckets,
                caller_id,
                now,
                caller.control_rpm_limit as usize,
            );
            if !allowed {
                return Err(AiGatewayError::rate_limited(
                    "external caller control-plane rate limit exceeded",
                )
                .with_detail("control_rpm_limit"));
            }
        }
        Ok(principal)
    }

    // -- Model listing / chat completions ---------------------------------

    pub fn list_models(&self, bearer_token: &str) -> ProxyResponse {
        let started = Instant::now();
        let principal = match self.authenticate_bearer(bearer_token, GatewayEntryType::AiProxy) {
            Ok(principal) => principal,
            Err(error) => {
                let code = error.detail.as_deref().unwrap_or("unauthorized");
                return error_response(error.status_code(), code, &error.message, None);
            }
        };
        let policy = match self.principal_policy(&principal) {
            Ok(policy) => policy,
            Err(error) => {
                let code = error.detail.as_deref().unwrap_or("forbidden");
                return error_response(error.status_code(), code, &error.message, None);
            }
        };
        let mut data = Vec::new();
        for alias in &policy.allowed_models {
            let available = load_route_by_alias(&self.inner.db, alias)
                .ok()
                .flatten()
                .is_some_and(|route| route.enabled);
            if available {
                data.push(json!({
                    "id": alias,
                    "object": "model",
                    "created": 0,
                    "owned_by": "personal-manager",
                }));
            }
        }
        let _ = started;
        ProxyResponse {
            status_code: 200,
            body: json!({
                "object": "list",
                "data": data,
            })
            .to_string(),
            content_type: "application/json".to_string(),
            upstream_provider: None,
            upstream_model: None,
            input_tokens: None,
            output_tokens: None,
            streamed: false,
            error_code: None,
            audit_id: None,
        }
    }

    pub fn proxy_chat_completion(
        &self,
        bearer_token: &str,
        request: Value,
    ) -> ProxyResponse {
        let started = Instant::now();
        let now = self.inner.clock.now();
        let created_at = format_ts(now);

        let principal = match self.authenticate_bearer(bearer_token, GatewayEntryType::AiProxy) {
            Ok(principal) => principal,
            Err(error) => {
                let code = error.detail.as_deref().unwrap_or("unauthorized");
                let raw_model = request.get("model").and_then(Value::as_str);
                let audit_model = raw_model.map(|value| sanitize_text(value, 64));
                let audit_id = insert_audit(
                    &self.inner.db,
                    &AuditInsert {
                        principal_type: AuditPrincipalType::System,
                        principal_id: "unauthenticated",
                        entry_type: GatewayEntryType::AiProxy,
                        action: ACTION_CHAT_COMPLETIONS,
                        target_model: audit_model.as_deref(),
                        target_registration_id: None,
                        upstream_provider: None,
                        upstream_model: None,
                        duration_ms: Some(elapsed_ms(started)),
                        input_tokens: None,
                        output_tokens: None,
                        status_code: error.status_code(),
                        error_code: Some(code),
                        created_at: &created_at,
                    },
                )
                .ok();
                return error_response(error.status_code(), code, &error.message, audit_id);
            }
        };
        self.proxy_chat_completion_as(principal, request, started, now, created_at)
    }

    /// Plugin bridge (`window.pm.ai.*`) model proxy entry point. The plugin
    /// registration is the principal; admission, model allowlist, quota,
    /// failover and audit semantics are shared with the `PM_AI_TOKEN` flow.
    pub fn proxy_chat_completion_for_plugin(
        &self,
        registration_id: &str,
        request: Value,
    ) -> ProxyResponse {
        let started = Instant::now();
        let now = self.inner.clock.now();
        let created_at = format_ts(now);
        let principal = GatewayPrincipal::Plugin {
            registration_id: registration_id.to_string(),
        };
        self.proxy_chat_completion_as(principal, request, started, now, created_at)
    }

    fn proxy_chat_completion_as(
        &self,
        principal: GatewayPrincipal,
        request: Value,
        started: Instant,
        now: DateTime<Utc>,
        created_at: String,
    ) -> ProxyResponse {
        let audit_type = principal.audit_type();
        let audit_id_value = principal.audit_id();
        let target_registration = principal.target_registration_id();
        let requested_model = request
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .map(str::to_string);

        let policy = match self.principal_policy(&principal) {
            Ok(policy) => policy,
            Err(error) => {
                let code = error.detail.as_deref().unwrap_or("forbidden");
                let audit_id = insert_audit(
                    &self.inner.db,
                    &AuditInsert {
                        principal_type: audit_type,
                        principal_id: &audit_id_value,
                        entry_type: GatewayEntryType::AiProxy,
                        action: ACTION_CHAT_COMPLETIONS,
                        target_model: requested_model.as_deref(),
                        target_registration_id: target_registration.as_deref(),
                        upstream_provider: None,
                        upstream_model: None,
                        duration_ms: Some(elapsed_ms(started)),
                        input_tokens: None,
                        output_tokens: None,
                        status_code: error.status_code(),
                        error_code: Some(code),
                        created_at: &created_at,
                    },
                )
                .ok();
                return error_response(error.status_code(), code, &error.message, audit_id);
            }
        };

        let reject = |status: u16, code: &str, message: &str| -> ProxyResponse {
            let audit_id = insert_audit(
                &self.inner.db,
                &AuditInsert {
                    principal_type: audit_type,
                    principal_id: &audit_id_value,
                    entry_type: GatewayEntryType::AiProxy,
                    action: ACTION_CHAT_COMPLETIONS,
                    target_model: requested_model.as_deref(),
                    target_registration_id: target_registration.as_deref(),
                    upstream_provider: None,
                    upstream_model: None,
                    duration_ms: Some(elapsed_ms(started)),
                    input_tokens: None,
                    output_tokens: None,
                    status_code: status,
                    error_code: Some(code),
                    created_at: &created_at,
                },
            )
            .ok();
            error_response(status, code, message, audit_id)
        };

        let Some(alias) = requested_model.clone() else {
            return reject(400, "invalid_request", "request.model is required");
        };
        let Some(object) = request.as_object() else {
            return reject(400, "invalid_request", "request body must be a JSON object");
        };
        let Some(messages) = object.get("messages") else {
            return reject(400, "invalid_request", "request.messages is required");
        };
        if !messages.is_array() {
            return reject(400, "invalid_request", "request.messages must be an array");
        }
        if policy.allowed_models.is_empty()
            || !policy.allowed_models.iter().any(|allowed| allowed == &alias)
        {
            return reject(
                403,
                "model_forbidden",
                "logical model is not allowed for this credential",
            );
        }
        let explicit_max_tokens = match object.get("max_tokens") {
            None | Some(Value::Null) => None,
            Some(Value::Number(number)) => match number.as_u64() {
                Some(value) if value >= 1 => Some(value),
                _ => return reject(400, "invalid_request", "max_tokens must be a positive integer"),
            },
            Some(_) => return reject(400, "invalid_request", "max_tokens must be a positive integer"),
        };
        if let Some(max_tokens) = explicit_max_tokens {
            if max_tokens > policy.max_tokens_per_request as u64 {
                return reject(
                    400,
                    "max_tokens_exceeded",
                    "max_tokens exceeds maxTokensPerRequest",
                );
            }
        }
        let effective_max_tokens = explicit_max_tokens.unwrap_or(policy.max_tokens_per_request as u64);
        let estimate_input = estimate_input_tokens(messages);
        let reserved_tokens = estimate_input.saturating_add(effective_max_tokens);
        let stream = object.get("stream").and_then(Value::as_bool).unwrap_or(false);

        // 1. Instantaneous concurrent stream limit (Release on all exits via guard).
        {
            let mut concurrency = self
                .inner
                .concurrency
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let active = concurrency.entry(policy.quota_key.clone()).or_insert(0);
            if *active >= policy.max_concurrent_streams as usize {
                return reject(
                    429,
                    "concurrency_limit",
                    "max concurrent streams exceeded",
                );
            }
            *active += 1;
        }
        let concurrency_guard = ConcurrencyGuard {
            gateway: self.clone(),
            key: policy.quota_key.clone(),
        };
        let _ = &concurrency_guard;

        // 2. Per-minute request limit (429 only, no circuit alert).
        if policy.rpm_limit > 0 {
            let allowed = allow_sliding(
                &self.inner.rpm_buckets,
                &policy.quota_key,
                now,
                policy.rpm_limit as usize,
            );
            if !allowed {
                return reject(429, "rpm_limit", "requests per minute limit exceeded");
            }
        }

        // 3. Daily request/token budget: admit + reserve (local natural day).
        let (day_key, day_start, day_end) = local_day_info(now);
        if let Err(rejection) =
            self.reserve_daily(&policy, &day_start, &day_end, reserved_tokens)
        {
            return match rejection {
                Some((code, message)) => {
                    let _ = self.trigger_circuit_break(
                        audit_type,
                        &audit_id_value,
                        &policy.quota_key,
                        now,
                        &day_key,
                        code,
                    );
                    reject(429, code, &message)
                }
                None => reject(500, "storage", "daily quota usage is unavailable"),
            };
        }

        // 4. Resolve logical alias and execute primary/fallback chain.
        let execution = self.execute_upstream(&alias, object, stream, estimate_input, effective_max_tokens);
        self.release_daily(&policy.quota_key, reserved_tokens);

        let audit_input = execution.input_tokens;
        let audit_output = execution.output_tokens;
        let audit_id = insert_audit(
            &self.inner.db,
            &AuditInsert {
                principal_type: audit_type,
                principal_id: &audit_id_value,
                entry_type: GatewayEntryType::AiProxy,
                action: ACTION_CHAT_COMPLETIONS,
                target_model: Some(&alias),
                target_registration_id: target_registration.as_deref(),
                upstream_provider: execution.upstream_provider.as_deref(),
                upstream_model: execution.upstream_model.as_deref(),
                duration_ms: Some(elapsed_ms(started)),
                input_tokens: audit_input,
                output_tokens: audit_output,
                status_code: execution.status_code,
                error_code: execution.error_code.as_deref(),
                created_at: &created_at,
            },
        )
        .ok();

        // Post-settlement circuit check: actual usage may exceed the budget.
        if execution.status_code == 200 || execution.forwarded {
            let _ = self.trigger_if_exceeded_after_settlement(
                &policy,
                audit_type,
                &audit_id_value,
                now,
                &day_key,
                &day_start,
                &day_end,
            );
        }

        ProxyResponse {
            status_code: execution.status_code,
            body: execution.body,
            content_type: execution.content_type,
            upstream_provider: execution.upstream_provider,
            upstream_model: execution.upstream_model,
            input_tokens: audit_input,
            output_tokens: audit_output,
            streamed: stream && execution.status_code == 200,
            error_code: execution.error_code,
            audit_id,
        }
    }

    fn principal_policy(
        &self,
        principal: &GatewayPrincipal,
    ) -> Result<PrincipalPolicy, AiGatewayError> {
        match principal {
            GatewayPrincipal::RunScoped { registration_id, .. } => {
                let policy = load_policy(&self.inner.db, registration_id)?.ok_or_else(|| {
                    AiGatewayError::forbidden("script AI policy is not configured")
                        .with_detail("policy_disabled")
                })?;
                if !policy.enabled {
                    return Err(AiGatewayError::forbidden("script AI policy is disabled")
                        .with_detail("policy_disabled"));
                }
                Ok(PrincipalPolicy::from_script(registration_id, policy))
            }
            GatewayPrincipal::Plugin { registration_id } => {
                let policy = load_policy(&self.inner.db, registration_id)?.ok_or_else(|| {
                    AiGatewayError::forbidden("script AI policy is not configured")
                        .with_detail("policy_disabled")
                })?;
                if !policy.enabled {
                    return Err(AiGatewayError::forbidden("script AI policy is disabled")
                        .with_detail("policy_disabled"));
                }
                Ok(PrincipalPolicy::from_plugin(registration_id, policy))
            }
            GatewayPrincipal::ExternalCaller { caller_id } => {
                let caller = load_caller(&self.inner.db, caller_id)?.ok_or_else(|| {
                    AiGatewayError::unauthorized("external caller no longer exists")
                        .with_detail("invalid_token")
                })?;
                if !caller.enabled {
                    return Err(AiGatewayError::unauthorized("external caller is disabled")
                        .with_detail("caller_disabled"));
                }
                Ok(PrincipalPolicy::from_caller(caller))
            }
        }
    }

    fn reserve_daily(
        &self,
        policy: &PrincipalPolicy,
        day_start: &str,
        day_end: &str,
        reserved_tokens: u64,
    ) -> Result<(), Option<(&'static str, String)>> {
        let mut reservations = match self.inner.reservations.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let (used_requests, used_tokens) = match daily_usage(
            &self.inner.db,
            policy.audit_type,
            &policy.audit_id,
            day_start,
            day_end,
        ) {
            Ok(usage) => usage,
            Err(_) => return Err(None),
        };
        let reservation = reservations.entry(policy.quota_key.clone()).or_default();
        let active_requests = reservation.active_requests;
        let active_tokens = reservation.reserved_tokens;
        if policy.daily_request_limit > 0
            && used_requests.saturating_add(active_requests).saturating_add(1)
                > policy.daily_request_limit
        {
            return Err(Some((
                "daily_request_limit",
                "daily request quota exceeded".to_string(),
            )));
        }
        if policy.daily_token_limit > 0
            && used_tokens
                .saturating_add(active_tokens)
                .saturating_add(reserved_tokens)
                > policy.daily_token_limit
        {
            return Err(Some((
                "daily_token_limit",
                "daily token budget exceeded".to_string(),
            )));
        }
        reservation.active_requests = reservation.active_requests.saturating_add(1);
        reservation.reserved_tokens = reservation.reserved_tokens.saturating_add(reserved_tokens);
        Ok(())
    }

    fn release_daily(&self, quota_key: &str, reserved_tokens: u64) {
        let mut reservations = self
            .inner
            .reservations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(reservation) = reservations.get_mut(quota_key) {
            reservation.active_requests = reservation.active_requests.saturating_sub(1);
            reservation.reserved_tokens = reservation.reserved_tokens.saturating_sub(reserved_tokens);
        }
    }

    fn execute_upstream(
        &self,
        alias: &str,
        object: &Map<String, Value>,
        stream: bool,
        estimate_input: u64,
        effective_max_tokens: u64,
    ) -> ProxyExecution {
        let route = match load_route_by_alias(&self.inner.db, alias) {
            Ok(Some(route)) if route.enabled => route,
            Ok(Some(_)) | Ok(None) => {
                return ProxyExecution {
                    status_code: 404,
                    body: error_json_body("model_not_found", "logical model is not configured"),
                    content_type: "application/json".to_string(),
                    upstream_provider: None,
                    upstream_model: None,
                    input_tokens: None,
                    output_tokens: None,
                    error_code: Some("model_not_found".to_string()),
                    forwarded: false,
                }
            }
            Err(error) => {
                return ProxyExecution {
                    status_code: 500,
                    body: error_json_body("storage", &error.message),
                    content_type: "application/json".to_string(),
                    upstream_provider: None,
                    upstream_model: None,
                    input_tokens: None,
                    output_tokens: None,
                    error_code: Some("storage".to_string()),
                    forwarded: false,
                }
            }
        };
        let mut last_retryable: Option<u16> = None;
        for target in &route.targets {
            let provider = match load_provider(&self.inner.db, &target.provider_id) {
                Ok(Some(provider)) if provider.enabled => provider,
                Ok(_) => continue,
                Err(error) => {
                    tracing::warn!(%error, provider_id = %target.provider_id, "failed to load AI provider");
                    continue;
                }
            };
            let key = match provider.decrypt_api_key(self.inner.protector.as_ref()) {
                Ok(key) => key,
                Err(error) => {
                    tracing::warn!(provider = %provider.name, %error, "AI provider credential unavailable");
                    last_retryable = Some(503);
                    continue;
                }
            };
            let mut upstream_body = object.clone();
            upstream_body.insert("model".to_string(), json!(target.model));
            if stream {
                let options = upstream_body
                    .entry("stream_options".to_string())
                    .or_insert_with(|| Value::Object(Map::new()));
                match options {
                    Value::Object(map) => {
                        map.insert("include_usage".to_string(), json!(true));
                    }
                    _ => {
                        upstream_body.insert(
                            "stream_options".to_string(),
                            json!({ "include_usage": true }),
                        );
                    }
                }
            }
            let body_bytes = match serde_json::to_vec(&Value::Object(upstream_body)) {
                Ok(bytes) => bytes,
                Err(error) => {
                    return ProxyExecution {
                        status_code: 500,
                        body: error_json_body("storage", &error.to_string()),
                        content_type: "application/json".to_string(),
                        upstream_provider: None,
                        upstream_model: None,
                        input_tokens: None,
                        output_tokens: None,
                        error_code: Some("storage".to_string()),
                        forwarded: false,
                    }
                }
            };
            let mut headers = vec![
                ("Content-Type".to_string(), "application/json".to_string()),
                (
                    "Accept".to_string(),
                    if stream {
                        "text/event-stream".to_string()
                    } else {
                        "application/json".to_string()
                    },
                ),
            ];
            if let Some(key) = key.as_deref() {
                headers.push(("Authorization".to_string(), format!("Bearer {key}")));
            }
            let http_request = HttpRequest {
                method: "POST".to_string(),
                url: join_url(&provider.base_url, "/chat/completions"),
                headers,
                body: body_bytes,
                timeout: StdDuration::from_secs(provider.timeout_seconds.max(1) as u64),
            };
            let secret_refs: Vec<&str> = key.as_deref().into_iter().collect();
            match self.inner.transport.send(&http_request) {
                Ok(response) => {
                    let status = response.status;
                    if (200..300).contains(&status) {
                        let usable = if stream {
                            has_valid_sse_chunk(&response.body)
                        } else {
                            true
                        };
                        if !usable {
                            tracing::warn!(provider = %provider.name, model = %target.model, "streaming upstream returned no valid chunk");
                            last_retryable = Some(502);
                            continue;
                        }
                        let usage = usage_from_body(&response.body, stream);
                        let (input_tokens, output_tokens) = match usage {
                            Some((input, output)) => (input, output),
                            None => (
                                estimate_input,
                                if stream { effective_max_tokens } else { 0 },
                            ),
                        };
                        return ProxyExecution {
                            status_code: 200,
                            body: response.body,
                            content_type: if stream {
                                "text/event-stream".to_string()
                            } else {
                                "application/json".to_string()
                            },
                            upstream_provider: Some(provider.name.clone()),
                            upstream_model: Some(target.model.clone()),
                            input_tokens: Some(input_tokens),
                            output_tokens: Some(output_tokens),
                            error_code: None,
                            forwarded: true,
                        };
                    }
                    if status == 429 || status >= 500 {
                        last_retryable = Some(status);
                        tracing::warn!(provider = %provider.name, model = %target.model, status, "retryable upstream failure; trying next fallback");
                        continue;
                    }
                    let summary = sanitize_diagnostic(
                        &format!("HTTP {status}: {}", response.body),
                        &secret_refs,
                    );
                    return ProxyExecution {
                        status_code: status,
                        body: json!({
                            "error": {
                                "message": summary,
                                "type": "upstream_error",
                                "code": "upstream_rejected",
                            }
                        })
                        .to_string(),
                        content_type: "application/json".to_string(),
                        upstream_provider: Some(provider.name.clone()),
                        upstream_model: Some(target.model.clone()),
                        input_tokens: None,
                        output_tokens: None,
                        error_code: Some("upstream_rejected".to_string()),
                        forwarded: true,
                    };
                }
                Err(error) => {
                    tracing::warn!(
                        provider = %provider.name,
                        model = %target.model,
                        error = %sanitize_diagnostic(&error.to_string(), &secret_refs),
                        "upstream transport failure; trying next fallback"
                    );
                    last_retryable = Some(match error {
                        TransportError::Timeout => 504,
                        _ => 502,
                    });
                    continue;
                }
            }
        }
        let _ = last_retryable;
        ProxyExecution {
            status_code: 502,
            body: error_json_body(
                "upstream_unavailable",
                "all configured upstream targets failed",
            ),
            content_type: "application/json".to_string(),
            upstream_provider: None,
            upstream_model: None,
            input_tokens: None,
            output_tokens: None,
            error_code: Some("upstream_unavailable".to_string()),
            forwarded: false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn trigger_if_exceeded_after_settlement(
        &self,
        policy: &PrincipalPolicy,
        audit_type: AuditPrincipalType,
        audit_id: &str,
        now: DateTime<Utc>,
        day_key: &str,
        day_start: &str,
        day_end: &str,
    ) -> Result<(), AiGatewayError> {
        let (used_requests, used_tokens) =
            daily_usage(&self.inner.db, audit_type, audit_id, day_start, day_end)?;
        let request_breach =
            policy.daily_request_limit > 0 && used_requests > policy.daily_request_limit;
        let token_breach = policy.daily_token_limit > 0 && used_tokens > policy.daily_token_limit;
        let code = if request_breach {
            "daily_request_limit"
        } else if token_breach {
            "daily_token_limit"
        } else {
            return Ok(());
        };
        self.trigger_circuit_break(
            audit_type,
            audit_id,
            &policy.quota_key,
            now,
            day_key,
            code,
        )
    }

    // -- Audit query -------------------------------------------------------

    pub fn list_gateway_audit(
        &self,
        query: GatewayAuditQuery,
    ) -> Result<Vec<GatewayAuditRecord>, AiGatewayError> {
        let limit = query.limit.unwrap_or(DEFAULT_AUDIT_LIMIT).clamp(1, MAX_AUDIT_LIMIT);
        let mut sql = String::from(
            "SELECT id, created_at, principal_type, principal_id, entry_type, action,
                    target_model, target_registration_id, upstream_provider,
                    upstream_model, duration_ms, input_tokens, output_tokens,
                    status_code, error_code
             FROM gateway_audit_ledger WHERE 1 = 1",
        );
        let mut binds: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(principal_id) = &query.principal_id {
            sql.push_str(" AND principal_id = ?");
            binds.push(rusqlite::types::Value::Text(principal_id.clone()));
        }
        if let Some(entry_type) = query.entry_type {
            sql.push_str(" AND entry_type = ?");
            binds.push(rusqlite::types::Value::Text(entry_type.as_str().to_string()));
        }
        if query.only_errors.unwrap_or(false) {
            sql.push_str(" AND status_code >= 400");
        }
        if let Some(before_id) = query.before_id {
            sql.push_str(" AND id < ?");
            binds.push(rusqlite::types::Value::Integer(before_id));
        }
        sql.push_str(" ORDER BY id DESC LIMIT ?");
        binds.push(rusqlite::types::Value::Integer(limit as i64));
        let refs: Vec<&dyn rusqlite::ToSql> = binds
            .iter()
            .map(|value| value as &dyn rusqlite::ToSql)
            .collect();
        let rows = self.inner.db.read_json(&sql, &refs)?;
        rows.iter().map(audit_from_row).collect()
    }

    // -- Usage summary -----------------------------------------------------

    /// Aggregates the current local natural day's forwarded requests
    /// (`entry_type = 'ai_proxy'` with an upstream provider; both successful
    /// and upstream-failed forwards are counted) from `gateway_audit_ledger`.
    /// Quota limits come from `script_ai_policies` / `external_callers`; a
    /// configured limit of `0` means unlimited and maps to `None`.
    pub fn usage_summary(&self) -> Result<GatewayUsageSummary, AiGatewayError> {
        let now = self.inner.clock.now();
        let (date, day_start, day_end) = local_day_info(now);
        let rows = self.inner.db.read_json(
            "SELECT principal_type AS principal_type, principal_id AS principal_id,
                    COUNT(*) AS requests,
                    COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0)
                        AS error_requests,
                    COALESCE(SUM(COALESCE(input_tokens, 0)), 0) AS input_tokens,
                    COALESCE(SUM(COALESCE(output_tokens, 0)), 0) AS output_tokens
             FROM gateway_audit_ledger
             WHERE entry_type = 'ai_proxy' AND upstream_provider IS NOT NULL
               AND created_at >= ?1 AND created_at < ?2
             GROUP BY principal_type, principal_id
             ORDER BY principal_id",
            &[&day_start, &day_end],
        )?;

        let caller_rows = self.inner.db.read_json(
            "SELECT id, name, daily_request_limit, daily_token_limit
             FROM external_callers",
            &[],
        )?;
        let mut callers: HashMap<String, (String, Option<u64>, Option<u64>)> = HashMap::new();
        for row in &caller_rows {
            callers.insert(
                row_text(row, "id"),
                (
                    row_text(row, "name"),
                    positive_limit(row_i64(row, "daily_request_limit")),
                    positive_limit(row_i64(row, "daily_token_limit")),
                ),
            );
        }
        let script_rows = self.inner.db.read_json(
            "SELECT r.id AS id, r.name AS name,
                    p.daily_request_limit AS daily_request_limit,
                    p.daily_token_limit AS daily_token_limit
             FROM registered_scripts r
             LEFT JOIN script_ai_policies p ON p.registration_id = r.id",
            &[],
        )?;
        let mut scripts: HashMap<String, (String, Option<u64>, Option<u64>)> = HashMap::new();
        for row in &script_rows {
            scripts.insert(
                row_text(row, "id"),
                (
                    row_text(row, "name"),
                    positive_limit(row_i64(row, "daily_request_limit")),
                    positive_limit(row_i64(row, "daily_token_limit")),
                ),
            );
        }

        let mut principals = Vec::with_capacity(rows.len());
        let mut total_requests = 0u64;
        let mut error_requests = 0u64;
        let mut total_input_tokens = 0u64;
        let mut total_output_tokens = 0u64;
        for row in &rows {
            let principal_type = row_text(row, "principal_type");
            let principal_id = row_text(row, "principal_id");
            let requests = row_i64(row, "requests").max(0) as u64;
            let errors = row_i64(row, "error_requests").max(0) as u64;
            let input_tokens = row_i64(row, "input_tokens").max(0) as u64;
            let output_tokens = row_i64(row, "output_tokens").max(0) as u64;
            let (principal_name, daily_request_limit, daily_token_limit) = match principal_type
                .as_str()
            {
                "external_caller" => callers
                    .get(&principal_id)
                    .map(|(name, request_limit, token_limit)| {
                        (Some(name.clone()), *request_limit, *token_limit)
                    })
                    .unwrap_or((None, None, None)),
                "run_scoped_script" | "plugin" => scripts
                    .get(&principal_id)
                    .map(|(name, request_limit, token_limit)| {
                        (Some(name.clone()), *request_limit, *token_limit)
                    })
                    .unwrap_or((None, None, None)),
                _ => (None, None, None),
            };
            total_requests = total_requests.saturating_add(requests);
            error_requests = error_requests.saturating_add(errors);
            total_input_tokens = total_input_tokens.saturating_add(input_tokens);
            total_output_tokens = total_output_tokens.saturating_add(output_tokens);
            principals.push(GatewayPrincipalUsage {
                principal_id,
                principal_name,
                requests,
                input_tokens,
                output_tokens,
                daily_request_limit,
                daily_token_limit,
            });
        }
        principals.sort_by(|left, right| left.principal_id.cmp(&right.principal_id));
        Ok(GatewayUsageSummary {
            date,
            total_requests,
            error_requests,
            total_input_tokens,
            total_output_tokens,
            principals,
        })
    }

    // -- Circuit state -----------------------------------------------------

    fn load_circuit_state(&self) -> Result<HashMap<String, CircuitEntry>, AiGatewayError> {
        let rows = self.inner.db.read_json(
            "SELECT value_json FROM settings WHERE key = ?1",
            &[&CIRCUIT_STATE_KEY],
        )?;
        let Some(raw) = rows
            .first()
            .and_then(|row| row.get("value_json"))
            .and_then(Value::as_str)
        else {
            return Ok(HashMap::new());
        };
        Ok(serde_json::from_str::<HashMap<String, CircuitEntry>>(raw).unwrap_or_default())
    }

    fn save_circuit_state(
        &self,
        state: &HashMap<String, CircuitEntry>,
    ) -> Result<(), AiGatewayError> {
        let encoded = serde_json::to_string(state)
            .map_err(|error| AiGatewayError::storage(error.to_string()))?;
        self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO settings (key, value_json) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
                params![CIRCUIT_STATE_KEY, encoded],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    fn trigger_circuit_break(
        &self,
        audit_type: AuditPrincipalType,
        audit_id: &str,
        quota_key: &str,
        _now: DateTime<Utc>,
        day_key: &str,
        reason_code: &str,
    ) -> Result<(), AiGatewayError> {
        let mut state = self.load_circuit_state()?;
        let already_alerted = state
            .get(quota_key)
            .is_some_and(|entry| entry.day == day_key && entry.broken);
        if already_alerted {
            return Ok(());
        }
        state.insert(
            quota_key.to_string(),
            CircuitEntry {
                day: day_key.to_string(),
                broken: true,
            },
        );
        self.save_circuit_state(&state)?;
        let reason = if reason_code == "daily_token_limit" {
            "token budget"
        } else {
            "request quota"
        };
        let event = NotificationEvent {
            source: NotificationSource::System,
            level: NotificationLevel::Warning,
            title: "AI gateway daily quota circuit broken".to_string(),
            message: format!(
                "Daily {reason} exceeded for {} ({audit_type})",
                sanitize_text(audit_id, 64),
                audit_type = audit_type.as_str()
            ),
            activation: NotificationActivation::new(
                NotificationEntityType::Gateway,
                "gateway",
                None,
            ),
        };
        let sink = self
            .inner
            .notification_sink
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(sink) = sink {
            sink.publish(event);
        }
        Ok(())
    }

    fn refresh_circuit_recovery(
        &self,
        quota_key: &str,
        audit_type: AuditPrincipalType,
        audit_id: &str,
        daily_request_limit: u64,
        daily_token_limit: u64,
    ) -> Result<(), AiGatewayError> {
        let now = self.inner.clock.now();
        let (day_key, day_start, day_end) = local_day_info(now);
        let mut state = self.load_circuit_state()?;
        let Some(entry) = state.get(quota_key).cloned() else {
            return Ok(());
        };
        let recovered = if entry.day != day_key || !entry.broken {
            true
        } else {
            let (requests, tokens) =
                daily_usage(&self.inner.db, audit_type, audit_id, &day_start, &day_end)?;
            let request_ok = daily_request_limit == 0 || requests <= daily_request_limit;
            let token_ok = daily_token_limit == 0 || tokens <= daily_token_limit;
            request_ok && token_ok
        };
        if recovered {
            state.remove(quota_key);
            self.save_circuit_state(&state)?;
        }
        Ok(())
    }
}

struct PrincipalPolicy {
    audit_type: AuditPrincipalType,
    audit_id: String,
    quota_key: String,
    target_registration_id: Option<String>,
    allowed_models: Vec<String>,
    default_model: Option<String>,
    max_concurrent_streams: u32,
    rpm_limit: u32,
    daily_request_limit: u64,
    daily_token_limit: u64,
    max_tokens_per_request: u32,
}

impl PrincipalPolicy {
    fn from_script(registration_id: &str, policy: ScriptAiPolicy) -> Self {
        Self {
            audit_type: AuditPrincipalType::RunScopedScript,
            audit_id: registration_id.to_string(),
            quota_key: format!("registration:{registration_id}"),
            target_registration_id: Some(registration_id.to_string()),
            allowed_models: policy.allowed_models,
            default_model: policy.default_model,
            max_concurrent_streams: policy.max_concurrent_streams,
            rpm_limit: policy.rpm_limit,
            daily_request_limit: policy.daily_request_limit,
            daily_token_limit: policy.daily_token_limit,
            max_tokens_per_request: policy.max_tokens_per_request,
        }
    }

    fn from_plugin(registration_id: &str, policy: ScriptAiPolicy) -> Self {
        let mut result = Self::from_script(registration_id, policy);
        result.audit_type = AuditPrincipalType::Plugin;
        result
    }

    fn from_caller(caller: StoredCaller) -> Self {
        Self {
            audit_type: AuditPrincipalType::ExternalCaller,
            audit_id: caller.id.clone(),
            quota_key: format!("caller:{}", caller.id),
            target_registration_id: None,
            allowed_models: caller.allowed_models,
            default_model: caller.default_model,
            max_concurrent_streams: caller.max_concurrent_streams,
            rpm_limit: caller.rpm_limit,
            daily_request_limit: caller.daily_request_limit,
            daily_token_limit: caller.daily_token_limit,
            max_tokens_per_request: caller.max_tokens_per_request,
        }
    }
}

struct ConcurrencyGuard {
    gateway: AiGateway,
    key: String,
}

impl Drop for ConcurrencyGuard {
    fn drop(&mut self) {
        let mut concurrency = self
            .gateway
            .inner
            .concurrency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(active) = concurrency.get_mut(&self.key) {
            *active = active.saturating_sub(1);
        }
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis().min(u64::MAX as u128) as u64
}

fn positive_limit(value: i64) -> Option<u64> {
    (value > 0).then_some(value as u64)
}

fn daily_usage(
    db: &Database,
    audit_type: AuditPrincipalType,
    audit_id: &str,
    day_start: &str,
    day_end: &str,
) -> Result<(u64, u64), AiGatewayError> {
    let rows = db.read_json(
        "SELECT COUNT(*) AS requests,
                COALESCE(SUM(COALESCE(input_tokens, 0) + COALESCE(output_tokens, 0)), 0) AS tokens
         FROM gateway_audit_ledger
         WHERE principal_type = ?1 AND principal_id = ?2
           AND entry_type = 'ai_proxy' AND upstream_provider IS NOT NULL
           AND created_at >= ?3 AND created_at < ?4",
        &[&audit_type.as_str(), &audit_id, &day_start, &day_end],
    )?;
    let Some(row) = rows.first() else {
        return Ok((0, 0));
    };
    Ok((
        row_i64(row, "requests").max(0) as u64,
        row_i64(row, "tokens").max(0) as u64,
    ))
}

fn protect_provider_key(
    protector: &dyn SecretProtector,
    api_key: &str,
) -> Result<Vec<u8>, AiGatewayError> {
    let mut plaintext = api_key.as_bytes().to_vec();
    let protected = protector.protect(&plaintext);
    plaintext.zeroize();
    let ciphertext = protected.map_err(|error| {
        AiGatewayError::credential_unavailable(format!(
            "provider API key protection unavailable: {error}"
        ))
    })?;
    if ciphertext.is_empty() {
        return Err(AiGatewayError::credential_unavailable(
            "provider API key protection returned an empty ciphertext",
        ));
    }
    Ok(ciphertext)
}

fn validate_provider_input(input: AiProviderInput) -> Result<AiProviderInput, AiGatewayError> {
    let name = input.name.trim().to_string();
    if name.is_empty() || name.chars().count() > MAX_PROVIDER_NAME_CHARS {
        return Err(AiGatewayError::validation(format!(
            "provider name must contain 1..={MAX_PROVIDER_NAME_CHARS} characters"
        )));
    }
    let base_url = input.base_url.trim().trim_end_matches('/').to_string();
    validate_http_url(&base_url, "baseUrl")?;
    if !(1..=300).contains(&input.timeout_seconds) {
        return Err(AiGatewayError::validation(
            "timeoutSeconds must be within 1..=300",
        ));
    }
    if input.clear_api_key && input.api_key.is_some() {
        return Err(AiGatewayError::validation(
            "clearApiKey and apiKey cannot both be supplied",
        ));
    }
    let api_key = match input.api_key {
        Some(key) => {
            if key.trim().is_empty() {
                return Err(AiGatewayError::validation("apiKey must not be empty"));
            }
            Some(key)
        }
        None => None,
    };
    let mut models = Vec::new();
    for raw in input.models {
        let model = raw.trim();
        if model.is_empty() || model.chars().count() > 200 {
            return Err(AiGatewayError::validation(
                "provider models must contain 1..=200 characters",
            ));
        }
        if !models.iter().any(|existing| existing == model) {
            models.push(model.to_string());
        }
    }
    Ok(AiProviderInput {
        name,
        base_url,
        api_key,
        clear_api_key: input.clear_api_key,
        timeout_seconds: input.timeout_seconds,
        enabled: input.enabled,
        models,
    })
}

fn insert_route_tx(conn: &Connection, route: &StoredRoute) -> Result<(), AiGatewayError> {
    conn.execute(
        "INSERT INTO ai_model_routes (id, alias, targets_json, enabled, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            route.id,
            route.alias,
            serde_json::to_string(&route.targets).unwrap_or_else(|_| "[]".into()),
            route.enabled as i64,
            route.created_at,
            route.updated_at,
        ],
    )
    .map_err(|error| match error {
        rusqlite::Error::SqliteFailure(err, _)
            if err.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            AiGatewayError::conflict("model alias already exists").with_detail("alias_exists")
        }
        other => AiGatewayError::storage(other.to_string()),
    })?;
    Ok(())
}

fn validate_caller_input(input: ExternalCallerInput) -> Result<ExternalCallerInput, AiGatewayError> {
    let name = input.name.trim().to_string();
    if name.is_empty() || name.chars().count() > MAX_CALLER_NAME_CHARS {
        return Err(AiGatewayError::validation(format!(
            "external caller name must contain 1..={MAX_CALLER_NAME_CHARS} characters"
        )));
    }
    if !(1..=1_000_000).contains(&input.control_rpm_limit) {
        return Err(AiGatewayError::validation(
            "controlRpmLimit must be within 1..=1000000",
        ));
    }
    let quota = normalize_quota_config(
        true,
        false,
        input.default_model,
        input.allowed_models,
        input.max_concurrent_streams,
        input.rpm_limit,
        input.daily_request_limit,
        input.daily_token_limit,
        input.max_tokens_per_request,
    )?;
    Ok(ExternalCallerInput {
        name,
        enabled: input.enabled,
        control_rpm_limit: input.control_rpm_limit,
        default_model: quota.default_model,
        allowed_models: quota.allowed_models,
        max_concurrent_streams: quota.max_concurrent_streams,
        rpm_limit: quota.rpm_limit,
        daily_request_limit: quota.daily_request_limit,
        daily_token_limit: quota.daily_token_limit,
        max_tokens_per_request: quota.max_tokens_per_request,
    })
}

fn insert_caller_tx(conn: &Connection, caller: &StoredCaller) -> Result<(), AiGatewayError> {
    conn.execute(
        "INSERT INTO external_callers
             (id, name, enabled, token_hash, token_prefix, control_rpm_limit,
              default_model, allowed_models_json, max_concurrent_streams,
              rpm_limit, daily_request_limit, daily_token_limit,
              max_tokens_per_request, last_active_at, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
        params![
            caller.id,
            caller.name,
            caller.enabled as i64,
            caller.token_hash,
            caller.token_prefix,
            caller.control_rpm_limit as i64,
            caller.default_model,
            serde_json::to_string(&caller.allowed_models).unwrap_or_else(|_| "[]".into()),
            caller.max_concurrent_streams as i64,
            caller.rpm_limit as i64,
            caller.daily_request_limit as i64,
            caller.daily_token_limit as i64,
            caller.max_tokens_per_request as i64,
            caller.last_active_at,
            caller.created_at,
            caller.updated_at,
        ],
    )?;
    Ok(())
}

fn update_caller_tx(conn: &Connection, caller: &StoredCaller) -> Result<(), AiGatewayError> {
    let changed = conn.execute(
        "UPDATE external_callers
         SET name = ?2, enabled = ?3, control_rpm_limit = ?4, default_model = ?5,
             allowed_models_json = ?6, max_concurrent_streams = ?7, rpm_limit = ?8,
             daily_request_limit = ?9, daily_token_limit = ?10,
             max_tokens_per_request = ?11, updated_at = ?12
         WHERE id = ?1",
        params![
            caller.id,
            caller.name,
            caller.enabled as i64,
            caller.control_rpm_limit as i64,
            caller.default_model,
            serde_json::to_string(&caller.allowed_models).unwrap_or_else(|_| "[]".into()),
            caller.max_concurrent_streams as i64,
            caller.rpm_limit as i64,
            caller.daily_request_limit as i64,
            caller.daily_token_limit as i64,
            caller.max_tokens_per_request as i64,
            caller.updated_at,
        ],
    )?;
    if changed != 1 {
        return Err(AiGatewayError::not_found("external caller not found"));
    }
    Ok(())
}

// Re-export WinHttpTransport convenience for Lifecycle wiring.
pub type DefaultAiTransport = WinHttpTransport;

// ---------------------------------------------------------------------------
// Tests (TDD): config CRUD, credentials, routes, tokens, quotas, audit.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::config_service::ConfigService;
    use crate::infrastructure::channels::HttpResponse;
    use crate::platform::windows::credentials::CredentialError;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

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

        fn advance(&self, duration: ChronoDuration) {
            *self.now.lock().unwrap() += duration;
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
            let mut out = b"PMDPAPI:".to_vec();
            out.extend(plaintext.iter().map(|byte| byte ^ 0x5A));
            Ok(out)
        }

        fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            if !ciphertext.starts_with(b"PMDPAPI:") {
                return Err(CredentialError::Unprotect("bad envelope".into()));
            }
            Ok(ciphertext[8..].iter().map(|byte| byte ^ 0x5A).collect())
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
        Ok(u16, String),
        Timeout,
    }

    struct ScriptedTransport {
        replies: Mutex<VecDeque<Reply>>,
        calls: Mutex<Vec<HttpRequest>>,
        count: AtomicUsize,
    }

    impl ScriptedTransport {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                replies: Mutex::new(VecDeque::new()),
                calls: Mutex::new(Vec::new()),
                count: AtomicUsize::new(0),
            })
        }

        fn push(&self, reply: Reply) {
            self.replies.lock().unwrap().push_back(reply);
        }

        fn calls(&self) -> Vec<HttpRequest> {
            self.calls.lock().unwrap().clone()
        }

        fn call_count(&self) -> usize {
            self.count.load(Ordering::SeqCst)
        }
    }

    impl HttpTransport for ScriptedTransport {
        fn send(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
            self.count.fetch_add(1, Ordering::SeqCst);
            self.calls.lock().unwrap().push(request.clone());
            let reply = self.replies.lock().unwrap().pop_front();
            match reply.unwrap_or_else(|| Reply::Ok(200, "{}".to_string())) {
                Reply::Ok(status, body) => Ok(HttpResponse { status, body }),
                Reply::Timeout => Err(TransportError::Timeout),
            }
        }
    }

    fn setup_with(
        transport: Arc<ScriptedTransport>,
        protector: Arc<dyn SecretProtector>,
        options: AiGatewayOptions,
    ) -> (AiGateway, Arc<TestClock>, Arc<Database>) {
        let db = Arc::new(Database::open_in_memory().unwrap());
        let clock = Arc::new(TestClock::new());
        let transport: Arc<dyn HttpTransport> = transport;
        let gateway = AiGateway::with_options(
            db.clone(),
            clock.clone(),
            transport,
            protector,
            options,
        );
        (gateway, clock, db)
    }

    fn setup(transport: Arc<ScriptedTransport>) -> (AiGateway, Arc<TestClock>, Arc<Database>) {
        setup_with(transport, Arc::new(XorProtector), AiGatewayOptions::default())
    }

    fn insert_registration(db: &Database, id: &str, kind: &str) {
        db.with_write_txn(|tx| {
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
                    T0
                ],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn provider_input(name: &str, url: &str) -> AiProviderInput {
        AiProviderInput::new(name, url)
    }

    fn add_provider(gateway: &AiGateway, name: &str, url: &str, key: Option<&str>) -> AiProviderView {
        let mut input = provider_input(name, url);
        input.api_key = key.map(str::to_string);
        gateway.create_ai_provider(input).unwrap()
    }

    fn add_route(gateway: &AiGateway, alias: &str, targets: Vec<(&str, &str)>) -> ModelRouteView {
        let targets = targets
            .into_iter()
            .map(|(provider_id, model)| ModelTarget {
                provider_id: provider_id.to_string(),
                model: model.to_string(),
            })
            .collect();
        gateway
            .create_ai_model_route(ModelRouteInput {
                alias: alias.to_string(),
                enabled: true,
                targets,
            })
            .unwrap()
    }

    fn enable_policy(
        gateway: &AiGateway,
        registration_id: &str,
        allowed_models: Vec<&str>,
        max_tokens_per_request: u32,
    ) -> ScriptAiPolicy {
        let mut policy = ScriptAiPolicy::disabled(registration_id);
        policy.enabled = true;
        policy.default_model = allowed_models.first().map(|value| (*value).to_string());
        policy.allowed_models = allowed_models.into_iter().map(str::to_string).collect();
        policy.max_tokens_per_request = max_tokens_per_request;
        gateway.save_script_ai_policy(policy).unwrap()
    }

    fn chat_request(model: &str, prompt: &str, max_tokens: Option<u64>, stream: bool) -> Value {
        let mut object = Map::new();
        object.insert("model".to_string(), json!(model));
        object.insert(
            "messages".to_string(),
            json!([
                {"role": "system", "content": "You are a concise assistant."},
                {"role": "user", "content": prompt},
            ]),
        );
        object.insert("stream".to_string(), json!(stream));
        if let Some(max_tokens) = max_tokens {
            object.insert("max_tokens".to_string(), json!(max_tokens));
        }
        Value::Object(object)
    }

    fn ok_json(model: &str, prompt_tokens: u64, completion_tokens: u64, content: &str) -> Reply {
        Reply::Ok(
            200,
            json!({
                "id": "chatcmpl-test",
                "object": "chat.completion",
                "model": model,
                "choices": [{"index": 0, "message": {"role": "assistant", "content": content}}],
                "usage": {
                    "prompt_tokens": prompt_tokens,
                    "completion_tokens": completion_tokens,
                    "total_tokens": prompt_tokens + completion_tokens,
                }
            })
            .to_string(),
        )
    }

    fn sse_with_usage(content: &str, prompt_tokens: u64, completion_tokens: u64) -> Reply {
        Reply::Ok(
            200,
            format!(
                "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                json!({"choices":[{"delta":{"content":content}}]}),
                json!({"choices":[],"usage":{"prompt_tokens":prompt_tokens,"completion_tokens":completion_tokens,"total_tokens":prompt_tokens+completion_tokens}})
            ),
        )
    }

    fn all_ledger_text(db: &Database) -> String {
        let rows = db
            .read_json(
                "SELECT id, created_at, principal_type, principal_id, entry_type, action,
                        target_model, target_registration_id, upstream_provider,
                        upstream_model, duration_ms, input_tokens, output_tokens,
                        status_code, error_code
                 FROM gateway_audit_ledger ORDER BY id",
                &[],
            )
            .unwrap();
        Value::Array(rows.into_iter().map(Value::Object).collect()).to_string()
    }

    // -- Providers / credentials -------------------------------------------

    #[test]
    fn provider_crud_protects_api_key_redacts_views_and_fails_closed() {
        let transport = ScriptedTransport::new();
        let (gateway, _clock, db) = setup(transport.clone());
        let secret = "sk-provider-super-secret-key";

        let created = add_provider(&gateway, "OpenAI", "https://api.example.test/v1/", Some(secret));
        assert_eq!(created.name, "OpenAI");
        assert_eq!(created.base_url, "https://api.example.test/v1");
        assert!(created.has_api_key);
        assert!(created.credentials_redacted);
        assert!(!serde_json::to_string(&created).unwrap().contains(secret));

        let raw = db
            .read_json(
                "SELECT hex(api_key_ciphertext) AS cipher FROM ai_providers WHERE id = ?1",
                &[&created.id],
            )
            .unwrap();
        let cipher_hex = raw[0]["cipher"].as_str().unwrap();
        let cipher = decode_hex(cipher_hex).unwrap();
        assert!(cipher.starts_with(b"PMDPAPI:"));
        assert!(!cipher
            .windows(secret.len())
            .any(|window| window == secret.as_bytes()));
        let stored = load_provider(&db, &created.id).unwrap().unwrap();
        assert_eq!(
            stored.decrypt_api_key(&XorProtector).unwrap().as_deref(),
            Some(secret)
        );
        let export = ConfigService::new(&db).export_config().unwrap().to_string();
        assert!(!export.contains(secret));
        assert!(!export.contains(cipher_hex));

        // Update without a key keeps the ciphertext; a new key replaces it;
        // clearApiKey removes it.
        let mut update = provider_input("OpenAI renamed", "https://api.example.test/v1");
        update.enabled = false;
        update.timeout_seconds = 30;
        let updated = gateway.update_ai_provider(&created.id, update.clone()).unwrap();
        assert_eq!(updated.name, "OpenAI renamed");
        assert!(updated.has_api_key);
        assert!(!updated.enabled);
        assert_eq!(updated.timeout_seconds, 30);
        assert_eq!(
            load_provider(&db, &created.id)
                .unwrap()
                .unwrap()
                .api_key_ciphertext,
            Some(cipher.clone())
        );

        let mut rotate = update.clone();
        rotate.api_key = Some("sk-rotated-secret".to_string());
        let rotated = gateway.update_ai_provider(&created.id, rotate).unwrap();
        assert!(rotated.has_api_key);
        let rotated_stored = load_provider(&db, &created.id).unwrap().unwrap();
        assert_ne!(rotated_stored.api_key_ciphertext, Some(cipher));
        assert_eq!(
            rotated_stored
                .decrypt_api_key(&XorProtector)
                .unwrap()
                .as_deref(),
            Some("sk-rotated-secret")
        );

        let mut clear = update.clone();
        clear.clear_api_key = true;
        let cleared = gateway.update_ai_provider(&created.id, clear).unwrap();
        assert!(!cleared.has_api_key);
        assert!(load_provider(&db, &created.id)
            .unwrap()
            .unwrap()
            .api_key_ciphertext
            .is_none());

        // Validation boundaries.
        for bad in [
            {
                let mut input = provider_input("", "https://api.example.test");
                input.name = "  ".into();
                input
            },
            provider_input("Bad URL", "ftp://api.example.test"),
            provider_input("Embedded secret", "https://user:pass@api.example.test/v1"),
            {
                let mut input = provider_input("Bad timeout", "https://api.example.test");
                input.timeout_seconds = 0;
                input
            },
            {
                let mut input = provider_input("Both", "https://api.example.test");
                input.api_key = Some("sk-both".into());
                input.clear_api_key = true;
                input
            },
        ] {
            assert_eq!(
                gateway.create_ai_provider(bad).unwrap_err().code,
                AiGatewayErrorCode::Validation
            );
        }
        let mut bad_model = provider_input("Models", "https://api.example.test");
        bad_model.models = vec!["  ".into()];
        assert_eq!(
            gateway.create_ai_provider(bad_model).unwrap_err().code,
            AiGatewayErrorCode::Validation
        );

        // DPAPI unavailable fails closed and never writes plaintext.
        let failing = AiGateway::with_options(
            db.clone(),
            Arc::new(TestClock::new()),
            transport.clone(),
            Arc::new(FailingProtector),
            AiGatewayOptions::default(),
        );
        let mut with_key = provider_input("No DPAPI", "https://api.example.test");
        with_key.api_key = Some("sk-must-not-store".into());
        let error = failing.create_ai_provider(with_key).unwrap_err();
        assert_eq!(error.code, AiGatewayErrorCode::CredentialUnavailable);
        assert_eq!(error.detail.as_deref(), Some("credential_unavailable"));
        let count = db
            .read_json("SELECT COUNT(*) AS n FROM ai_providers WHERE name = 'No DPAPI'", &[])
            .unwrap();
        assert_eq!(count[0]["n"], 0);
        let mut failing_update = update.clone();
        failing_update.api_key = Some("sk-cannot-protect".into());
        assert_eq!(
            failing
                .update_ai_provider(&created.id, failing_update)
                .unwrap_err()
                .code,
            AiGatewayErrorCode::CredentialUnavailable
        );
        // Previously cleared key stays cleared after failed update.
        assert!(load_provider(&db, &created.id)
            .unwrap()
            .unwrap()
            .api_key_ciphertext
            .is_none());

        // Referenced providers cannot be deleted; deleting the route frees it.
        let provider = add_provider(&gateway, "Used", "https://api.example.test/v1", None);
        let route = add_route(&gateway, "fast", vec![(&provider.id, "gpt-4o-mini")]);
        let conflict = gateway.delete_ai_provider(&provider.id).unwrap_err();
        assert_eq!(conflict.code, AiGatewayErrorCode::Conflict);
        assert_eq!(conflict.detail.as_deref(), Some("provider_in_use"));
        gateway.delete_ai_model_route(&route.id).unwrap();
        gateway.delete_ai_provider(&provider.id).unwrap();
        assert_eq!(
            gateway.get_ai_provider(&provider.id).unwrap_err().code,
            AiGatewayErrorCode::NotFound
        );
    }

    #[test]
    fn provider_connectivity_test_uses_injected_transport_and_sanitizes_key() {
        let transport = ScriptedTransport::new();
        let (gateway, _clock, _db) = setup(transport.clone());
        let key = "sk-connectivity-secret";
        let provider = add_provider(&gateway, "Local", "https://api.example.test/v1", Some(key));

        transport.push(Reply::Ok(
            200,
            json!({"object": "list", "data": [{"id": "gpt-4o-mini"}]}).to_string(),
        ));
        let result = gateway.test_ai_provider(&provider.id).unwrap();
        assert!(result.ok);
        assert_eq!(result.status_code, Some(200));
        assert!(result.error_summary.is_none());
        let calls = transport.calls();
        assert_eq!(calls[0].method, "GET");
        assert_eq!(calls[0].url, "https://api.example.test/v1/models");
        assert!(calls[0]
            .headers
            .iter()
            .any(|(name, value)| name == "Authorization" && value == &format!("Bearer {key}")));

        transport.push(Reply::Ok(500, "upstream failed".into()));
        let failed = gateway.test_ai_provider(&provider.id).unwrap();
        assert!(!failed.ok);
        assert_eq!(failed.status_code, Some(500));

        transport.push(Reply::Timeout);
        let timeout = gateway.test_ai_provider(&provider.id).unwrap();
        assert!(!timeout.ok);
        assert_eq!(timeout.status_code, None);
        let summary = timeout.error_summary.unwrap();
        assert!(summary.contains("timed out"));
        assert!(!summary.contains(key));

        assert_eq!(
            gateway.test_ai_provider("missing").unwrap_err().code,
            AiGatewayErrorCode::NotFound
        );
    }

    // -- Model routes / policies -------------------------------------------

    #[test]
    fn model_routes_validate_alias_targets_and_preserve_fallback_order() {
        let transport = ScriptedTransport::new();
        let (gateway, _clock, _db) = setup(transport);
        let primary = add_provider(&gateway, "Primary", "https://primary.example.test/v1", None);
        let backup = add_provider(&gateway, "Backup", "https://backup.example.test/v1", None);

        let route = add_route(
            &gateway,
            "fast",
            vec![(&primary.id, "gpt-4o-mini"), (&backup.id, "qwen-fast")],
        );
        assert_eq!(route.alias, "fast");
        assert_eq!(route.targets.len(), 2);
        assert_eq!(route.targets[0].provider_id, primary.id);
        assert_eq!(route.targets[1].model, "qwen-fast");
        assert_eq!(
            gateway.resolve_model_route("fast").unwrap().targets,
            route.targets
        );

        let duplicate = gateway
            .create_ai_model_route(ModelRouteInput {
                alias: "fast".into(),
                enabled: true,
                targets: vec![ModelTarget {
                    provider_id: primary.id.clone(),
                    model: "other".into(),
                }],
            })
            .unwrap_err();
        assert_eq!(duplicate.code, AiGatewayErrorCode::Conflict);
        assert_eq!(duplicate.detail.as_deref(), Some("alias_exists"));

        for (alias, targets) in [
            ("Bad Alias", vec![ModelTarget { provider_id: primary.id.clone(), model: "m".into() }]),
            ("1bad", vec![ModelTarget { provider_id: primary.id.clone(), model: "m".into() }]),
            ("empty", Vec::new()),
            ("unknown", vec![ModelTarget { provider_id: "missing".into(), model: "m".into() }]),
            (
                "duplicate",
                vec![
                    ModelTarget { provider_id: primary.id.clone(), model: "m".into() },
                    ModelTarget { provider_id: primary.id.clone(), model: "m".into() },
                ],
            ),
            ("no-model", vec![ModelTarget { provider_id: primary.id.clone(), model: " ".into() }]),
        ] {
            let error = gateway
                .create_ai_model_route(ModelRouteInput {
                    alias: alias.into(),
                    enabled: true,
                    targets,
                })
                .unwrap_err();
            assert_eq!(error.code, AiGatewayErrorCode::Validation, "alias {alias}");
        }

        let updated = gateway
            .update_ai_model_route(
                &route.id,
                ModelRouteInput {
                    alias: "smart".into(),
                    enabled: false,
                    targets: vec![ModelTarget {
                        provider_id: backup.id.clone(),
                        model: "smart-model".into(),
                    }],
                },
            )
            .unwrap();
        assert_eq!(updated.alias, "smart");
        assert!(!updated.enabled);
        assert_eq!(updated.created_at, route.created_at);
        assert_eq!(
            gateway.resolve_model_route("smart").unwrap_err().code,
            AiGatewayErrorCode::NotFound
        );
        assert_eq!(
            gateway.resolve_model_route("fast").unwrap_err().code,
            AiGatewayErrorCode::NotFound
        );
        gateway.delete_ai_model_route(&route.id).unwrap();
        assert_eq!(
            gateway.get_ai_model_route(&route.id).unwrap_err().code,
            AiGatewayErrorCode::NotFound
        );
    }

    #[test]
    fn script_ai_policy_validates_and_persists_quota_configuration() {
        let transport = ScriptedTransport::new();
        let (gateway, _clock, db) = setup(transport);
        insert_registration(&db, "reg-task", "task");

        assert_eq!(
            gateway.get_script_ai_policy("reg-task").unwrap(),
            None
        );
        let mut policy = ScriptAiPolicy::disabled("reg-task");
        policy.enabled = true;
        policy.allowed_models = vec!["fast".into(), "smart".into(), "fast".into()];
        policy.default_model = Some("fast".into());
        policy.max_concurrent_streams = 2;
        policy.rpm_limit = 60;
        policy.daily_request_limit = 100;
        policy.daily_token_limit = 50_000;
        policy.max_tokens_per_request = 2048;
        let saved = gateway.save_script_ai_policy(policy).unwrap();
        assert_eq!(saved.allowed_models, vec!["fast", "smart"]);
        assert_eq!(saved.default_model.as_deref(), Some("fast"));
        assert!(!saved.updated_at.is_empty());
        let loaded = gateway.get_script_ai_policy("reg-task").unwrap().unwrap();
        assert_eq!(loaded, saved);

        for invalid in [
            ScriptAiPolicy {
                enabled: true,
                allowed_models: Vec::new(),
                ..ScriptAiPolicy::disabled("reg-task")
            },
            ScriptAiPolicy {
                enabled: true,
                allowed_models: vec!["fast".into()],
                default_model: Some("smart".into()),
                ..ScriptAiPolicy::disabled("reg-task")
            },
            ScriptAiPolicy {
                allowed_models: vec!["Bad Model".into()],
                ..ScriptAiPolicy::disabled("reg-task")
            },
            ScriptAiPolicy {
                max_concurrent_streams: 0,
                ..ScriptAiPolicy::disabled("reg-task")
            },
            ScriptAiPolicy {
                max_tokens_per_request: 0,
                ..ScriptAiPolicy::disabled("reg-task")
            },
        ] {
            assert_eq!(
                gateway.save_script_ai_policy(invalid).unwrap_err().code,
                AiGatewayErrorCode::Validation
            );
        }
        assert_eq!(
            gateway
                .save_script_ai_policy(ScriptAiPolicy::disabled("missing"))
                .unwrap_err()
                .code,
            AiGatewayErrorCode::NotFound
        );
        gateway.delete_script_ai_policy("reg-task").unwrap();
        assert_eq!(gateway.get_script_ai_policy("reg-task").unwrap(), None);
    }

    // -- External callers / permissions ------------------------------------

    #[test]
    fn external_caller_token_lifecycle_and_capability_permissions() {
        let transport = ScriptedTransport::new();
        let (gateway, _clock, db) = setup(transport);
        insert_registration(&db, "reg-task", "task");
        insert_registration(&db, "reg-plugin", "plugin");

        let mut input = ExternalCallerInput::new("QQ Bot");
        input.allowed_models = vec!["fast".into()];
        input.default_model = Some("fast".into());
        input.control_rpm_limit = 60;
        let created = gateway.create_external_caller(input.clone()).unwrap();
        let token = created.token.clone();
        let caller_id = created.caller.id.clone();
        assert!(token.starts_with("pmx_"));
        assert_eq!(created.caller.token_prefix, token.chars().take(12).collect::<String>());
        assert!(created.caller.has_token);
        assert!(created.caller.credentials_redacted);
        assert!(!serde_json::to_string(&created.caller).unwrap().contains(&token));

        let rows = db
            .read_json(
                "SELECT COALESCE(token_hash, '') AS hash, token_prefix FROM external_callers WHERE id = ?1",
                &[&caller_id],
            )
            .unwrap();
        assert_eq!(rows[0]["hash"].as_str().unwrap(), sha256_hex(&token));
        assert_ne!(rows[0]["hash"].as_str().unwrap(), token);
        assert!(!rows[0]["hash"].as_str().unwrap().contains(&token));

        let principal = gateway
            .authenticate_bearer(&token, GatewayEntryType::AiProxy)
            .unwrap();
        assert_eq!(
            principal,
            GatewayPrincipal::ExternalCaller {
                caller_id: caller_id.clone()
            }
        );
        let caller = gateway.get_external_caller(&caller_id).unwrap();
        assert!(caller.last_active_at.is_some());
        assert_eq!(
            gateway
                .authenticate_bearer("pmx_wrong", GatewayEntryType::AiProxy)
                .unwrap_err()
                .detail
                .as_deref(),
            Some("invalid_token")
        );

        // Update preserves the token; rotation invalidates the old token.
        let mut update = input.clone();
        update.name = "QQ Bot Renamed".into();
        update.control_rpm_limit = 120;
        let updated = gateway.update_external_caller(&caller_id, update).unwrap();
        assert_eq!(updated.name, "QQ Bot Renamed");
        assert_eq!(updated.control_rpm_limit, 120);
        assert!(updated.has_token);
        gateway
            .authenticate_bearer(&token, GatewayEntryType::Mcp)
            .unwrap();

        let rotated = gateway.rotate_external_caller_token(&caller_id).unwrap();
        assert_ne!(rotated.token, token);
        assert!(rotated.caller.has_token);
        assert_eq!(
            gateway
                .authenticate_bearer(&token, GatewayEntryType::AiProxy)
                .unwrap_err()
                .detail
                .as_deref(),
            Some("invalid_token")
        );
        gateway
            .authenticate_bearer(&rotated.token, GatewayEntryType::AiProxy)
            .unwrap();

        // Disable/revoke/delete all invalidate authentication.
        gateway.set_external_caller_enabled(&caller_id, false).unwrap();
        assert_eq!(
            gateway
                .authenticate_bearer(&rotated.token, GatewayEntryType::AiProxy)
                .unwrap_err()
                .detail
                .as_deref(),
            Some("caller_disabled")
        );
        gateway.set_external_caller_enabled(&caller_id, true).unwrap();
        gateway
            .authenticate_bearer(&rotated.token, GatewayEntryType::AiProxy)
            .unwrap();
        let revoked = gateway.revoke_external_caller_token(&caller_id).unwrap();
        assert!(!revoked.has_token);
        assert_eq!(revoked.token_prefix, "");
        assert_eq!(
            gateway
                .authenticate_bearer(&rotated.token, GatewayEntryType::AiProxy)
                .unwrap_err()
                .detail
                .as_deref(),
            Some("invalid_token")
        );

        // Default deny, explicit grants per registration, delete cascade.
        assert!(!gateway
            .has_script_permission(
                PrincipalType::ExternalCaller,
                &caller_id,
                "reg-task",
                GatewayCapability::Read
            )
            .unwrap());
        let permission = gateway
            .set_caller_script_permission(CallerScriptPermissionInput {
                principal_type: PrincipalType::ExternalCaller,
                principal_id: caller_id.clone(),
                registration_id: "reg-task".into(),
                read: true,
                trigger: true,
                stop: false,
            })
            .unwrap();
        assert!(permission.read && permission.trigger && !permission.stop);
        assert!(gateway
            .has_script_permission(
                PrincipalType::ExternalCaller,
                &caller_id,
                "reg-task",
                GatewayCapability::Trigger
            )
            .unwrap());
        assert!(!gateway
            .has_script_permission(
                PrincipalType::ExternalCaller,
                &caller_id,
                "reg-task",
                GatewayCapability::Stop
            )
            .unwrap());
        let permissions = gateway
            .list_caller_script_permissions(PrincipalType::ExternalCaller, &caller_id)
            .unwrap();
        assert_eq!(permissions.len(), 1);
        assert_eq!(permissions[0].registration_id, "reg-task");

        // Plugin principals and unknown ids.
        let plugin_permission = gateway
            .set_caller_script_permission(CallerScriptPermissionInput {
                principal_type: PrincipalType::Plugin,
                principal_id: "reg-plugin".into(),
                registration_id: "reg-task".into(),
                read: true,
                trigger: false,
                stop: false,
            })
            .unwrap();
        assert_eq!(plugin_permission.principal_type, PrincipalType::Plugin);
        assert_eq!(
            gateway
                .set_caller_script_permission(CallerScriptPermissionInput {
                    principal_type: PrincipalType::ExternalCaller,
                    principal_id: "missing".into(),
                    registration_id: "reg-task".into(),
                    read: true,
                    trigger: false,
                    stop: false,
                })
                .unwrap_err()
                .code,
            AiGatewayErrorCode::NotFound
        );
        gateway
            .delete_caller_script_permission(
                PrincipalType::ExternalCaller,
                &caller_id,
                "reg-task",
            )
            .unwrap();
        assert!(gateway
            .list_caller_script_permissions(PrincipalType::ExternalCaller, &caller_id)
            .unwrap()
            .is_empty());
        gateway
            .set_caller_script_permission(CallerScriptPermissionInput {
                principal_type: PrincipalType::ExternalCaller,
                principal_id: caller_id.clone(),
                registration_id: "reg-task".into(),
                read: true,
                trigger: true,
                stop: true,
            })
            .unwrap();
        gateway.delete_external_caller(&caller_id).unwrap();
        let remaining: i64 = db
            .read_json(
                "SELECT COUNT(*) AS n FROM caller_script_permissions
                 WHERE principal_type = 'external_caller' AND principal_id = ?1",
                &[&caller_id],
            )
            .unwrap()[0]["n"]
            .as_i64()
            .unwrap();
        assert_eq!(remaining, 0);
        assert_eq!(
            gateway.get_external_caller(&caller_id).unwrap_err().code,
            AiGatewayErrorCode::NotFound
        );

        // Validation.
        let mut bad = ExternalCallerInput::new("   ");
        bad.allowed_models = Vec::new();
        assert_eq!(
            gateway.create_external_caller(bad).unwrap_err().code,
            AiGatewayErrorCode::Validation
        );
        let mut bad_rpm = ExternalCallerInput::new("Bad RPM");
        bad_rpm.control_rpm_limit = 0;
        assert_eq!(
            gateway.create_external_caller(bad_rpm).unwrap_err().code,
            AiGatewayErrorCode::Validation
        );
        let mut bad_default = ExternalCallerInput::new("Bad default");
        bad_default.default_model = Some("fast".into());
        assert_eq!(
            gateway.create_external_caller(bad_default).unwrap_err().code,
            AiGatewayErrorCode::Validation
        );
    }

    #[test]
    fn external_caller_control_rpm_limit_is_shared_between_control_entries() {
        let transport = ScriptedTransport::new();
        let (gateway, _clock, db) = setup(transport.clone());
        let caller = gateway.create_external_caller(ExternalCallerInput::new("Bot")).unwrap();
        let mut update = ExternalCallerInput::new("Bot");
        update.control_rpm_limit = 2;
        gateway
            .update_external_caller(&caller.caller.id, update)
            .unwrap();

        gateway
            .authorize_control_entry(&caller.token, GatewayEntryType::HttpApi)
            .unwrap();
        gateway
            .authorize_control_entry(&caller.token, GatewayEntryType::Mcp)
            .unwrap();
        let limited = gateway
            .authorize_control_entry(&caller.token, GatewayEntryType::HttpApi)
            .unwrap_err();
        assert_eq!(limited.code, AiGatewayErrorCode::RateLimited);
        assert_eq!(limited.detail.as_deref(), Some("control_rpm_limit"));
        // The shared control bucket is exhausted for MCP too.
        assert_eq!(
            gateway
                .authorize_control_entry(&caller.token, GatewayEntryType::Mcp)
                .unwrap_err()
                .code,
            AiGatewayErrorCode::RateLimited
        );

        // Model proxy requests use their own model rpm bucket instead.
        insert_registration(&db, "reg-task", "task");
        let provider = add_provider(&gateway, "P", "https://p.example.test/v1", None);
        add_route(&gateway, "fast", vec![(&provider.id, "m")]);
        let mut caller_update = ExternalCallerInput::new("Bot");
        caller_update.allowed_models = vec!["fast".into()];
        gateway
            .update_external_caller(&caller.caller.id, caller_update)
            .unwrap();
        for _ in 0..3 {
            transport.push(ok_json("m", 1, 1, "ok"));
            let response = gateway.proxy_chat_completion(
                &caller.token,
                chat_request("fast", "hello", None, false),
            );
            assert_eq!(response.status_code, 200);
        }
    }

    // -- Run-scoped PM_AI_TOKEN / wiring helper ----------------------------

    #[test]
    fn run_tokens_are_scoped_lifetime_bound_revoked_and_never_persisted() {
        let transport = ScriptedTransport::new();
        let (gateway, clock, db) = setup(transport);
        insert_registration(&db, "reg-task", "task");

        let issued = gateway.issue_run_token("reg-task", "run-1").unwrap();
        assert!(issued.token.starts_with("pmai_"));
        assert_eq!(issued.token_hash, sha256_hex(&issued.token));
        assert_eq!(gateway.active_run_token_count(), 1);
        let principal = gateway
            .authenticate_bearer(&issued.token, GatewayEntryType::AiProxy)
            .unwrap();
        assert_eq!(
            principal,
            GatewayPrincipal::RunScoped {
                registration_id: "reg-task".into(),
                run_id: "run-1".into(),
            }
        );
        let scope_error = gateway
            .authenticate_bearer(&issued.token, GatewayEntryType::HttpApi)
            .unwrap_err();
        assert_eq!(scope_error.code, AiGatewayErrorCode::Forbidden);
        assert_eq!(scope_error.detail.as_deref(), Some("token_scope_forbidden"));
        assert_eq!(
            gateway
                .authorize_control_entry(&issued.token, GatewayEntryType::Mcp)
                .unwrap_err()
                .detail
                .as_deref(),
            Some("token_scope_forbidden")
        );

        // Process exit revokes the token immediately.
        assert_eq!(gateway.revoke_run("run-1"), 1);
        let revoked = gateway
            .authenticate_bearer(&issued.token, GatewayEntryType::AiProxy)
            .unwrap_err();
        assert_eq!(revoked.code, AiGatewayErrorCode::Unauthorized);
        assert_eq!(revoked.detail.as_deref(), Some("token_revoked"));
        assert_eq!(gateway.active_run_token_count(), 0);
        assert_eq!(gateway.revoke_run("run-1"), 0);

        // Lifetime expiry.
        let short = AiGatewayOptions {
            run_token_ttl: StdDuration::from_secs(30),
        };
        let (short_gateway, short_clock, _) =
            setup_with(ScriptedTransport::new(), Arc::new(XorProtector), short);
        let expiring = short_gateway.issue_run_token("reg-task", "run-expire").unwrap();
        assert_eq!(short_gateway.active_run_token_count(), 1);
        short_clock.advance(ChronoDuration::seconds(31));
        assert_eq!(short_gateway.active_run_token_count(), 0);
        let expired = short_gateway
            .authenticate_bearer(&expiring.token, GatewayEntryType::AiProxy)
            .unwrap_err();
        assert_eq!(expired.detail.as_deref(), Some("token_expired"));

        // Revoke by registration and app shutdown.
        let token_a = gateway.issue_run_token("reg-task", "run-a").unwrap();
        let token_b = gateway.issue_run_token("reg-task", "run-b").unwrap();
        assert_eq!(gateway.active_run_token_count(), 2);
        assert_eq!(gateway.revoke_registration("reg-task"), 2);
        assert_eq!(gateway.active_run_token_count(), 0);
        let token_c = gateway.issue_run_token("reg-task", "run-c").unwrap();
        assert_eq!(gateway.active_run_token_count(), 1);
        assert_eq!(gateway.revoke_all_run_tokens(), 1);
        assert_eq!(gateway.active_run_token_count(), 0);
        for token in [&token_a, &token_b, &token_c] {
            assert_eq!(
                gateway
                    .authenticate_bearer(&token.token, GatewayEntryType::AiProxy)
                    .unwrap_err()
                    .detail
                    .as_deref(),
                Some("token_revoked")
            );
        }
        let _ = clock;

        // Token material is never in the database/export.
        let export = ConfigService::new(&db).export_config().unwrap().to_string();
        assert!(!export.contains(&issued.token));
        assert!(!export.contains(&issued.token_hash));
    }

    #[test]
    fn prepare_run_gateway_gates_on_gateway_settings_manifest_and_policy() {
        let transport = ScriptedTransport::new();
        let (gateway, _clock, db) = setup(transport);
        insert_registration(&db, "reg-task", "task");

        assert_eq!(gateway.get_gateway_settings().unwrap(), GatewaySettings::default());
        enable_policy(&gateway, "reg-task", vec!["fast", "smart"], 1024);
        // Gateway disabled by default.
        assert!(gateway.prepare_run_gateway("reg-task", "run-1", true).is_none());

        let settings = gateway
            .update_gateway_settings(GatewaySettings {
                enabled: true,
                auto_start: true,
                port: 18080,
                listen_host: "127.0.0.1".into(),
            })
            .unwrap();
        assert_eq!(gateway.get_gateway_settings().unwrap(), settings);
        assert!(gateway.prepare_run_gateway("reg-task", "run-1", false).is_none());
        assert!(gateway.prepare_run_gateway("unknown", "run-1", true).is_none());

        let prepared = gateway.prepare_run_gateway("reg-task", "run-1", true).unwrap();
        assert_eq!(prepared.context.base_url, "http://127.0.0.1:18080/v1");
        assert_eq!(prepared.context.default_model.as_deref(), Some("fast"));
        assert_eq!(prepared.context.allowed_models, vec!["fast", "smart"]);
        assert_eq!(prepared.context.token.as_deref(), Some(prepared.token.token.as_str()));
        assert_eq!(gateway.active_run_token_count(), 1);
        // Context JSON never carries the token itself.
        let context_json = json!({
            "baseUrl": prepared.context.base_url,
            "defaultModel": prepared.context.default_model,
            "allowedModels": prepared.context.allowed_models,
        })
        .to_string();
        assert!(!context_json.contains(&prepared.token.token));
        // Re-preparing the same run replaces the previous lease.
        let reissued = gateway.prepare_run_gateway("reg-task", "run-1", true).unwrap();
        assert_eq!(gateway.active_run_token_count(), 1);
        assert_eq!(
            gateway
                .authenticate_bearer(&prepared.token.token, GatewayEntryType::AiProxy)
                .unwrap_err()
                .detail
                .as_deref(),
            Some("token_revoked")
        );
        gateway
            .authenticate_bearer(&reissued.token.token, GatewayEntryType::AiProxy)
            .unwrap();

        gateway
            .update_gateway_settings(GatewaySettings {
                enabled: false,
                ..settings
            })
            .unwrap();
        assert!(gateway.prepare_run_gateway("reg-task", "run-2", true).is_none());
        // Policy disabled also removes injection.
        gateway
            .update_gateway_settings(GatewaySettings {
                enabled: true,
                ..gateway.get_gateway_settings().unwrap()
            })
            .unwrap();
        let mut policy = gateway.get_script_ai_policy("reg-task").unwrap().unwrap();
        policy.enabled = false;
        gateway.save_script_ai_policy(policy).unwrap();
        assert!(gateway.prepare_run_gateway("reg-task", "run-3", true).is_none());
    }

    #[test]
    fn gateway_settings_validate_loopback_and_port_range_and_report_status() {
        let transport = ScriptedTransport::new();
        let (gateway, clock, _db) = setup(transport);
        let default = gateway.get_gateway_settings().unwrap();
        assert!(!default.enabled);
        assert!(!default.auto_start);
        assert_eq!(default.port, 17890);
        assert_eq!(default.listen_host, "127.0.0.1");
        let status = gateway.get_gateway_status().unwrap();
        assert_eq!(status.listen_address, "127.0.0.1:17890");
        assert!(!status.circuit_broken);
        assert!(status.circuit_principals.is_empty());

        let invalid_ports = [1023u16, 0, 65535];
        for port in [1023u16, 0] {
            assert_eq!(
                gateway
                    .update_gateway_settings(GatewaySettings {
                        port,
                        ..GatewaySettings::default()
                    })
                    .unwrap_err()
                    .code,
                AiGatewayErrorCode::Validation
            );
        }
        let _ = invalid_ports;
        for host in ["0.0.0.0", "localhost", "192.168.1.5", ""] {
            assert_eq!(
                gateway
                    .update_gateway_settings(GatewaySettings {
                        listen_host: host.into(),
                        ..GatewaySettings::default()
                    })
                    .unwrap_err()
                    .code,
                AiGatewayErrorCode::Validation
            );
        }
        let token = gateway.issue_run_token("reg", "run").unwrap();
        let status = gateway.get_gateway_status().unwrap();
        assert_eq!(status.active_run_tokens, 1);
        let _ = (token, clock);
    }

    // -- Proxy: model resolution / auth / limits / failover ----------------

    fn proxy_fixture() -> (AiGateway, Arc<TestClock>, Arc<Database>, Arc<ScriptedTransport>, String, String) {
        let transport = ScriptedTransport::new();
        let (gateway, clock, db) = setup(transport.clone());
        insert_registration(&db, "reg-task", "task");
        let provider = add_provider(
            &gateway,
            "Primary",
            "https://primary.example.test/v1",
            Some("sk-upstream-provider-key"),
        );
        add_route(&gateway, "fast", vec![(&provider.id, "gpt-4o-mini")]);
        add_route(&gateway, "ghost-allowed", vec![(&provider.id, "ghost")]);
        enable_policy(
            &gateway,
            "reg-task",
            vec!["fast", "ghost-allowed", "ghost-missing"],
            100,
        );
        let run_token = gateway.issue_run_token("reg-task", "run-1").unwrap().token;
        (gateway, clock, db, transport, run_token, provider.id)
    }

    #[test]
    fn proxy_authenticates_authorizes_and_audits_without_prompt_or_secrets() {
        let (gateway, _clock, db, transport, token, _provider_id) = proxy_fixture();
        let secret_prompt = "TOP-SECRET-USER-PROMPT-MARKER";
        let secret_completion = "PRIVATE-COMPLETION-TEXT";

        // Invalid bearer token.
        let unauth = gateway.proxy_chat_completion(
            "not-a-valid-token",
            chat_request("fast", secret_prompt, None, false),
        );
        assert_eq!(unauth.status_code, 401);
        assert_eq!(unauth.error_code.as_deref(), Some("invalid_token"));

        // Model not in whitelist -> 403.
        let forbidden = gateway.proxy_chat_completion(
            &token,
            chat_request("smart", secret_prompt, None, false),
        );
        assert_eq!(forbidden.status_code, 403);
        assert_eq!(forbidden.error_code.as_deref(), Some("model_forbidden"));

        // max_tokens above policy limit -> 400 and no upstream call.
        let too_many = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", secret_prompt, Some(101), false),
        );
        assert_eq!(too_many.status_code, 400);
        assert_eq!(too_many.error_code.as_deref(), Some("max_tokens_exceeded"));
        assert!(too_many.body.contains("max_tokens_exceeded"));
        let zero = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", secret_prompt, Some(0), false),
        );
        assert_eq!(zero.status_code, 400);
        assert_eq!(transport.call_count(), 0);

        // Allowed alias without a configured route -> 404.
        let ghost = gateway.proxy_chat_completion(
            &token,
            chat_request("ghost-missing", secret_prompt, None, false),
        );
        assert_eq!(ghost.status_code, 404);
        assert_eq!(ghost.error_code.as_deref(), Some("model_not_found"));

        // Successful upstream call with usage accounting.
        transport.push(ok_json("gpt-4o-mini", 11, 13, secret_completion));
        let ok = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", secret_prompt, None, false),
        );
        assert_eq!(ok.status_code, 200);
        assert_eq!(ok.upstream_provider.as_deref(), Some("Primary"));
        assert_eq!(ok.upstream_model.as_deref(), Some("gpt-4o-mini"));
        assert_eq!(ok.input_tokens, Some(11));
        assert_eq!(ok.output_tokens, Some(13));
        assert!(ok.audit_id.is_some());
        let body = ok.json_body().unwrap();
        assert_eq!(body["choices"][0]["message"]["content"], secret_completion);
        let calls = transport.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].url, "https://primary.example.test/v1/chat/completions");
        assert!(calls[0]
            .headers
            .iter()
            .any(|(name, value)| name == "Authorization" && value == "Bearer sk-upstream-provider-key"));
        let sent: Value = serde_json::from_slice(&calls[0].body).unwrap();
        assert_eq!(sent["model"], "gpt-4o-mini");
        assert_eq!(sent["messages"][1]["content"], secret_prompt);

        let records = gateway
            .list_gateway_audit(GatewayAuditQuery::default())
            .unwrap();
        assert_eq!(records.len(), 6);
        let success = records
            .iter()
            .find(|record| record.status_code == 200)
            .unwrap();
        assert_eq!(success.principal_type, AuditPrincipalType::RunScopedScript);
        assert_eq!(success.principal_id, "reg-task");
        assert_eq!(success.entry_type, GatewayEntryType::AiProxy);
        assert_eq!(success.action, ACTION_CHAT_COMPLETIONS);
        assert_eq!(success.target_model.as_deref(), Some("fast"));
        assert_eq!(success.target_registration_id.as_deref(), Some("reg-task"));
        assert_eq!(success.upstream_provider.as_deref(), Some("Primary"));
        assert_eq!(success.upstream_model.as_deref(), Some("gpt-4o-mini"));
        assert_eq!(success.input_tokens, Some(11));
        assert_eq!(success.output_tokens, Some(13));
        assert_eq!(success.error_code, None);
        let all_text = all_ledger_text(&db);
        assert!(!all_text.contains(secret_prompt));
        assert!(!all_text.contains(secret_completion));
        assert!(!all_text.contains("sk-upstream-provider-key"));
        assert!(!all_text.contains(&token));
        let exported = ConfigService::new(&db).export_config().unwrap().to_string();
        assert!(!exported.contains("sk-upstream-provider-key"));
        assert!(!exported.contains(&token));
    }

    #[test]
    fn proxy_streams_add_usage_option_failover_on_retryable_errors_only() {
        let transport = ScriptedTransport::new();
        let (gateway, _clock, db) = setup(transport.clone());
        insert_registration(&db, "reg-task", "task");
        let primary = add_provider(&gateway, "Primary", "https://primary.example.test/v1", None);
        let backup = add_provider(&gateway, "Backup", "https://backup.example.test/v1", None);
        add_route(
            &gateway,
            "fast",
            vec![(&primary.id, "primary-model"), (&backup.id, "backup-model")],
        );
        enable_policy(&gateway, "reg-task", vec!["fast"], 128);
        let token = gateway.issue_run_token("reg-task", "run-stream").unwrap().token;

        // Primary 500 -> fallback SSE success with usage.
        transport.push(Reply::Ok(500, "primary down".into()));
        transport.push(sse_with_usage("hello", 7, 5));
        let response = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "stream please", None, true),
        );
        assert_eq!(response.status_code, 200);
        assert!(response.streamed);
        assert_eq!(response.content_type, "text/event-stream");
        assert_eq!(response.upstream_provider.as_deref(), Some("Backup"));
        assert_eq!(response.upstream_model.as_deref(), Some("backup-model"));
        assert_eq!(response.input_tokens, Some(7));
        assert_eq!(response.output_tokens, Some(5));
        let calls = transport.calls();
        assert_eq!(calls.len(), 2);
        let first: Value = serde_json::from_slice(&calls[0].body).unwrap();
        assert_eq!(first["model"], "primary-model");
        assert_eq!(first["stream"], true);
        assert_eq!(first["stream_options"]["include_usage"], true);
        let second: Value = serde_json::from_slice(&calls[1].body).unwrap();
        assert_eq!(second["model"], "backup-model");

        // 200 with no valid SSE chunk before any data -> fallback allowed.
        transport.push(Reply::Ok(200, "not sse".into()));
        transport.push(sse_with_usage("ok", 3, 2));
        let response = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "stream again", None, true),
        );
        assert_eq!(response.status_code, 200);
        assert_eq!(response.upstream_provider.as_deref(), Some("Backup"));

        // Timeout then 429 then connection error -> 502 after all targets.
        transport.push(Reply::Timeout);
        transport.push(Reply::Ok(429, "busy".into()));
        let response = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "fail over", None, true),
        );
        assert_eq!(response.status_code, 502);
        assert_eq!(response.error_code.as_deref(), Some("upstream_unavailable"));
        assert!(response.upstream_provider.is_none());

        // 400 is not retried against fallback.
        let calls_before = transport.call_count();
        transport.push(Reply::Ok(400, "bad request".into()));
        let response = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "bad", None, true),
        );
        assert_eq!(response.status_code, 400);
        assert_eq!(response.error_code.as_deref(), Some("upstream_rejected"));
        assert_eq!(transport.call_count(), calls_before + 1);
        assert_eq!(response.upstream_provider.as_deref(), Some("Primary"));

        // Stream without usage falls back to estimate + pre-reserved max_tokens.
        transport.push(Reply::Ok(
            200,
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n".into(),
        ));
        let response = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "hello", Some(40), true),
        );
        assert_eq!(response.status_code, 200);
        assert_eq!(response.output_tokens, Some(40));
        assert!(response.input_tokens.unwrap() > 0);
    }

    #[test]
    fn proxy_quota_limits_return_429_and_daily_circuit_alerts_once_per_day() {
        let transport = ScriptedTransport::new();
        let (gateway, clock, db) = setup(transport.clone());
        insert_registration(&db, "reg-task", "task");
        let provider = add_provider(&gateway, "P", "https://p.example.test/v1", None);
        add_route(&gateway, "fast", vec![(&provider.id, "m")]);
        let events: Arc<Mutex<Vec<NotificationEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let captured = events.clone();
        let sink: Arc<dyn GatewayNotificationSink> =
            Arc::new(move |event| captured.lock().unwrap().push(event));
        gateway.set_notification_sink(sink);
        let token = gateway.issue_run_token("reg-task", "run-quota").unwrap().token;

        // RPM limit: first two admitted, third 429 without circuit warning.
        let mut policy = enable_policy(&gateway, "reg-task", vec!["fast"], 100);
        policy.rpm_limit = 2;
        policy.daily_request_limit = 100;
        policy.daily_token_limit = 0;
        gateway.save_script_ai_policy(policy.clone()).unwrap();
        for _ in 0..2 {
            transport.push(ok_json("m", 1, 1, "ok"));
            assert_eq!(
                gateway.proxy_chat_completion(&token, chat_request("fast", "hi", None, false)).status_code,
                200
            );
        }
        let rpm_limited = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "hi", None, false),
        );
        assert_eq!(rpm_limited.status_code, 429);
        assert_eq!(rpm_limited.error_code.as_deref(), Some("rpm_limit"));
        assert!(events.lock().unwrap().is_empty());
        assert!(!gateway.get_gateway_status().unwrap().circuit_broken);

        // Advance past the RPM window; daily request limit = 3 remains.
        clock.advance(ChronoDuration::seconds(61));
        let mut policy = gateway.get_script_ai_policy("reg-task").unwrap().unwrap();
        policy.rpm_limit = 0;
        policy.daily_request_limit = 3;
        gateway.save_script_ai_policy(policy).unwrap();
        transport.push(ok_json("m", 1, 1, "ok"));
        assert_eq!(
            gateway.proxy_chat_completion(&token, chat_request("fast", "hi", None, false)).status_code,
            200
        );
        // Third request is rejected and triggers the daily warning once.
        let limited = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "hi", None, false),
        );
        assert_eq!(limited.status_code, 429);
        assert_eq!(limited.error_code.as_deref(), Some("daily_request_limit"));
        let again = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "hi", None, false),
        );
        assert_eq!(again.status_code, 429);
        let warnings = events.lock().unwrap().clone();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].title.contains("circuit"));
        assert_eq!(warnings[0].level, NotificationLevel::Warning);
        assert_eq!(warnings[0].activation.entity_type, NotificationEntityType::Gateway);
        let status = gateway.get_gateway_status().unwrap();
        assert!(status.circuit_broken);
        assert_eq!(
            status.circuit_principals,
            vec!["registration:reg-task".to_string()]
        );
        assert!(!all_ledger_text(&db).contains("QUOTA-AUDIT-LEAK"));

        // Raising the quota clears the circuit; another breach can alert again.
        let mut raised = gateway.get_script_ai_policy("reg-task").unwrap().unwrap();
        raised.daily_request_limit = 5;
        gateway.save_script_ai_policy(raised).unwrap();
        assert!(!gateway.get_gateway_status().unwrap().circuit_broken);
        transport.push(ok_json("m", 1, 1, "ok"));
        transport.push(ok_json("m", 1, 1, "ok"));
        assert_eq!(
            gateway.proxy_chat_completion(&token, chat_request("fast", "hi", None, false)).status_code,
            200
        );
        assert_eq!(
            gateway.proxy_chat_completion(&token, chat_request("fast", "hi", None, false)).status_code,
            200
        );
        let breach_again = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "hi", None, false),
        );
        assert_eq!(breach_again.status_code, 429);
        assert_eq!(events.lock().unwrap().len(), 2);
        assert!(gateway.get_gateway_status().unwrap().circuit_broken);

        // Next local day resets the daily budget and alerts independently.
        // The run token TTL also elapsed, so a fresh run token is issued.
        clock.advance(ChronoDuration::hours(24));
        assert!(!gateway.get_gateway_status().unwrap().circuit_broken);
        let token = gateway.issue_run_token("reg-task", "run-quota-next").unwrap().token;
        let mut next_day_policy = gateway.get_script_ai_policy("reg-task").unwrap().unwrap();
        next_day_policy.daily_request_limit = 1;
        gateway.save_script_ai_policy(next_day_policy).unwrap();
        transport.push(ok_json("m", 1, 1, "ok"));
        assert_eq!(
            gateway.proxy_chat_completion(&token, chat_request("fast", "hi", None, false)).status_code,
            200
        );
        let next_day_limited = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "hi", None, false),
        );
        assert_eq!(next_day_limited.status_code, 429);
        assert_eq!(events.lock().unwrap().len(), 3);

        // Daily token budget rejects before forwarding when reservation exceeds it.
        let transport2 = ScriptedTransport::new();
        let (gateway2, _clock2, db2) = setup(transport2.clone());
        insert_registration(&db2, "reg-task", "task");
        let provider2 = add_provider(&gateway2, "P", "https://p.example.test/v1", None);
        add_route(&gateway2, "fast", vec![(&provider2.id, "m")]);
        let events2: Arc<Mutex<Vec<NotificationEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let captured2 = events2.clone();
        gateway2.set_notification_sink(Arc::new(move |event| captured2.lock().unwrap().push(event)));
        let token2 = gateway2.issue_run_token("reg-task", "run-token-quota").unwrap().token;
        let mut token_policy = enable_policy(&gateway2, "reg-task", vec!["fast"], 100);
        token_policy.daily_token_limit = 50;
        gateway2.save_script_ai_policy(token_policy).unwrap();
        let rejected = gateway2.proxy_chat_completion(
            &token2,
            chat_request("fast", "hello", None, false),
        );
        assert_eq!(rejected.status_code, 429);
        assert_eq!(rejected.error_code.as_deref(), Some("daily_token_limit"));
        assert_eq!(transport2.call_count(), 0);
        assert_eq!(events2.lock().unwrap().len(), 1);
        assert!(gateway2.get_gateway_status().unwrap().circuit_broken);
    }

    #[test]
    fn proxy_concurrency_limit_is_429_and_releases_when_stream_finishes() {
        struct BlockingTransport {
            calls: AtomicUsize,
            started: Mutex<Option<mpsc::Sender<()>>>,
            release: Mutex<Option<mpsc::Receiver<()>>>,
        }
        impl HttpTransport for BlockingTransport {
            fn send(&self, _request: &HttpRequest) -> Result<HttpResponse, TransportError> {
                let call = self.calls.fetch_add(1, Ordering::SeqCst);
                if call == 0 {
                    if let Some(started) = self.started.lock().unwrap().take() {
                        let _ = started.send(());
                    }
                    if let Some(release) = self.release.lock().unwrap().take() {
                        let _ = release.recv();
                    }
                }
                Ok(HttpResponse {
                    status: 200,
                    body: "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1}}\n\ndata: [DONE]\n\n".to_string(),
                })
            }
        }
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let transport = Arc::new(BlockingTransport {
            calls: AtomicUsize::new(0),
            started: Mutex::new(Some(started_tx)),
            release: Mutex::new(Some(release_rx)),
        });
        let db = Arc::new(Database::open_in_memory().unwrap());
        let clock = Arc::new(TestClock::new());
        let transport_dyn: Arc<dyn HttpTransport> = transport.clone();
        let gateway = AiGateway::new(
            db.clone(),
            clock.clone(),
            transport_dyn,
            Arc::new(XorProtector),
        );
        insert_registration(&db, "reg-task", "task");
        let provider = add_provider(&gateway, "P", "https://p.example.test/v1", None);
        add_route(&gateway, "fast", vec![(&provider.id, "m")]);
        let mut policy = enable_policy(&gateway, "reg-task", vec!["fast"], 100);
        policy.max_concurrent_streams = 1;
        policy.rpm_limit = 0;
        gateway.save_script_ai_policy(policy).unwrap();
        let token = gateway.issue_run_token("reg-task", "run-concurrency").unwrap().token;

        let worker_gateway = gateway.clone();
        let worker_token = token.clone();
        let handle = std::thread::spawn(move || {
            worker_gateway.proxy_chat_completion(
                &worker_token,
                chat_request("fast", "hold stream", None, true),
            )
        });
        started_rx
            .recv_timeout(StdDuration::from_secs(5))
            .expect("first request reached upstream");
        let limited = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "second concurrent", None, false),
        );
        assert_eq!(limited.status_code, 429);
        assert_eq!(limited.error_code.as_deref(), Some("concurrency_limit"));
        assert_eq!(transport.calls.load(Ordering::SeqCst), 1);

        release_tx.send(()).unwrap();
        let first = handle.join().unwrap();
        assert_eq!(first.status_code, 200);
        // Concurrency slot was released; a new request succeeds.
        let next = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "after release", None, false),
        );
        assert_eq!(next.status_code, 200);
        assert_eq!(transport.calls.load(Ordering::SeqCst), 2);

        // Concurrency 429 does not trip the daily circuit warning.
        let audit = gateway.list_gateway_audit(GatewayAuditQuery::default()).unwrap();
        assert!(audit
            .iter()
            .any(|record| record.status_code == 429 && record.error_code.as_deref() == Some("concurrency_limit")));
    }

    #[test]
    fn external_caller_uses_its_own_model_policy_and_403_when_empty() {
        let transport = ScriptedTransport::new();
        let (gateway, _clock, db) = setup(transport.clone());
        insert_registration(&db, "reg-task", "task");
        let provider = add_provider(&gateway, "P", "https://p.example.test/v1", None);
        add_route(&gateway, "fast", vec![(&provider.id, "m")]);
        let caller = gateway.create_external_caller(ExternalCallerInput::new("Bot")).unwrap();
        // Default deny: empty allowed models -> 403.
        let denied = gateway.proxy_chat_completion(
            &caller.token,
            chat_request("fast", "hello", None, false),
        );
        assert_eq!(denied.status_code, 403);
        assert_eq!(denied.error_code.as_deref(), Some("model_forbidden"));

        let mut input = ExternalCallerInput::new("Bot");
        input.allowed_models = vec!["fast".into()];
        input.default_model = Some("fast".into());
        input.max_tokens_per_request = 64;
        gateway.update_external_caller(&caller.caller.id, input).unwrap();
        transport.push(ok_json("m", 4, 6, "hello"));
        let ok = gateway.proxy_chat_completion(
            &caller.token,
            chat_request("fast", "hello", Some(64), false),
        );
        assert_eq!(ok.status_code, 200);
        assert_eq!(ok.input_tokens, Some(4));
        assert_eq!(ok.output_tokens, Some(6));
        let too_many = gateway.proxy_chat_completion(
            &caller.token,
            chat_request("fast", "hello", Some(65), false),
        );
        assert_eq!(too_many.status_code, 400);
        let audit = gateway
            .list_gateway_audit(GatewayAuditQuery {
                principal_id: Some(caller.caller.id.clone()),
                entry_type: Some(GatewayEntryType::AiProxy),
                only_errors: Some(false),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(audit.len(), 3);
        assert!(audit.iter().all(|record| record.principal_type == AuditPrincipalType::ExternalCaller));
        let errors = gateway
            .list_gateway_audit(GatewayAuditQuery {
                only_errors: Some(true),
                limit: Some(10),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(errors.len(), 2);
        let first_page = gateway
            .list_gateway_audit(GatewayAuditQuery {
                limit: Some(1),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(first_page.len(), 1);
        let before = gateway
            .list_gateway_audit(GatewayAuditQuery {
                before_id: Some(first_page[0].id),
                limit: Some(10),
                ..Default::default()
            })
            .unwrap();
        assert!(before.iter().all(|record| record.id < first_page[0].id));
    }

    #[test]
    fn list_models_returns_only_authorized_configured_aliases() {
        let transport = ScriptedTransport::new();
        let (gateway, _clock, db) = setup(transport);
        insert_registration(&db, "reg-task", "task");
        let provider = add_provider(&gateway, "P", "https://p.example.test/v1", None);
        add_route(&gateway, "fast", vec![(&provider.id, "m1")]);
        add_route(&gateway, "smart", vec![(&provider.id, "m2")]);
        let mut policy = enable_policy(&gateway, "reg-task", vec!["fast", "smart", "unconfigured"], 100);
        policy.enabled = true;
        // Save allows unconfigured aliases; listing omits them until a route exists.
        gateway.save_script_ai_policy(policy).unwrap();
        let token = gateway.issue_run_token("reg-task", "run-models").unwrap().token;
        let response = gateway.list_models(&token);
        assert_eq!(response.status_code, 200);
        let body = response.json_body().unwrap();
        let ids: Vec<&str> = body["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["id"].as_str())
            .collect();
        assert_eq!(ids, vec!["fast", "smart"]);
        assert_eq!(gateway.list_models("bad").status_code, 401);
    }

    #[test]
    fn usage_summary_aggregates_current_local_day_forwarded_requests_and_limits() {
        let transport = ScriptedTransport::new();
        let (gateway, clock, db) = setup(transport);
        insert_registration(&db, "reg-task", "task");
        insert_registration(&db, "reg-plugin", "plugin");
        let mut task_policy = enable_policy(&gateway, "reg-task", vec!["fast"], 100);
        task_policy.daily_request_limit = 5;
        task_policy.daily_token_limit = 1000;
        gateway.save_script_ai_policy(task_policy).unwrap();
        let mut plugin_policy = ScriptAiPolicy::disabled("reg-plugin");
        plugin_policy.enabled = true;
        plugin_policy.allowed_models = vec!["fast".into()];
        plugin_policy.default_model = Some("fast".into());
        plugin_policy.daily_request_limit = 2;
        plugin_policy.daily_token_limit = 0;
        gateway.save_script_ai_policy(plugin_policy).unwrap();
        let mut caller_input = ExternalCallerInput::new("QQ Bot");
        caller_input.allowed_models = vec!["fast".into()];
        caller_input.default_model = Some("fast".into());
        caller_input.daily_request_limit = 7;
        caller_input.daily_token_limit = 0;
        let caller = gateway.create_external_caller(caller_input).unwrap();
        let caller_id = caller.caller.id.clone();

        let now = clock.now();
        let (date, day_start, day_end) = local_day_info(now);
        let day_start_dt = DateTime::parse_from_rfc3339(&day_start)
            .unwrap()
            .with_timezone(&Utc);
        let day_end_dt = DateTime::parse_from_rfc3339(&day_end)
            .unwrap()
            .with_timezone(&Utc);
        let today = format_ts(day_start_dt + ChronoDuration::minutes(30));
        let yesterday = format_ts(day_start_dt - ChronoDuration::minutes(30));
        let tomorrow = format_ts(day_end_dt + ChronoDuration::minutes(30));

        #[allow(clippy::too_many_arguments)]
        let insert = |principal_type: AuditPrincipalType,
                      principal_id: &str,
                      entry_type: GatewayEntryType,
                      upstream_provider: Option<&str>,
                      input_tokens: Option<u64>,
                      output_tokens: Option<u64>,
                      status_code: u16,
                      created_at: &str| {
            insert_audit(
                &db,
                &AuditInsert {
                    principal_type,
                    principal_id,
                    entry_type,
                    action: "chat.completions",
                    target_model: Some("fast"),
                    target_registration_id: None,
                    upstream_provider,
                    upstream_model: None,
                    duration_ms: Some(5),
                    input_tokens,
                    output_tokens,
                    status_code,
                    error_code: (status_code >= 400).then_some("upstream_error"),
                    created_at,
                },
            )
            .unwrap();
        };

        // Today: two forwarded task calls (one success, one upstream error),
        // one plugin call and one external caller call all count as requests.
        insert(
            AuditPrincipalType::RunScopedScript,
            "reg-task",
            GatewayEntryType::AiProxy,
            Some("Primary"),
            Some(10),
            Some(20),
            200,
            &today,
        );
        insert(
            AuditPrincipalType::RunScopedScript,
            "reg-task",
            GatewayEntryType::AiProxy,
            Some("Primary"),
            Some(5),
            Some(0),
            502,
            &today,
        );
        insert(
            AuditPrincipalType::Plugin,
            "reg-plugin",
            GatewayEntryType::AiProxy,
            Some("Primary"),
            Some(7),
            Some(8),
            200,
            &today,
        );
        insert(
            AuditPrincipalType::ExternalCaller,
            &caller_id,
            GatewayEntryType::AiProxy,
            Some("Primary"),
            Some(3),
            Some(4),
            200,
            &today,
        );
        // Rejected before forwarding and non-AI-proxy entries are excluded.
        insert(
            AuditPrincipalType::RunScopedScript,
            "reg-task",
            GatewayEntryType::AiProxy,
            None,
            Some(99),
            Some(99),
            403,
            &today,
        );
        insert(
            AuditPrincipalType::RunScopedScript,
            "reg-task",
            GatewayEntryType::HttpApi,
            None,
            Some(50),
            Some(50),
            200,
            &today,
        );
        // Adjacent local days must not leak into today's totals.
        insert(
            AuditPrincipalType::RunScopedScript,
            "reg-task",
            GatewayEntryType::AiProxy,
            Some("Primary"),
            Some(100),
            Some(100),
            200,
            &yesterday,
        );
        insert(
            AuditPrincipalType::RunScopedScript,
            "reg-task",
            GatewayEntryType::AiProxy,
            Some("Primary"),
            Some(100),
            Some(100),
            200,
            &tomorrow,
        );

        let summary = gateway.usage_summary().unwrap();
        assert_eq!(summary.date, date);
        assert_eq!(summary.total_requests, 4);
        assert_eq!(summary.error_requests, 1);
        assert_eq!(summary.total_input_tokens, 25);
        assert_eq!(summary.total_output_tokens, 32);
        assert_eq!(summary.principals.len(), 3);

        let by_id = |id: &str| {
            summary
                .principals
                .iter()
                .find(|principal| principal.principal_id == id)
                .unwrap_or_else(|| panic!("missing principal {id}"))
        };
        let task = by_id("reg-task");
        assert_eq!(task.principal_name.as_deref(), Some("reg-task"));
        assert_eq!(task.requests, 2);
        assert_eq!(task.input_tokens, 15);
        assert_eq!(task.output_tokens, 20);
        assert_eq!(task.daily_request_limit, Some(5));
        assert_eq!(task.daily_token_limit, Some(1000));
        let plugin = by_id("reg-plugin");
        assert_eq!(plugin.requests, 1);
        assert_eq!(plugin.daily_request_limit, Some(2));
        assert_eq!(plugin.daily_token_limit, None);
        let caller_usage = by_id(&caller_id);
        assert_eq!(caller_usage.principal_name.as_deref(), Some("QQ Bot"));
        assert_eq!(caller_usage.requests, 1);
        assert_eq!(caller_usage.input_tokens, 3);
        assert_eq!(caller_usage.output_tokens, 4);
        assert_eq!(caller_usage.daily_request_limit, Some(7));
        assert_eq!(caller_usage.daily_token_limit, None);
    }
}
