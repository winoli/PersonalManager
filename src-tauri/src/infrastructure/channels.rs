//! Notification channels: supported outlet types, non-sensitive parameter
//! validation, DPAPI-protected credentials, injectable HTTP transport and
//! channel row persistence (doc/01 §6.6.1, doc/02 §6.7, §15).
//!
//! Security boundary:
//! - Non-sensitive parameters live in `params_json`; credential-looking keys
//!   are rejected there so secrets cannot leak through configuration export or
//!   diagnostics.
//! - Credentials (Token / Secret / device key) are serialized and protected
//!   with [`SecretProtector`] (Windows DPAPI in production). Only the
//!   ciphertext BLOB is persisted and views expose only
//!   `hasCredentials` / `credentialsRedacted`.
//! - If credential protection is unavailable the write fails closed; no
//!   plaintext fallback is ever stored, and an existing ciphertext is never
//!   silently replaced.
//! - External HTTP goes through [`HttpTransport`] so tests are fully offline.
//!   Production uses WinHTTP via [`WinHttpTransport`].

use crate::infrastructure::db::{Database, DbError, ReadRow};
use crate::platform::windows::credentials::{CredentialError, SecretProtector};
use crate::platform::windows::notifications::NotificationLevel;
use hmac::{Hmac, Mac};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::Sha256;
use std::fmt;
use std::time::Duration as StdDuration;
use zeroize::Zeroize;

pub const DEFAULT_TIMEOUT_SECONDS: u32 = 10;
pub const MAX_TIMEOUT_SECONDS: u32 = 300;
pub const DEFAULT_RATE_LIMIT_PER_MINUTE: u32 = 20;
pub const MAX_CHANNEL_NAME_CHARS: usize = 100;
#[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
pub const WINDOWS_NATIVE_CHANNEL_ID: &str = "windows_native";
#[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
pub const DEFAULT_ROUTE_ID: &str = "default_desktop_route";
#[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
pub const MAX_RATE_LIMIT_PER_MINUTE: u32 = 1000;

pub const MAX_DELIVERY_ERROR_CHARS: usize = 500;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelError {
    Validation(String),
    NotFound(String),
    Conflict(String),
    Credential(String),
    Transport(String),
    Storage(String),
}

impl ChannelError {
    pub fn validation(message: impl Into<String>) -> Self {
        Self::Validation(message.into())
    }

    pub fn credential(message: impl Into<String>) -> Self {
        Self::Credential(message.into())
    }

    pub fn transport(message: impl Into<String>) -> Self {
        Self::Transport(message.into())
    }

    fn from_db(error: DbError) -> Self {
        Self::Storage(error.to_string())
    }
}

impl fmt::Display for ChannelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(message) => write!(f, "invalid channel configuration: {message}"),
            Self::NotFound(message) => write!(f, "channel not found: {message}"),
            Self::Conflict(message) => write!(f, "channel conflict: {message}"),
            Self::Credential(message) => write!(f, "channel credential error: {message}"),
            Self::Transport(message) => write!(f, "channel transport error: {message}"),
            Self::Storage(message) => write!(f, "channel storage error: {message}"),
        }
    }
}

impl std::error::Error for ChannelError {}

impl From<DbError> for ChannelError {
    fn from(error: DbError) -> Self {
        Self::from_db(error)
    }
}

impl From<CredentialError> for ChannelError {
    fn from(error: CredentialError) -> Self {
        Self::Credential(error.to_string())
    }
}

// ---------------------------------------------------------------------------
// Channel types / DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, specta::Type)]
pub enum ChannelType {
    #[serde(rename = "windows_native")]
    WindowsNative,
    #[serde(rename = "webhook")]
    #[default]
    Webhook,
    #[serde(rename = "onebot_v11")]
    OnebotV11,
    #[serde(rename = "bark")]
    Bark,
    #[serde(rename = "feishu_bot")]
    FeishuBot,
    #[serde(rename = "dingtalk_bot")]
    DingtalkBot,
}

impl ChannelType {
    pub const ALL: [ChannelType; 6] = [
        Self::WindowsNative,
        Self::Webhook,
        Self::OnebotV11,
        Self::Bark,
        Self::FeishuBot,
        Self::DingtalkBot,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::WindowsNative => "windows_native",
            Self::Webhook => "webhook",
            Self::OnebotV11 => "onebot_v11",
            Self::Bark => "bark",
            Self::FeishuBot => "feishu_bot",
            Self::DingtalkBot => "dingtalk_bot",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == raw)
    }

    pub fn is_external(self) -> bool {
        !matches!(self, Self::WindowsNative)
    }
}

impl fmt::Display for ChannelType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

fn default_timeout() -> u32 {
    DEFAULT_TIMEOUT_SECONDS
}

fn default_rate_limit() -> u32 {
    DEFAULT_RATE_LIMIT_PER_MINUTE
}

fn default_true() -> bool {
    true
}

fn empty_params() -> Value {
    json!({})
}

/// Sensitive credential payload accepted on channel create / update. It is
/// never echoed back: views carry only `hasCredentials` / `credentialsRedacted`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ChannelCredentials {
    /// Generic webhook bearer token / OneBot access token / Feishu webhook token
    /// (last path segment of the bot hook) / DingTalk robot access_token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// Optional signing secret (Feishu / DingTalk robot signing, generic
    /// webhook shared-secret header).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<String>,
    /// Bark device key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_key: Option<String>,
}

impl ChannelCredentials {
    pub fn is_empty(&self) -> bool {
        self.token.as_deref().is_none_or(str::is_empty)
            && self.secret.as_deref().is_none_or(str::is_empty)
            && self.device_key.as_deref().is_none_or(str::is_empty)
    }

    fn normalized(mut self) -> Self {
        for value in [&mut self.token, &mut self.secret, &mut self.device_key] {
            if value.as_deref() == Some("") {
                *value = None;
            }
        }
        self
    }

    fn secret_values(&self) -> Vec<String> {
        [&self.token, &self.secret, &self.device_key]
            .into_iter()
            .filter_map(|value| value.as_deref())
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .collect()
    }
}

/// Channel create / update payload (Tauri command and service API).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct NotificationChannelInput {
    pub name: String,
    #[serde(rename = "type")]
    pub channel_type: ChannelType,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "empty_params")]
    pub params: Value,
    #[serde(default)]
    pub credentials: Option<ChannelCredentials>,
    /// Explicitly drop stored credentials. Omitting `credentials` keeps the
    /// existing ciphertext on update.
    #[serde(default)]
    pub clear_credentials: bool,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u32,
    #[serde(default = "default_rate_limit")]
    pub rate_limit_per_minute: u32,
    #[serde(default = "default_true")]
    pub follow_quiet_hours: bool,
}

impl NotificationChannelInput {
    pub fn webhook(name: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            channel_type: ChannelType::Webhook,
            enabled: true,
            params: json!({ "url": url.into() }),
            credentials: None,
            clear_credentials: false,
            timeout_seconds: DEFAULT_TIMEOUT_SECONDS,
            rate_limit_per_minute: DEFAULT_RATE_LIMIT_PER_MINUTE,
            follow_quiet_hours: true,
        }
    }
}

