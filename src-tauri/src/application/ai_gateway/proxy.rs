//! Chat completion proxying: admission, SSE usage parsing, failover and
//! the plugin bridge entry point.

use super::*;
use super::audit::{insert_audit, AuditInsert};
use super::callers::load_caller;
use super::policy::{load_policy, PrincipalPolicy};
use super::providers::load_provider;
use super::quota::allow_sliding;
use super::routes::load_route_by_alias;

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

// ---------------------------------------------------------------------------
// Proxy request helpers
// ---------------------------------------------------------------------------

pub(super) const ACTION_CHAT_COMPLETIONS: &str = "chat.completions";
pub(super) const ACTION_MODELS_LIST: &str = "models.list";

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

impl AiGateway {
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

// Re-export WinHttpTransport convenience for Lifecycle wiring.
pub type DefaultAiTransport = WinHttpTransport;
