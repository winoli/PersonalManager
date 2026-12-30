use super::*;
pub(crate) fn config_default_control_rpm() -> u32 {
    DEFAULT_CONTROL_RPM_LIMIT
}

pub(crate) fn config_default_max_concurrent() -> u32 {
    DEFAULT_MAX_CONCURRENT_STREAMS
}

pub(crate) fn config_default_max_tokens() -> u32 {
    DEFAULT_MAX_TOKENS_PER_REQUEST
}


pub(crate) fn config_default_gateway_port() -> u16 {
    17890
}

pub(crate) fn config_default_loopback() -> String {
    "127.0.0.1".to_string()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExportGatewayConfig {
    #[serde(default = "config_default_gateway_port")]
    pub(crate) port: u16,
    #[serde(default)]
    pub(crate) auto_start: bool,
    #[serde(default = "config_default_loopback")]
    pub(crate) listen_host: String,
}

impl ExportGatewayConfig {
    pub(crate) fn from_settings(settings: &GatewaySettings) -> Self {
        Self {
            port: settings.port,
            auto_start: settings.auto_start,
            listen_host: settings.listen_host.clone(),
        }
    }

    pub(crate) fn validate(&self) -> Result<(), ConfigError> {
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

    pub(crate) fn to_settings(&self, enabled: bool) -> GatewaySettings {
        GatewaySettings {
            enabled,
            auto_start: self.auto_start,
            port: self.port,
            listen_host: "127.0.0.1".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExportAiProvider {
    pub(crate) name: String,
    pub(crate) base_url: String,
    #[serde(default = "config_default_provider_timeout")]
    pub(crate) timeout_seconds: u32,
    #[serde(default = "config_default_true")]
    pub(crate) enabled: bool,
    #[serde(default)]
    pub(crate) models: Vec<String>,
    #[serde(default)]
    pub(crate) credentials_redacted: bool,
}

pub(crate) fn config_default_provider_timeout() -> u32 {
    DEFAULT_PROVIDER_TIMEOUT_SECONDS
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExportModelTarget {
    pub(crate) provider_name: String,
    pub(crate) model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) priority: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExportModelRoute {
    pub(crate) alias: String,
    #[serde(default = "config_default_true")]
    pub(crate) enabled: bool,
    pub(crate) targets: Vec<ExportModelTarget>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExportExternalCaller {
    pub(crate) name: String,
    #[serde(default = "config_default_true")]
    pub(crate) enabled: bool,
    #[serde(default = "config_default_control_rpm")]
    pub(crate) control_rpm_limit: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) token_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) default_model: Option<String>,
    #[serde(default)]
    pub(crate) allowed_models: Vec<String>,
    #[serde(default = "config_default_max_concurrent")]
    pub(crate) max_concurrent_streams: u32,
    #[serde(default)]
    pub(crate) rpm_limit: u32,
    #[serde(default)]
    pub(crate) daily_request_limit: u64,
    #[serde(default)]
    pub(crate) daily_token_limit: u64,
    #[serde(default = "config_default_max_tokens")]
    pub(crate) max_tokens_per_request: u32,
    #[serde(default)]
    pub(crate) credentials_redacted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct ExportAiPolicy {
    pub(crate) enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) default_model: Option<String>,
    pub(crate) allowed_models: Vec<String>,
    pub(crate) max_concurrent_streams: u32,
    pub(crate) rpm_limit: u32,
    pub(crate) daily_request_limit: u64,
    pub(crate) daily_token_limit: u64,
    pub(crate) max_tokens_per_request: u32,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExportGrantSet {
    pub(crate) read: bool,
    pub(crate) trigger: bool,
    pub(crate) stop: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExportGrant {
    pub(crate) principal_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) principal_manifest_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) external_caller_name: Option<String>,
    pub(crate) grants: ExportGrantSet,
}

pub(crate) fn local_gateway(db: &Database) -> Result<GatewaySettings, ConfigError> {
        let rows = db.read_json(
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

pub(crate) fn export_ai_providers(db: &Database) -> Result<Vec<ExportAiProvider>, ConfigError> {
        let rows = db.read_json(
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

pub(crate) fn export_model_routes(db: &Database) -> Result<Vec<ExportModelRoute>, ConfigError> {
        let provider_names: HashMap<String, String> = db
            .read_json("SELECT id, name FROM ai_providers ORDER BY created_at, id", &[])?
            .into_iter()
            .map(|row| (row_text(&row, "id"), row_text(&row, "name")))
            .collect();
        let rows = db.read_json(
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

pub(crate) fn export_external_callers(db: &Database) -> Result<Vec<ExportExternalCaller>, ConfigError> {
        let rows = db.read_json(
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

pub(crate) fn export_ai_policy(db: &Database, registration_id: &str) -> Result<Option<ExportAiPolicy>, ConfigError> {
        let rows = db.read_json(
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

pub(crate) fn export_registration_grants(db: &Database, registration_id: &str) -> Result<Vec<ExportGrant>, ConfigError> {
        let rows = db.read_json(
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
                    let names = db.read_json(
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
                    let manifests = db.read_json(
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

pub(crate) fn parse_ai_providers(value: &Value) -> Result<Vec<ExportAiProvider>, ConfigError> {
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

pub(crate) fn parse_model_routes(value: &Value) -> Result<Vec<ExportModelRoute>, ConfigError> {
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

pub(crate) fn parse_external_callers(value: &Value) -> Result<Vec<ExportExternalCaller>, ConfigError> {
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


pub(crate) fn validate_ai_policy(policy: &mut ExportAiPolicy, label: &str) -> Result<(), ConfigError> {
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

/// Config-section codec for gateway settings, AI providers, model routes,
/// external callers and the authorization grant matrix.
pub(crate) struct GatewayCodec;

impl ConfigSectionCodec for GatewayCodec {
    fn section(&self) -> &'static str {
        "gateway"
    }

    fn keys(&self) -> &'static [&'static str] {
        &[
            "gateway",
            "aiProviders",
            "modelRoutes",
            "externalCallers",
        ]
    }

    fn export(&self, db: &Database) -> Result<Value, ConfigError> {
        let mut map = Map::new();
        let gateway = ExportGatewayConfig::from_settings(&local_gateway(db)?);
        map.insert(
            "gateway".to_string(),
            serde_json::to_value(&gateway)
                .map_err(|error| ConfigError::storage(error.to_string()))?,
        );
        map.insert(
            "aiProviders".to_string(),
            serde_json::to_value(export_ai_providers(db)?)
                .map_err(|error| ConfigError::storage(error.to_string()))?,
        );
        map.insert(
            "modelRoutes".to_string(),
            serde_json::to_value(export_model_routes(db)?)
                .map_err(|error| ConfigError::storage(error.to_string()))?,
        );
        map.insert(
            "externalCallers".to_string(),
            serde_json::to_value(export_external_callers(db)?)
                .map_err(|error| ConfigError::storage(error.to_string()))?,
        );
        Ok(Value::Object(map))
    }

    fn validate_and_diff(
        &self,
        db: &Database,
        incoming: &Value,
    ) -> Result<Vec<ConfigSettingChange>, ConfigError> {
        let mut changes = Vec::new();
        let Some(object) = incoming.as_object() else {
            return Err(ConfigError::validation(
                "invalid_export",
                "settings section must be an object",
            ));
        };
        if let Some(value) = object.get("gateway").filter(|value| !value.is_null()) {
            let incoming_gateway: ExportGatewayConfig =
                parse_module_value(value, "settings.gateway")?;
            incoming_gateway.validate()?;
            let local = ExportGatewayConfig::from_settings(&local_gateway(db)?);
            push_setting_change(
                &mut changes,
                "gateway",
                serde_json::to_value(&local)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
                Some(
                    serde_json::to_value(&incoming_gateway)
                        .map_err(|error| ConfigError::storage(error.to_string()))?,
                ),
            );
        }
        if let Some(value) = object.get("aiProviders").filter(|value| !value.is_null()) {
            let incoming = parse_ai_providers(value)?;
            let local = export_ai_providers(db)?;
            push_setting_change(
                &mut changes,
                "aiProviders",
                serde_json::to_value(&local)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
                Some(
                    serde_json::to_value(&incoming)
                        .map_err(|error| ConfigError::storage(error.to_string()))?,
                ),
            );
        }
        if let Some(value) = object.get("modelRoutes").filter(|value| !value.is_null()) {
            let incoming = parse_model_routes(value)?;
            let local = export_model_routes(db)?;
            push_setting_change(
                &mut changes,
                "modelRoutes",
                serde_json::to_value(&local)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
                Some(
                    serde_json::to_value(&incoming)
                        .map_err(|error| ConfigError::storage(error.to_string()))?,
                ),
            );
        }
        if let Some(value) = object
            .get("externalCallers")
            .filter(|value| !value.is_null())
        {
            let incoming = parse_external_callers(value)?;
            let local = export_external_callers(db)?;
            push_setting_change(
                &mut changes,
                "externalCallers",
                serde_json::to_value(&local)
                    .map_err(|error| ConfigError::storage(error.to_string()))?,
                Some(
                    serde_json::to_value(&incoming)
                        .map_err(|error| ConfigError::storage(error.to_string()))?,
                ),
            );
        }
        Ok(changes)
    }

    fn apply(
        &self,
        tx: &Transaction<'_>,
        ctx: &SectionApplyContext<'_>,
    ) -> Result<(), ConfigError> {
        let Some(settings) = ctx.settings else {
            return Ok(());
        };
        if let Some(gateway) = &settings.gateway {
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
            let settings_value = gateway.to_settings(enabled);
            let encoded = serde_json::to_string(&settings_value)
                .map_err(|error| ConfigError::storage(error.to_string()))?;
            upsert_setting_tx(tx, "gateway", &encoded)?;
        }
        if let Some(providers) = &settings.ai_providers {
            apply_ai_providers_tx(tx, providers, ctx.ts)?;
        }
        if let Some(routes) = &settings.model_routes {
            apply_model_routes_tx(tx, routes, ctx.ts)?;
        }
        if let Some(callers) = &settings.external_callers {
            apply_external_callers_tx(tx, callers, ctx.ts)?;
        }
        Ok(())
    }
}