/// Redacted channel view returned over IPC. Never contains credentials or
/// ciphertext — only the `hasCredentials` flag and `credentialsRedacted: true`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct NotificationChannelView {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub channel_type: ChannelType,
    pub enabled: bool,
    pub params: Value,
    pub timeout_seconds: u32,
    pub rate_limit_per_minute: u32,
    pub follow_quiet_hours: bool,
    pub built_in: bool,
    pub has_credentials: bool,
    pub credentials_redacted: bool,
    pub created_at: String,
    pub updated_at: String,
}

/// Persisted channel row (internal; carries ciphertext only in memory).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredChannel {
    pub id: String,
    pub name: String,
    pub channel_type: ChannelType,
    pub enabled: bool,
    pub params_json: String,
    pub credential_ciphertext: Option<Vec<u8>>,
    pub timeout_seconds: u32,
    pub rate_limit_per_minute: u32,
    pub follow_quiet_hours: bool,
    pub built_in: bool,
    pub created_at: String,
    pub updated_at: String,
}

impl StoredChannel {
    pub fn has_credentials(&self) -> bool {
        self.credential_ciphertext.is_some()
    }

    pub fn params(&self) -> Value {
        serde_json::from_str(&self.params_json).unwrap_or_else(|_| json!({}))
    }

    pub fn view(&self) -> NotificationChannelView {
        NotificationChannelView {
            id: self.id.clone(),
            name: self.name.clone(),
            channel_type: self.channel_type,
            enabled: self.enabled,
            params: self.params(),
            timeout_seconds: self.timeout_seconds,
            rate_limit_per_minute: self.rate_limit_per_minute,
            follow_quiet_hours: self.follow_quiet_hours,
            built_in: self.built_in,
            has_credentials: self.has_credentials(),
            credentials_redacted: true,
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
        }
    }

    /// Decrypt and parse credentials. Missing ciphertext → `Ok(None)`;
    /// unavailable/invalid protection is an explicit error (never treated as
    /// "no credentials", never falls back to plaintext).
    pub fn decrypt_credentials(
        &self,
        protector: &dyn SecretProtector,
    ) -> Result<Option<ChannelCredentials>, ChannelError> {
        let Some(ciphertext) = &self.credential_ciphertext else {
            return Ok(None);
        };
        let mut plaintext = protector.unprotect(ciphertext).map_err(|error| {
            ChannelError::credential(format!("credential protection unavailable: {error}"))
        })?;
        let parsed = serde_json::from_slice::<ChannelCredentials>(&plaintext);
        plaintext.zeroize();
        parsed
            .map(|credentials| Some(credentials.normalized()))
            .map_err(|error| {
                ChannelError::credential(format!("stored credential payload is invalid: {error}"))
            })
    }
}

// ---------------------------------------------------------------------------
// Parameter / credential validation + protection
// ---------------------------------------------------------------------------

fn is_credential_like_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "token"
            | "secret"
            | "password"
            | "apikey"
            | "api_key"
            | "access_token"
            | "accesstoken"
            | "webhook_token"
            | "webhooktoken"
            | "device_key"
            | "devicekey"
            | "credential"
            | "credentials"
            | "authorization"
            | "auth"
            | "bearer"
            | "dpapi_ciphertext"
            | "dpapiciphertext"
            | "encrypted_secret"
            | "encryptedsecret"
            | "token_hash"
            | "tokenhash"
    ) || lower.contains("secret")
        || lower.ends_with("token")
        || lower.ends_with("password")
}

fn reject_credential_keys(value: &Value, path: &str) -> Result<(), ChannelError> {
    match value {
        Value::Object(map) => {
            for (key, nested) in map {
                if is_credential_like_key(key) {
                    return Err(ChannelError::validation(format!(
                        "`{path}.{key}` looks like a credential; supply tokens/secrets via the encrypted credentials field"
                    )));
                }
                let next = if path.is_empty() {
                    key.clone()
                } else {
                    format!("{path}.{key}")
                };
                reject_credential_keys(nested, &next)?;
            }
        }
        Value::Array(items) => {
            for (index, nested) in items.iter().enumerate() {
                reject_credential_keys(nested, &format!("{path}[{index}]"))?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn require_http_url(params: &Value, key: &str, required: bool, default: Option<&str>) -> Result<(), ChannelError> {
    let raw = params.get(key).and_then(Value::as_str).or(default);
    let Some(raw) = raw else {
        if required {
            return Err(ChannelError::validation(format!("params.{key} is required")));
        }
        return Ok(());
    };
    if raw.trim().is_empty() {
        return Err(ChannelError::validation(format!("params.{key} must not be empty")));
    }
    let parsed = url::Url::parse(raw)
        .map_err(|error| ChannelError::validation(format!("params.{key} is not a valid URL: {error}")))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(ChannelError::validation(format!(
            "params.{key} must be an http(s) URL with a host"
        )));
    }
    Ok(())
}

/// Validate non-sensitive channel parameters per channel type. Secrets are
/// rejected everywhere in params; they belong to `credentials`.
pub fn validate_channel_params(channel_type: ChannelType, params: &Value) -> Result<(), ChannelError> {
    let Value::Object(map) = params else {
        return Err(ChannelError::validation("params must be a JSON object"));
    };
    reject_credential_keys(params, "params")?;
    match channel_type {
        ChannelType::WindowsNative => Ok(()),
        ChannelType::Webhook => require_http_url(params, "url", true, None),
        ChannelType::OnebotV11 => {
            require_http_url(params, "baseUrl", true, None)?;
            let target_type = map
                .get("targetType")
                .and_then(Value::as_str)
                .unwrap_or("private");
            if !matches!(target_type, "private" | "group") {
                return Err(ChannelError::validation(
                    "params.targetType must be `private` or `group`",
                ));
            }
            match map.get("targetId") {
                Some(Value::String(text)) if !text.trim().is_empty() => Ok(()),
                Some(Value::Number(number)) if number.is_i64() || number.is_u64() => Ok(()),
                _ => Err(ChannelError::validation(
                    "params.targetId must be a non-empty string or integer",
                )),
            }
        }
        ChannelType::Bark => require_http_url(params, "serverUrl", false, Some("https://api.day.app")),
        ChannelType::FeishuBot => {
            require_http_url(params, "baseUrl", false, Some("https://open.feishu.cn"))
        }
        ChannelType::DingtalkBot => {
            require_http_url(params, "baseUrl", false, Some("https://oapi.dingtalk.com"))
        }
    }
}

pub fn validate_credentials(credentials: &ChannelCredentials) -> Result<(), ChannelError> {
    for (name, value) in [
        ("token", &credentials.token),
        ("secret", &credentials.secret),
        ("deviceKey", &credentials.device_key),
    ] {
        if let Some(text) = value {
            if text.is_empty() {
                return Err(ChannelError::validation(format!(
                    "credentials.{name} must not be empty"
                )));
            }
        }
    }
    Ok(())
}

/// Serialize credentials, protect them with `protector` and wipe the plaintext
/// buffer. Fails closed when protection is unavailable.
pub fn protect_credentials(
    protector: &dyn SecretProtector,
    credentials: &ChannelCredentials,
) -> Result<Vec<u8>, ChannelError> {
    let normalized = credentials.clone().normalized();
    validate_credentials(&normalized)?;
    let mut plaintext = serde_json::to_vec(&normalized)
        .map_err(|error| ChannelError::validation(format!("cannot encode credentials: {error}")))?;
    let ciphertext = protector.protect(&plaintext);
    plaintext.zeroize();
    let ciphertext = ciphertext.map_err(|error| {
        ChannelError::credential(format!("credential protection unavailable: {error}"))
    })?;
    if ciphertext.is_empty() {
        return Err(ChannelError::credential(
            "credential protection returned an empty ciphertext",
        ));
    }
    Ok(ciphertext)
}

// ---------------------------------------------------------------------------
// HTTP transport seam
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub timeout: StdDuration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    Timeout,
    Connect(String),
    Other(String),
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => f.write_str("request timed out"),
            Self::Connect(message) => write!(f, "connection failed: {message}"),
            Self::Other(message) => write!(f, "transport error: {message}"),
        }
    }
}

