//! AI provider management: DTOs, validation, credential protection,
//! persistence and connectivity testing.

use super::*;
use super::routes::load_routes;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ProviderTestResult {
    pub ok: bool,
    pub status_code: Option<u16>,
    pub latency_ms: u64,
    pub error_summary: Option<String>,
}

#[derive(Debug, Clone)]
pub(super) struct StoredProvider {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) base_url: String,
    pub(super) api_key_ciphertext: Option<Vec<u8>>,
    pub(super) timeout_seconds: u32,
    pub(super) enabled: bool,
    pub(super) models: Vec<String>,
    pub(super) created_at: String,
    pub(super) updated_at: String,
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

    pub(super) fn decrypt_api_key(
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

pub(super) fn load_provider(db: &Database, id: &str) -> Result<Option<StoredProvider>, AiGatewayError> {
    let sql = format!("{PROVIDER_SELECT} WHERE id = ?1");
    let rows = db.read_json(&sql, &[&id])?;
    match rows.first() {
        Some(row) => provider_from_row(row).map(Some),
        None => Ok(None),
    }
}

impl AiGateway {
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
