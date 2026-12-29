use super::*;
const V1_SCHEMA: &str = include_str!("../../../../schemas/config-export/v1.schema.json");
const V3_SCHEMA: &str = include_str!("../../../../schemas/config-export/v3.schema.json");

/// Known export modules/fields from the v1/v2/v3 schemas that this backend
/// does not persist or enforce yet. Encountering one blocks import with an
/// explicit `unsupportedModules` preview entry instead of silently dropping it.
pub(crate) const UNSUPPORTED_SETTINGS_KEYS: [&str; 9] = [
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

pub(crate) const UNSUPPORTED_REGISTRATION_KEYS: [&str; 4] = [
    "sortOrder",
    "sortIndex",
    "allowedInputRoots",
    "notificationRouteRefs",
];


pub(crate) const FORBIDDEN_CREDENTIAL_KEYS: [&str; 23] = [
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

pub(crate) const FORBIDDEN_LOCAL_KEYS: [&str; 3] = ["devUiUrl", "pluginKv", "kv"];
pub(crate) const FORBIDDEN_ROOT_FIELDS: [&str; 4] = ["logs", "history", "gatewayAuditLedger", "artifacts"];

#[derive(Debug, Clone)]
pub(crate) struct ParsedSettings {
    pub(crate) theme: Option<String>,
    pub(crate) preferred_light_theme: Option<String>,
    pub(crate) preferred_dark_theme: Option<String>,
    pub(crate) density: Option<String>,
    pub(crate) passthrough_scalars: Vec<(String, Value)>,
    pub(crate) quiet_hours: Option<QuietHours>,
    pub(crate) gateway: Option<ExportGatewayConfig>,
    pub(crate) notification_channels: Option<Vec<ExportNotificationChannel>>,
    pub(crate) notification_routes: Option<Vec<ExportNotificationRoute>>,
    pub(crate) ai_providers: Option<Vec<ExportAiProvider>>,
    pub(crate) model_routes: Option<Vec<ExportModelRoute>>,
    pub(crate) external_callers: Option<Vec<ExportExternalCaller>>,
}

impl ParsedSettings {
    pub(crate) fn has_module_settings(&self) -> bool {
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
pub(crate) struct ParsedConfig {
    pub(crate) format_version: i64,
    pub(crate) exported_at: Option<String>,
    pub(crate) settings: ParsedSettings,
    pub(crate) registrations: Vec<ParsedRegistration>,
    pub(crate) unsupported_modules: Vec<ConfigUnsupportedModule>,
}

pub(crate) fn parse_config_document(content: &str) -> Result<ParsedConfig, ConfigError> {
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

pub(crate) fn validate_with_schema(value: &Value, schema_text: &str, detail: &str) -> Result<(), ConfigError> {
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

pub(crate) fn validate_v2(value: &Value) -> Result<(), ConfigError> {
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


pub(crate) fn scan_forbidden(value: &Value, path: &str, is_root: bool) -> Result<(), ConfigError> {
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

pub(crate) fn parse_module_value<T: serde::de::DeserializeOwned>(
    value: &Value,
    label: &str,
) -> Result<T, ConfigError> {
    serde_json::from_value(value.clone()).map_err(|error| {
        ConfigError::validation("invalid_export", format!("{label} is invalid: {error}"))
    })
}

pub(crate) fn is_valid_manifest_id_text(raw: &str) -> bool {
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

pub(crate) fn is_valid_model_alias(raw: &str) -> bool {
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

pub(crate) fn validate_http_url_config(raw: &str, field: &str) -> Result<(), ConfigError> {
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


pub(crate) fn parse_settings(normalized: &Value) -> Result<ParsedSettings, ConfigError> {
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

pub(crate) fn looks_like_credential_key(key: &str) -> bool {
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

pub(crate) fn sanitize_export_params(value: &Value) -> Value {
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

pub(crate) fn sanitize_scheduled_inputs(map: &Map<String, Value>) -> Map<String, Value> {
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

pub(crate) fn collect_unsupported_modules(
    parsed: &ParsedConfig,
) -> Result<Vec<ConfigUnsupportedModule>, ConfigError> {
    Ok(parsed.unsupported_modules.clone())
}

pub(crate) fn is_empty_config_value(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Array(items) => items.is_empty(),
        Value::Object(map) => map.is_empty(),
        Value::String(text) => text.is_empty(),
        _ => false,
    }
}

pub(crate) fn detect_unsupported_modules(root: &Value) -> Vec<ConfigUnsupportedModule> {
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

pub(crate) fn forbidden_credential_key(key: &str) -> bool {
    FORBIDDEN_CREDENTIAL_KEYS.contains(&key)
}


pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        output.push_str(&format!("{byte:02x}"));
    }
    output
}

/// Builds the deterministic preview fingerprint token used to detect stale
/// apply requests (preview token guard).
pub(crate) fn preview_token_for(
    content: &str,
    settings_diff: &[ConfigSettingChange],
    theme_fallbacks: &[ConfigThemeFallback],
    items: &[ConfigImportPreviewItem],
    unsupported_modules: &[ConfigUnsupportedModule],
) -> Result<String, ConfigError> {
    let fingerprint = json!({
        "content": content,
        "settingsDiff": settings_diff,
        "themeFallbacks": theme_fallbacks,
        "registrations": items,
        "unsupportedModules": unsupported_modules,
    });
    let fingerprint_json = serde_json::to_string(&fingerprint)
        .map_err(|error| ConfigError::storage(format!("serialize preview: {error}")))?;
    Ok(sha256_hex(fingerprint_json.as_bytes()))
}