impl std::error::Error for TransportError {}

pub trait HttpTransport: Send + Sync {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError>;
}

/// Production HTTP transport backed by WinHTTP (Windows HTTP Services).
pub struct WinHttpTransport;

impl WinHttpTransport {
    pub fn new() -> Self {
        Self
    }
}

impl Default for WinHttpTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpTransport for WinHttpTransport {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
        winhttp::send(request)
    }
}

#[cfg(windows)]
mod winhttp {
    use super::{HttpRequest, HttpResponse, TransportError};
    use std::ffi::c_void;
    use std::io;
    use std::ptr;

    type Handle = *mut c_void;

    #[link(name = "winhttp")]
    extern "system" {
        fn WinHttpOpen(
            agent: *const u16,
            access_type: u32,
            proxy: *const u16,
            proxy_bypass: *const u16,
            flags: u32,
        ) -> Handle;
        fn WinHttpConnect(
            session: Handle,
            server_name: *const u16,
            server_port: u16,
            reserved: u32,
        ) -> Handle;
        fn WinHttpOpenRequest(
            connect: Handle,
            verb: *const u16,
            object_name: *const u16,
            version: *const u16,
            referrer: *const u16,
            accept_types: *const *const u16,
            flags: u32,
        ) -> Handle;
        fn WinHttpSetTimeouts(
            internet: Handle,
            resolve_timeout: i32,
            connect_timeout: i32,
            send_timeout: i32,
            receive_timeout: i32,
        ) -> i32;
        fn WinHttpSendRequest(
            request: Handle,
            headers: *const u16,
            headers_length: u32,
            optional: *const c_void,
            optional_length: u32,
            total_length: u32,
            context: usize,
        ) -> i32;
        fn WinHttpReceiveResponse(request: Handle, reserved: *mut c_void) -> i32;
        fn WinHttpQueryHeaders(
            request: Handle,
            info_level: u32,
            name: *const u16,
            buffer: *mut c_void,
            buffer_length: *mut u32,
            index: *mut u32,
        ) -> i32;
        fn WinHttpReadData(
            request: Handle,
            buffer: *mut c_void,
            bytes_to_read: u32,
            bytes_read: *mut u32,
        ) -> i32;
        fn WinHttpCloseHandle(handle: Handle) -> i32;
    }

    const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
    const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;
    const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
    const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;
    const ERROR_WINHTTP_TIMEOUT: i32 = 12_002;
    const ERROR_WINHTTP_OPERATION_CANCELLED: i32 = 12_017;
    const WSAETIMEDOUT: i32 = 10_060;

    struct HandleGuard(Handle);

    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn last_error(step: &str) -> TransportError {
        let error = io::Error::last_os_error();
        let code = error.raw_os_error().unwrap_or(0);
        if matches!(
            code,
            ERROR_WINHTTP_TIMEOUT | ERROR_WINHTTP_OPERATION_CANCELLED | WSAETIMEDOUT
        ) {
            TransportError::Timeout
        } else {
            TransportError::Connect(format!("{step}: {error}"))
        }
    }

    pub fn send(request: &HttpRequest) -> Result<HttpResponse, TransportError> {
        let url = url::Url::parse(&request.url)
            .map_err(|error| TransportError::Other(format!("invalid URL: {error}")))?;
        let secure = match url.scheme() {
            "https" => true,
            "http" => false,
            other => {
                return Err(TransportError::Other(format!(
                    "unsupported URL scheme `{other}`"
                )))
            }
        };
        let host = url
            .host_str()
            .ok_or_else(|| TransportError::Other("URL has no host".to_string()))?;
        let port = url
            .port_or_known_default()
            .unwrap_or(if secure { 443 } else { 80 });
        let path = match url.query() {
            Some(query) => format!("{}?{}", url.path(), query),
            None => url.path().to_string(),
        };
        let path = if path.is_empty() { "/".to_string() } else { path };

        let agent = wide("PersonalManager/0.1");
        let session = unsafe {
            WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                ptr::null(),
                ptr::null(),
                0,
            )
        };
        if session.is_null() {
            return Err(last_error("WinHttpOpen"));
        }
        let _session = HandleGuard(session);

        let host_wide = wide(host);
        let connect = unsafe { WinHttpConnect(session, host_wide.as_ptr(), port, 0) };
        if connect.is_null() {
            return Err(last_error("WinHttpConnect"));
        }
        let _connect = HandleGuard(connect);

        let verb = wide(&request.method);
        let path_wide = wide(&path);
        let flags = if secure { WINHTTP_FLAG_SECURE } else { 0 };
        let request_handle = unsafe {
            WinHttpOpenRequest(
                connect,
                verb.as_ptr(),
                path_wide.as_ptr(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                flags,
            )
        };
        if request_handle.is_null() {
            return Err(last_error("WinHttpOpenRequest"));
        }
        let _request = HandleGuard(request_handle);

        let timeout_ms = request.timeout.as_millis().min(i32::MAX as u128) as i32;
        unsafe {
            WinHttpSetTimeouts(request_handle, timeout_ms, timeout_ms, timeout_ms, timeout_ms);
        }

        let headers = request
            .headers
            .iter()
            .map(|(name, value)| format!("{name}: {value}\r\n"))
            .collect::<String>();
        let headers_wide = wide(&headers);
        let (header_ptr, header_len) = if headers.is_empty() {
            (ptr::null(), 0)
        } else {
            (headers_wide.as_ptr(), u32::MAX)
        };
        let body_len = request.body.len() as u32;
        let body_ptr = if request.body.is_empty() {
            ptr::null()
        } else {
            request.body.as_ptr() as *const c_void
        };
        let ok = unsafe {
            WinHttpSendRequest(
                request_handle,
                header_ptr,
                header_len,
                body_ptr,
                body_len,
                body_len,
                0,
            )
        };
        if ok == 0 {
            return Err(last_error("WinHttpSendRequest"));
        }
        let ok = unsafe { WinHttpReceiveResponse(request_handle, ptr::null_mut()) };
        if ok == 0 {
            return Err(last_error("WinHttpReceiveResponse"));
        }

        let mut status: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        let ok = unsafe {
            WinHttpQueryHeaders(
                request_handle,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                ptr::null(),
                &mut status as *mut u32 as *mut c_void,
                &mut status_len,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(last_error("WinHttpQueryHeaders"));
        }

        let mut body = Vec::new();
        let mut buffer = [0u8; 8192];
        loop {
            let mut read: u32 = 0;
            let ok = unsafe {
                WinHttpReadData(
                    request_handle,
                    buffer.as_mut_ptr() as *mut c_void,
                    buffer.len() as u32,
                    &mut read,
                )
            };
            if ok == 0 {
                return Err(last_error("WinHttpReadData"));
            }
            if read == 0 {
                break;
            }
            body.extend_from_slice(&buffer[..read as usize]);
            if body.len() >= 1_048_576 {
                break;
            }
        }
        Ok(HttpResponse {
            status: status as u16,
            body: String::from_utf8_lossy(&body).into_owned(),
        })
    }
}

#[cfg(not(windows))]
mod winhttp {
    use super::{HttpRequest, HttpResponse, TransportError};

    pub fn send(_request: &HttpRequest) -> Result<HttpResponse, TransportError> {
        Err(TransportError::Other(
            "HTTP transport is only available on Windows builds".to_string(),
        ))
    }
}

// ---------------------------------------------------------------------------
// Outgoing message + adapter request builders
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutgoingMessage {
    pub title: String,
    pub message: String,
    pub level: NotificationLevel,
    pub source_key: String,
    pub entity_type: String,
    pub entity_id: String,
    pub run_id: Option<String>,
    pub timestamp: String,
    pub is_test: bool,
}

impl OutgoingMessage {
    pub fn text(&self) -> String {
        if self.title.trim().is_empty() {
            self.message.clone()
        } else if self.message.trim().is_empty() {
            self.title.clone()
        } else {
            format!("{}\n{}", self.title, self.message)
        }
    }
}

fn screen_title(title: &str) -> String {
    title.chars().take(120).collect()
}

fn param_str<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Value::as_str)
}

fn join_base(base: &str, suffix: &str) -> String {
    format!("{}{}", base.trim_end_matches('/'), suffix)
}

fn percent_encode_query(text: &str) -> String {
    url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let value = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((value >> 18) & 63) as usize] as char);
        out.push(TABLE[((value >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((value >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(value & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn hmac_sha256_base64(key: &[u8], message: &[u8]) -> String {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(message);
    base64_encode(&mac.finalize().into_bytes())
}

fn timestamp_seconds(message: &OutgoingMessage) -> i64 {
    chrono::DateTime::parse_from_rfc3339(&message.timestamp)
        .map(|parsed| parsed.timestamp())
        .unwrap_or_else(|_| chrono::Utc::now().timestamp())
}

fn timestamp_millis(message: &OutgoingMessage) -> i64 {
    chrono::DateTime::parse_from_rfc3339(&message.timestamp)
        .map(|parsed| parsed.timestamp_millis())
        .unwrap_or_else(|_| chrono::Utc::now().timestamp_millis())
}

fn json_body(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec())
}

impl ChannelType {
    /// Build the outbound HTTP request for an external channel. The request
    /// carries secrets only in headers/URL/body as the target protocol
    /// requires; tests never execute the production transport.
    pub fn build_request(
        self,
        stored: &StoredChannel,
        message: &OutgoingMessage,
        credentials: Option<&ChannelCredentials>,
    ) -> Result<HttpRequest, ChannelError> {
        let params = stored.params();
        validate_channel_params(self, &params)?;
        let timeout = StdDuration::from_secs(stored.timeout_seconds.max(1) as u64);
        let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
        let creds = credentials.cloned().unwrap_or_default();
        let title = screen_title(&message.title);
        let text = message.text();
        let (url, body) = match self {
            ChannelType::WindowsNative => {
                return Err(ChannelError::validation(
                    "windows_native is delivered by the desktop runtime, not HTTP",
                ))
            }
            ChannelType::Webhook => {
                let url = param_str(&params, "url")
                    .ok_or_else(|| ChannelError::validation("params.url is required"))?
                    .to_string();
                if let Some(token) = creds.token.as_deref() {
                    headers.push(("Authorization".to_string(), format!("Bearer {token}")));
                }
                if let Some(secret) = creds.secret.as_deref() {
                    headers.push(("X-PM-Webhook-Secret".to_string(), secret.to_string()));
                }
                let body = json!({
                    "title": title,
                    "message": message.message,
                    "text": text,
                    "level": message.level.as_str(),
                    "source": message.source_key,
                    "entityType": message.entity_type,
                    "entityId": message.entity_id,
                    "runId": message.run_id,
                    "route": message.entity_id,
                    "timestamp": message.timestamp,
                    "test": message.is_test,
                });
                (url, body)
            }
            ChannelType::OnebotV11 => {
                let base = param_str(&params, "baseUrl").unwrap_or_default();
                let url = join_base(base, "/send_msg");
                if let Some(token) = creds.token.as_deref() {
                    headers.push(("Authorization".to_string(), format!("Bearer {token}")));
                }
                let target_type = param_str(&params, "targetType").unwrap_or("private");
                let target_id = params.get("targetId").cloned().unwrap_or(Value::Null);
                let numeric_target = match &target_id {
                    Value::Number(number) => Some(number.clone()),
                    Value::String(text) => text.parse::<i64>().ok().map(serde_json::Number::from),
                    _ => None,
                };
                let mut body = Map::new();
                body.insert("message_type".to_string(), json!(target_type));
                let (key, value) = if target_type == "group" {
                    ("group_id", numeric_target.map(Value::Number).unwrap_or(target_id))
                } else {
                    ("user_id", numeric_target.map(Value::Number).unwrap_or(target_id))
                };
                body.insert(key.to_string(), value);
                body.insert("message".to_string(), json!(text));
                body.insert("auto_escape".to_string(), json!(true));
                (url, Value::Object(body))
            }
            ChannelType::Bark => {
                let base = param_str(&params, "serverUrl").unwrap_or("https://api.day.app");
                let device_key = creds
                    .device_key
                    .as_deref()
                    .or(creds.token.as_deref())
                    .ok_or_else(|| {
                        ChannelError::credential("bark channel requires a deviceKey credential")
                    })?;
                let url = join_base(base, "/push");
                let api_level = match message.level {
                    NotificationLevel::Info | NotificationLevel::Warning => "active",
                    NotificationLevel::Error => "timeSensitive",
                };
                let mut body = Map::new();
                body.insert("device_key".to_string(), json!(device_key));
                body.insert("title".to_string(), json!(title));
                body.insert("body".to_string(), json!(message.message));
                body.insert("level".to_string(), json!(api_level));
                if let Some(sound) = param_str(&params, "sound") {
                    body.insert("sound".to_string(), json!(sound));
                }
                if let Some(group) = param_str(&params, "group") {
                    body.insert("group".to_string(), json!(group));
                }
                (url, Value::Object(body))
            }
            ChannelType::FeishuBot => {
                let base = param_str(&params, "baseUrl").unwrap_or("https://open.feishu.cn");
                let token = creds.token.as_deref().ok_or_else(|| {
                    ChannelError::credential("feishu_bot channel requires a webhook token credential")
                })?;
                let url = join_base(
                    base,
                    &format!("/open-apis/bot/v2/hook/{}", percent_encode_query(token)),
                );
                let mut body = Map::new();
                body.insert("msg_type".to_string(), json!("text"));
                body.insert(
                    "content".to_string(),
                    json!({ "text": format!("{title}\n{}", message.message) }),
                );
                if let Some(secret) = creds.secret.as_deref() {
                    let timestamp = timestamp_seconds(message).to_string();
                    let string_to_sign = format!("{timestamp}\n{secret}");
                    let sign = hmac_sha256_base64(string_to_sign.as_bytes(), b"");
                    body.insert("timestamp".to_string(), json!(timestamp));
                    body.insert("sign".to_string(), json!(sign));
                }
                (url, Value::Object(body))
            }
            ChannelType::DingtalkBot => {
                let base = param_str(&params, "baseUrl").unwrap_or("https://oapi.dingtalk.com");
                let token = creds.token.as_deref().ok_or_else(|| {
                    ChannelError::credential("dingtalk_bot channel requires an access token credential")
                })?;
                let mut url = join_base(
                    base,
                    &format!("/robot/send?access_token={}", percent_encode_query(token)),
                );
                if let Some(secret) = creds.secret.as_deref() {
                    let timestamp = timestamp_millis(message).to_string();
                    let string_to_sign = format!("{timestamp}\n{secret}");
                    let sign = hmac_sha256_base64(secret.as_bytes(), string_to_sign.as_bytes());
                    url.push_str(&format!(
                        "&timestamp={}&sign={}",
                        timestamp,
                        percent_encode_query(&sign)
                    ));
                }
                let body = json!({
                    "msgtype": "text",
                    "text": { "content": format!("{title}\n{}", message.message) },
                });
                (url, body)
            }
        };
        Ok(HttpRequest {
            method: "POST".to_string(),
            url,
            headers,
            body: json_body(&body),
            timeout,
        })
    }

    /// Inspect an HTTP response: non-2xx is an error, and protocol-level error
    /// payloads returned with HTTP 200 are diagnosed instead of reported as
    /// success.
    pub fn response_error(self, response: &HttpResponse) -> Option<String> {
        let snippet = body_snippet(&response.body);
        if !(200..300).contains(&response.status) {
            return Some(format!("HTTP {}: {snippet}", response.status));
        }
        let parsed: Value = serde_json::from_str(&response.body).ok()?;
        match self {
            ChannelType::WindowsNative => None,
            ChannelType::Webhook => None,
            ChannelType::OnebotV11 => {
                if let Some(status) = parsed.get("status").and_then(Value::as_str) {
                    if status.eq_ignore_ascii_case("failed") {
                        return Some(format!("onebot failed: {snippet}"));
                    }
                }
                if let Some(retcode) = parsed.get("retcode").and_then(Value::as_i64) {
                    if retcode != 0 {
                        return Some(format!("onebot retcode {retcode}: {snippet}"));
                    }
                }
                None
            }
            ChannelType::Bark => {
                if let Some(code) = parsed.get("code").and_then(Value::as_i64) {
                    if code != 200 {
                        return Some(format!("bark code {code}: {snippet}"));
                    }
                }
                None
            }
            ChannelType::FeishuBot => {
                if let Some(code) = parsed.get("code").and_then(Value::as_i64) {
                    if code != 0 {
                        return Some(format!("feishu code {code}: {snippet}"));
                    }
                }
                if let Some(status) = parsed.get("StatusCode").and_then(Value::as_i64) {
                    if status != 0 {
                        return Some(format!("feishu status {status}: {snippet}"));
                    }
                }
                None
            }
            ChannelType::DingtalkBot => {
                if let Some(code) = parsed.get("errcode").and_then(Value::as_i64) {
                    if code != 0 {
                        return Some(format!("dingtalk errcode {code}: {snippet}"));
                    }
                }
                None
            }
        }
    }
}

fn body_snippet(body: &str) -> String {
    let mut cleaned: String = body
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(200)
        .collect();
    if cleaned.trim().is_empty() {
        cleaned = "(empty body)".to_string();
    }
    cleaned
}

fn redact_secret_values(text: &str, credentials: Option<&ChannelCredentials>) -> String {
    let mut out = text.to_string();
    if let Some(credentials) = credentials {
        for secret in credentials.secret_values() {
            if !secret.is_empty() {
                out = out.replace(&secret, "[redacted]");
            }
        }
    }
    let mut cleaned: String = out
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let max = MAX_DELIVERY_ERROR_CHARS;
    if cleaned.chars().count() > max {
        cleaned = cleaned.chars().take(max).collect::<String>() + "…";
    }
    cleaned
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendOutcome {
    pub ok: bool,
    pub attempts: u32,
    pub http_status: Option<u16>,
    pub error_summary: Option<String>,
}

/// Execute one external delivery with at most one retry, detailed timeout and
/// sanitized diagnostic summary. Never panics and never includes raw secrets.
pub fn send_with_retry(
    channel: &StoredChannel,
    message: &OutgoingMessage,
    credentials: Option<&ChannelCredentials>,
    transport: &dyn HttpTransport,
) -> SendOutcome {
    let request = match channel
        .channel_type
        .build_request(channel, message, credentials)
    {
        Ok(request) => request,
        Err(error) => {
            return SendOutcome {
                ok: false,
                attempts: 0,
                http_status: None,
                error_summary: Some(redact_secret_values(&error.to_string(), credentials)),
            }
        }
    };
    let mut attempts = 0u32;
    let mut last_status = None;
    let mut last_error = None;
    for attempt in 1..=2 {
        attempts = attempt;
        match transport.send(&request) {
            Ok(response) => {
                if let Some(error) = channel.channel_type.response_error(&response) {
                    let retryable = response.status >= 500 || response.status == 429;
                    last_status = Some(response.status);
                    last_error = Some(redact_secret_values(&error, credentials));
                    if retryable && attempt < 2 {
                        continue;
                    }
                    return SendOutcome {
                        ok: false,
                        attempts,
                        http_status: last_status,
                        error_summary: last_error,
                    };
                }
                return SendOutcome {
                    ok: true,
                    attempts,
                    http_status: Some(response.status),
                    error_summary: None,
                };
            }
            Err(error) => {
                last_status = None;
                last_error = Some(redact_secret_values(&error.to_string(), credentials));
                if attempt < 2 {
                    continue;
                }
            }
        }
    }
    SendOutcome {
        ok: false,
        attempts,
        http_status: last_status,
        error_summary: last_error,
    }
}

// ---------------------------------------------------------------------------
// Row persistence
// ---------------------------------------------------------------------------

fn row_text(row: &ReadRow, key: &str) -> String {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn row_i64(row: &ReadRow, key: &str) -> i64 {
    row.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn decode_hex(hex: &str) -> Result<Vec<u8>, ChannelError> {
    if !hex.len().is_multiple_of(2) {
        return Err(ChannelError::Storage("odd-length credential hex".to_string()));
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    let bytes = hex.as_bytes();
    for pair in bytes.chunks(2) {
        let high = (pair[0] as char)
            .to_digit(16)
            .ok_or_else(|| ChannelError::Storage("invalid credential hex".to_string()))?;
        let low = (pair[1] as char)
            .to_digit(16)
            .ok_or_else(|| ChannelError::Storage("invalid credential hex".to_string()))?;
        out.push(((high << 4) | low) as u8);
    }
    Ok(out)
}

const CHANNEL_SELECT: &str = "SELECT id, name, channel_type, enabled, params_json, \
    COALESCE(hex(credential_ciphertext), '') AS credential_hex, timeout_seconds, \
    rate_limit_per_minute, follow_quiet_hours, built_in, created_at, updated_at \
    FROM notification_channels";

fn stored_from_row(row: &ReadRow) -> Result<StoredChannel, ChannelError> {
    let type_raw = row_text(row, "channel_type");
    let channel_type = ChannelType::parse(&type_raw)
        .ok_or_else(|| ChannelError::Storage(format!("unknown channel_type `{type_raw}`")))?;
    let credential_hex = row_text(row, "credential_hex");
    let credential_ciphertext = if credential_hex.is_empty() {
        None
    } else {
        Some(decode_hex(&credential_hex)?)
    };
    Ok(StoredChannel {
        id: row_text(row, "id"),
        name: row_text(row, "name"),
        channel_type,
        enabled: row_i64(row, "enabled") != 0,
        params_json: row_text(row, "params_json"),
        credential_ciphertext,
        timeout_seconds: row_i64(row, "timeout_seconds").max(0) as u32,
        rate_limit_per_minute: row_i64(row, "rate_limit_per_minute").max(0) as u32,
        follow_quiet_hours: row_i64(row, "follow_quiet_hours") != 0,
        built_in: row_i64(row, "built_in") != 0,
        created_at: row_text(row, "created_at"),
        updated_at: row_text(row, "updated_at"),
    })
}

pub fn load_channels(db: &Database) -> Result<Vec<StoredChannel>, ChannelError> {
    let sql = format!(
        "{CHANNEL_SELECT} ORDER BY CASE WHEN channel_type = 'windows_native' THEN 0 ELSE 1 END, created_at, id"
    );
    let rows = db.read_json(&sql, &[]).map_err(ChannelError::from_db)?;
    rows.iter().map(stored_from_row).collect()
}

pub fn load_channel(db: &Database, id: &str) -> Result<Option<StoredChannel>, ChannelError> {
    let sql = format!("{CHANNEL_SELECT} WHERE id = ?1");
    let rows = db
        .read_json(&sql, &[&id])
        .map_err(ChannelError::from_db)?;
    match rows.first() {
        Some(row) => stored_from_row(row).map(Some),
        None => Ok(None),
    }
}

pub fn insert_channel(conn: &Connection, channel: &StoredChannel) -> Result<(), ChannelError> {
    conn.execute(
        "INSERT INTO notification_channels
             (id, name, channel_type, enabled, params_json, credential_ciphertext,
              timeout_seconds, rate_limit_per_minute, follow_quiet_hours, built_in,
              created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            channel.id,
            channel.name,
            channel.channel_type.as_str(),
            channel.enabled as i64,
            channel.params_json,
            channel.credential_ciphertext.as_deref(),
            channel.timeout_seconds as i64,
            channel.rate_limit_per_minute as i64,
            channel.follow_quiet_hours as i64,
            channel.built_in as i64,
            channel.created_at,
            channel.updated_at,
        ],
    )
    .map_err(|error| match error {
        rusqlite::Error::SqliteFailure(err, _)
            if err.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            ChannelError::Conflict("channel constraints violated".to_string())
        }
        other => ChannelError::Storage(other.to_string()),
    })?;
    Ok(())
}

pub fn update_channel_row(conn: &Connection, channel: &StoredChannel) -> Result<(), ChannelError> {
    let changed = conn
        .execute(
            "UPDATE notification_channels
             SET name = ?2, enabled = ?3, params_json = ?4, credential_ciphertext = ?5,
                 timeout_seconds = ?6, rate_limit_per_minute = ?7,
                 follow_quiet_hours = ?8, updated_at = ?9
             WHERE id = ?1",
            params![
                channel.id,
                channel.name,
                channel.enabled as i64,
                channel.params_json,
                channel.credential_ciphertext.as_deref(),
                channel.timeout_seconds as i64,
                channel.rate_limit_per_minute as i64,
                channel.follow_quiet_hours as i64,
                channel.updated_at,
            ],
        )
        .map_err(|error| ChannelError::Storage(error.to_string()))?;
    if changed != 1 {
        return Err(ChannelError::NotFound(format!(
            "channel `{}` not found",
            channel.id
        )));
    }
    Ok(())
}

pub fn delete_channel_row(conn: &Connection, id: &str) -> Result<(), ChannelError> {
    let changed = conn
        .execute(
            "DELETE FROM notification_channels WHERE id = ?1",
            params![id],
        )
        .map_err(|error| ChannelError::Storage(error.to_string()))?;
    if changed != 1 {
        return Err(ChannelError::NotFound(format!("channel `{id}` not found")));
    }
    Ok(())
}

// Test-only helper so router tests can inspect the raw ciphertext hex
// returned by read_json without adding a blob reader to the database layer.
#[cfg(test)]
pub(crate) fn tests_hex_decode(hex: &str) -> Vec<u8> {
    hex.as_bytes()
        .chunks(2)
        .map(|pair| {
            let text = std::str::from_utf8(pair).unwrap();
            u8::from_str_radix(text, 16).unwrap()
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Tests (TDD): adapters, credentials, transport retry/timeout diagnostics.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::windows::credentials::{CredentialError, SecretProtector};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    struct PrefixProtector;

    impl SecretProtector for PrefixProtector {
        fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            let mut out = b"PROTECTED:".to_vec();
            out.extend(plaintext.iter().map(|byte| byte ^ 0x5A));
            Ok(out)
        }

        fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            let prefix = b"PROTECTED:";
            if !ciphertext.starts_with(prefix) {
                return Err(CredentialError::Unprotect("bad prefix".into()));
            }
            Ok(ciphertext[prefix.len()..]
                .iter()
                .map(|byte| byte ^ 0x5A)
                .collect())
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

    fn stored(channel_type: ChannelType, params: Value, timeout_seconds: u32) -> StoredChannel {
        StoredChannel {
            id: "ch-1".to_string(),
            name: "Test channel".to_string(),
            channel_type,
            enabled: true,
            params_json: params.to_string(),
            credential_ciphertext: None,
            timeout_seconds,
            rate_limit_per_minute: 20,
            follow_quiet_hours: true,
            built_in: false,
            created_at: "2026-01-01T00:00:00.000Z".to_string(),
            updated_at: "2026-01-01T00:00:00.000Z".to_string(),
        }
    }

    fn message() -> OutgoingMessage {
        OutgoingMessage {
            title: "Backup failed".to_string(),
            message: "exit code 1".to_string(),
            level: NotificationLevel::Error,
            source_key: "registration:reg-1".to_string(),
            entity_type: "task".to_string(),
            entity_id: "exec-1".to_string(),
            run_id: Some("run-1".to_string()),
            timestamp: "2026-01-01T00:00:00.000Z".to_string(),
            is_test: false,
        }
    }

    struct ScriptedTransport {
        responses: Mutex<Vec<Result<HttpResponse, TransportError>>>,
        calls: Mutex<Vec<HttpRequest>>,
    }

    impl ScriptedTransport {
        fn new(responses: Vec<Result<HttpResponse, TransportError>>) -> Arc<Self> {
            Arc::new(Self {
                responses: Mutex::new(responses),
                calls: Mutex::new(Vec::new()),
            })
        }

        fn calls(&self) -> Vec<HttpRequest> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl HttpTransport for ScriptedTransport {
        fn send(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
            self.calls.lock().unwrap().push(request.clone());
            let mut responses = self.responses.lock().unwrap();
            if responses.is_empty() {
                Ok(HttpResponse {
                    status: 200,
                    body: "{}".to_string(),
                })
            } else {
                responses.remove(0)
            }
        }
    }

    #[test]
    fn channel_types_cover_six_supported_outlets() {
        assert_eq!(ChannelType::ALL.len(), 6);
        let parsed: ChannelType = serde_json::from_str("\"onebot_v11\"").unwrap();
        assert_eq!(parsed, ChannelType::OnebotV11);
        for kind in ChannelType::ALL {
            let json = serde_json::to_string(&kind).unwrap();
            let expected = format!("\"{}\"", kind.as_str());
            assert_eq!(json, expected);
            assert_eq!(ChannelType::parse(kind.as_str()), Some(kind));
        }
    }

    #[test]
    fn params_validation_accepts_all_types_and_rejects_secret_keys() {
        assert!(validate_channel_params(ChannelType::WindowsNative, &json!({})).is_ok());
        assert!(validate_channel_params(
            ChannelType::Webhook,
            &json!({"url": "https://example.test/hook"})
        )
        .is_ok());
        assert!(validate_channel_params(
            ChannelType::OnebotV11,
            &json!({"baseUrl": "http://127.0.0.1:3000", "targetType": "group", "targetId": 12345})
        )
        .is_ok());
        assert!(validate_channel_params(ChannelType::Bark, &json!({})).is_ok());
        assert!(validate_channel_params(ChannelType::FeishuBot, &json!({})).is_ok());
        assert!(validate_channel_params(ChannelType::DingtalkBot, &json!({})).is_ok());

        assert!(validate_channel_params(ChannelType::Webhook, &json!({})).is_err());
        assert!(validate_channel_params(
            ChannelType::Webhook,
            &json!({"url": "ftp://example.test/hook"})
        )
        .is_err());
        assert!(validate_channel_params(
            ChannelType::Webhook,
            &json!({"url": "https://example.test/hook", "token": "leak"})
        )
        .is_err());
        assert!(validate_channel_params(
            ChannelType::FeishuBot,
            &json!({"baseUrl": "https://open.feishu.cn", "nested": {"webhookToken": "x"}})
        )
        .is_err());
        assert!(validate_channel_params(
            ChannelType::OnebotV11,
            &json!({"baseUrl": "http://127.0.0.1:3000", "targetType": "channel", "targetId": "1"})
        )
        .is_err());
        assert!(validate_channel_params(
            ChannelType::OnebotV11,
            &json!({"baseUrl": "http://127.0.0.1:3000", "targetId": ""})
        )
        .is_err());
    }

    #[test]
    fn credentials_are_protected_round_trip_and_fail_closed() {
        let credentials = ChannelCredentials {
            token: Some("secret-token-123".to_string()),
            secret: Some("signing-secret".to_string()),
            device_key: None,
        };
        let ciphertext = protect_credentials(&PrefixProtector, &credentials).unwrap();
        assert!(ciphertext.starts_with(b"PROTECTED:"));
        assert!(!ciphertext
            .windows(b"secret-token-123".len())
            .any(|window| window == b"secret-token-123"));
        let mut channel = stored(ChannelType::Webhook, json!({}), 10);
        channel.credential_ciphertext = Some(ciphertext.clone());
        let decrypted = channel
            .decrypt_credentials(&PrefixProtector)
            .unwrap()
            .unwrap();
        assert_eq!(decrypted, credentials);

        let failed = protect_credentials(&FailingProtector, &credentials).unwrap_err();
        assert!(matches!(failed, ChannelError::Credential(_)));
        channel.credential_ciphertext = Some(ciphertext.clone());
        let unavailable = channel.decrypt_credentials(&FailingProtector).unwrap_err();
        assert!(matches!(unavailable, ChannelError::Credential(_)));
        assert!(unavailable.to_string().contains("unavailable"));

        let view = channel.view();
        assert!(view.has_credentials);
        assert!(view.credentials_redacted);
        let serialized = serde_json::to_string(&view).unwrap();
        assert!(!serialized.contains("secret-token-123"));
        assert!(!serialized.contains("signing-secret"));
        assert!(!serialized.contains("PROTECTED"));
    }

    #[test]
    fn request_builders_cover_webhook_onebot_bark_feishu_and_dingtalk() {
        let creds_all = ChannelCredentials {
            token: Some("tok-123".to_string()),
            secret: Some("sec-456".to_string()),
            device_key: Some("device-key-789".to_string()),
        };
        let mut msg = message();
        msg.timestamp = "2026-01-01T00:00:00.000Z".to_string();

        // Webhook: POST JSON + Authorization bearer + shared-secret header.
        let webhook = stored(
            ChannelType::Webhook,
            json!({"url": "https://hooks.example.test/notify"}),
            7,
        );
        let req = ChannelType::Webhook
            .build_request(&webhook, &msg, Some(&creds_all))
            .unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.url, "https://hooks.example.test/notify");
        assert_eq!(req.timeout, StdDuration::from_secs(7));
        assert!(req.headers.iter().any(|(k, v)| k == "Authorization" && v == "Bearer tok-123"));
        assert!(req.headers.iter().any(|(k, v)| k == "X-PM-Webhook-Secret" && v == "sec-456"));
        let body: Value = serde_json::from_slice(&req.body).unwrap();
        assert_eq!(body["title"], "Backup failed");
        assert_eq!(body["message"], "exit code 1");
        assert_eq!(body["level"], "error");
        assert_eq!(body["source"], "registration:reg-1");
        assert_eq!(body["entityType"], "task");
        assert_eq!(body["entityId"], "exec-1");
        assert_eq!(body["runId"], "run-1");
        assert_eq!(body["test"], false);

        // OneBot v11 private/group payload.
        let onebot = stored(
            ChannelType::OnebotV11,
            json!({"baseUrl": "http://127.0.0.1:3000/", "targetType": "group", "targetId": 998877}),
            10,
        );
        let req = ChannelType::OnebotV11
            .build_request(&onebot, &msg, Some(&creds_all))
            .unwrap();
        assert_eq!(req.url, "http://127.0.0.1:3000/send_msg");
        assert!(req.headers.iter().any(|(k, v)| k == "Authorization" && v == "Bearer tok-123"));
        let body: Value = serde_json::from_slice(&req.body).unwrap();
        assert_eq!(body["message_type"], "group");
        assert_eq!(body["group_id"], 998877);
        assert_eq!(body["message"], "Backup failed\nexit code 1");
        assert_eq!(body["auto_escape"], true);

        // Bark uses deviceKey and maps error to timeSensitive.
        let bark = stored(ChannelType::Bark, json!({"serverUrl": "https://bark.example.test/"}), 10);
        let req = ChannelType::Bark
            .build_request(&bark, &msg, Some(&creds_all))
            .unwrap();
        assert_eq!(req.url, "https://bark.example.test/push");
        let body: Value = serde_json::from_slice(&req.body).unwrap();
        assert_eq!(body["device_key"], "device-key-789");
        assert_eq!(body["title"], "Backup failed");
        assert_eq!(body["body"], "exit code 1");
        assert_eq!(body["level"], "timeSensitive");
        let missing = ChannelType::Bark
            .build_request(&bark, &msg, None)
            .unwrap_err();
        assert!(matches!(missing, ChannelError::Credential(_)));

        // Feishu webhook token in path + HMAC sign fields.
        let feishu = stored(ChannelType::FeishuBot, json!({}), 10);
        let req = ChannelType::FeishuBot
            .build_request(&feishu, &msg, Some(&creds_all))
            .unwrap();
        assert_eq!(
            req.url,
            "https://open.feishu.cn/open-apis/bot/v2/hook/tok-123"
        );
        let body: Value = serde_json::from_slice(&req.body).unwrap();
        assert_eq!(body["msg_type"], "text");
        assert_eq!(body["content"]["text"], "Backup failed\nexit code 1");
        assert_eq!(body["timestamp"], "1767225600");
        assert!(body["sign"].as_str().is_some_and(|sign| !sign.is_empty()));

        // DingTalk access_token + timestamp/sign query and text payload.
        let ding = stored(ChannelType::DingtalkBot, json!({}), 10);
        let req = ChannelType::DingtalkBot
            .build_request(&ding, &msg, Some(&creds_all))
            .unwrap();
        assert!(req.url.starts_with("https://oapi.dingtalk.com/robot/send?access_token=tok-123"));
        assert!(req.url.contains("&timestamp=1767225600000&sign="));
        let body: Value = serde_json::from_slice(&req.body).unwrap();
        assert_eq!(body["msgtype"], "text");
        assert_eq!(body["text"]["content"], "Backup failed\nexit code 1");

        assert!(ChannelType::WindowsNative
            .build_request(&webhook, &msg, None)
            .is_err());
    }

    #[test]
    fn response_validation_detects_protocol_errors_with_http_200() {
        let ok = HttpResponse { status: 200, body: "{\"code\":0}".to_string() };
        assert!(ChannelType::FeishuBot.response_error(&ok).is_none());
        let bad = HttpResponse { status: 200, body: "{\"code\":19021,\"msg\":\"sign match fail\"}".to_string() };
        assert!(ChannelType::FeishuBot.response_error(&bad).unwrap().contains("19021"));
        let ding_bad = HttpResponse { status: 200, body: "{\"errcode\":310000,\"errmsg\":\"sign not match\"}".to_string() };
        assert!(ChannelType::DingtalkBot.response_error(&ding_bad).unwrap().contains("310000"));
        let onebot_bad = HttpResponse { status: 200, body: "{\"status\":\"failed\",\"retcode\":1403}".to_string() };
        assert!(ChannelType::OnebotV11.response_error(&onebot_bad).unwrap().contains("failed"));
        let bark_bad = HttpResponse { status: 200, body: "{\"code\":400,\"message\":\"bad key\"}".to_string() };
        assert!(ChannelType::Bark.response_error(&bark_bad).unwrap().contains("400"));
        let http_bad = HttpResponse { status: 502, body: "upstream down".to_string() };
        assert!(ChannelType::Webhook.response_error(&http_bad).unwrap().contains("HTTP 502"));
    }

    #[test]
    fn retry_once_on_timeout_and_sanitize_error_diagnostics() {
        let mut channel = stored(ChannelType::Webhook, json!({"url": "https://hooks.example.test/x"}), 10);
        channel.credential_ciphertext = None;
        let creds = ChannelCredentials {
            token: Some("super-secret-token".to_string()),
            secret: None,
            device_key: None,
        };
        let msg = message();

        // First attempt times out, second succeeds → 2 attempts, delivered.
        let transport = ScriptedTransport::new(vec![
            Err(TransportError::Timeout),
            Ok(HttpResponse { status: 200, body: "{\"ok\":true}".to_string() }),
        ]);
        let outcome = send_with_retry(&channel, &msg, Some(&creds), transport.as_ref());
        assert!(outcome.ok);
        assert_eq!(outcome.attempts, 2);
        assert_eq!(outcome.http_status, Some(200));
        assert!(outcome.error_summary.is_none());
        assert_eq!(transport.calls().len(), 2);

        // Repeated timeout → failed with diagnostic, secret never echoed.
        let transport = ScriptedTransport::new(vec![
            Err(TransportError::Timeout),
            Err(TransportError::Timeout),
        ]);
        let outcome = send_with_retry(&channel, &msg, Some(&creds), transport.as_ref());
        assert!(!outcome.ok);
        assert_eq!(outcome.attempts, 2);
        assert!(outcome.error_summary.as_deref().unwrap().contains("timed out"));

        // Remote error body echoing the token gets redacted and retried once on 5xx.
        let transport = ScriptedTransport::new(vec![
            Ok(HttpResponse { status: 500, body: "echo super-secret-token".to_string() }),
            Ok(HttpResponse { status: 500, body: "echo super-secret-token".to_string() }),
        ]);
        let outcome = send_with_retry(&channel, &msg, Some(&creds), transport.as_ref());
        assert!(!outcome.ok);
        assert_eq!(outcome.attempts, 2);
        let summary = outcome.error_summary.unwrap();
        assert!(summary.contains("HTTP 500"));
        assert!(!summary.contains("super-secret-token"));
        assert!(summary.contains("[redacted]"));

        // 4xx is not retried.
        let transport = ScriptedTransport::new(vec![
            Ok(HttpResponse { status: 400, body: "bad request".to_string() }),
        ]);
        let outcome = send_with_retry(&channel, &msg, Some(&creds), transport.as_ref());
        assert!(!outcome.ok);
        assert_eq!(outcome.attempts, 1);
        assert_eq!(transport.calls().len(), 1);
    }

    #[test]
    fn transport_is_injectable_and_counts_calls() {
        struct CountingTransport {
            calls: AtomicUsize,
        }
        impl HttpTransport for CountingTransport {
            fn send(&self, _request: &HttpRequest) -> Result<HttpResponse, TransportError> {
                self.calls.fetch_add(1, Ordering::SeqCst);
                Ok(HttpResponse { status: 204, body: String::new() })
            }
        }
        let transport = CountingTransport { calls: AtomicUsize::new(0) };
        let channel = stored(ChannelType::Webhook, json!({"url": "https://example.test/hook"}), 10);
        let outcome = send_with_retry(&channel, &message(), None, &transport);
        assert!(outcome.ok);
        assert_eq!(outcome.attempts, 1);
        assert_eq!(transport.calls.load(Ordering::SeqCst), 1);
    }
}
