//! Plugin AI gateway host bridge commands (`window.pm.ai.*`).

use crate::application::ai_gateway::{AiGateway, ProxyResponse};
use crate::application::plugins::PluginHostService;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::super::error::{plugin_bridge_invalid_argument, IpcError, IpcErrorCode};
use super::super::state::{run_blocking, AppState};

/// `window.pm.ai.*` DTOs (PMSP §6.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PluginAiModel {
    pub alias: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PluginAiModels {
    pub default_model: Option<String>,
    pub models: Vec<PluginAiModel>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PluginAiUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PluginAiChatResponse {
    pub id: String,
    pub model: String,
    pub content: String,
    pub finish_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<PluginAiUsage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PluginAiStreamChunk {
    pub delta: String,
    #[serde(default)]
    pub finish_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PluginAiStreamResult {
    pub chunks: Vec<PluginAiStreamChunk>,
    pub response: PluginAiChatResponse,
}

struct ValidatedPluginAiChat {
    model: Option<String>,
    messages: Vec<Value>,
    temperature: Option<Value>,
    max_tokens: Option<u64>,
}

fn validate_plugin_ai_chat_request(request: Value) -> Result<ValidatedPluginAiChat, IpcError> {
    let Some(object) = request.as_object() else {
        return Err(plugin_bridge_invalid_argument(
            "AI chat request must be a JSON object",
        ));
    };
    if let Some(extra) = object
        .keys()
        .find(|key| !matches!(key.as_str(), "model" | "messages" | "temperature" | "max_tokens"))
    {
        return Err(plugin_bridge_invalid_argument(format!(
            "unexpected AI chat request field `{extra}`"
        )));
    }
    let model = match object.get("model") {
        None | Some(Value::Null) => None,
        Some(Value::String(raw)) if !raw.trim().is_empty() => Some(raw.trim().to_string()),
        Some(_) => {
            return Err(plugin_bridge_invalid_argument(
                "model must be a non-empty string",
            ))
        }
    };
    let Some(Value::Array(items)) = object.get("messages") else {
        return Err(plugin_bridge_invalid_argument(
            "messages must be a non-empty array",
        ));
    };
    if items.is_empty() {
        return Err(plugin_bridge_invalid_argument(
            "messages must be a non-empty array",
        ));
    }
    let mut messages = Vec::with_capacity(items.len());
    for item in items {
        let Some(message) = item.as_object() else {
            return Err(plugin_bridge_invalid_argument(
                "each message must be an object with role and content",
            ));
        };
        if let Some(extra) = message
            .keys()
            .find(|key| !matches!(key.as_str(), "role" | "content"))
        {
            return Err(plugin_bridge_invalid_argument(format!(
                "unexpected message field `{extra}`"
            )));
        }
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .filter(|role| matches!(*role, "system" | "user" | "assistant"));
        let Some(role) = role else {
            return Err(plugin_bridge_invalid_argument(
                "message role must be system, user or assistant",
            ));
        };
        let Some(content) = message.get("content").and_then(Value::as_str) else {
            return Err(plugin_bridge_invalid_argument(
                "message content must be a string",
            ));
        };
        messages.push(json!({"role": role, "content": content}));
    }
    let temperature = match object.get("temperature") {
        None | Some(Value::Null) => None,
        Some(Value::Number(number)) if number.as_f64().is_some() => {
            Some(Value::Number(number.clone()))
        }
        Some(_) => {
            return Err(plugin_bridge_invalid_argument(
                "temperature must be a number",
            ))
        }
    };
    let max_tokens = match object.get("max_tokens") {
        None | Some(Value::Null) => None,
        Some(Value::Number(number)) => match number.as_u64() {
            Some(value) if value >= 1 => Some(value),
            _ => {
                return Err(plugin_bridge_invalid_argument(
                    "max_tokens must be a positive integer",
                ))
            }
        },
        Some(_) => {
            return Err(plugin_bridge_invalid_argument(
                "max_tokens must be a positive integer",
            ))
        }
    };
    Ok(ValidatedPluginAiChat {
        model,
        messages,
        temperature,
        max_tokens,
    })
}

fn build_plugin_gateway_request(
    validated: ValidatedPluginAiChat,
    model: &str,
    stream: bool,
) -> Value {
    let mut object = Map::new();
    object.insert("model".to_string(), json!(model));
    object.insert("messages".to_string(), Value::Array(validated.messages));
    if let Some(temperature) = validated.temperature {
        object.insert("temperature".to_string(), temperature);
    }
    if let Some(max_tokens) = validated.max_tokens {
        object.insert("max_tokens".to_string(), json!(max_tokens));
    }
    if stream {
        object.insert("stream".to_string(), json!(true));
    }
    Value::Object(object)
}

fn plugin_ai_usage_from_value(value: &Value) -> Option<PluginAiUsage> {
    let usage = value.get("usage")?;
    if !usage.is_object() {
        return None;
    }
    let prompt = usage
        .get("prompt_tokens")
        .or_else(|| usage.get("input_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let completion = usage
        .get("completion_tokens")
        .or_else(|| usage.get("output_tokens"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let total = usage
        .get("total_tokens")
        .and_then(Value::as_u64)
        .unwrap_or_else(|| prompt.saturating_add(completion));
    Some(PluginAiUsage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: total,
    })
}

fn plugin_ai_usage_from_response(response: &ProxyResponse) -> Option<PluginAiUsage> {
    if response.input_tokens.is_none() && response.output_tokens.is_none() {
        return None;
    }
    let prompt = response.input_tokens.unwrap_or(0);
    let completion = response.output_tokens.unwrap_or(0);
    Some(PluginAiUsage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: prompt.saturating_add(completion),
    })
}

struct ParsedPluginAiStream {
    chunks: Vec<PluginAiStreamChunk>,
    content: String,
    finish_reason: Option<String>,
    usage: Option<PluginAiUsage>,
    id: Option<String>,
}

fn parse_plugin_ai_stream(body: &str) -> ParsedPluginAiStream {
    let mut parsed = ParsedPluginAiStream {
        chunks: Vec::new(),
        content: String::new(),
        finish_reason: None,
        usage: None,
        id: None,
    };
    for line in body.lines() {
        let line = line.trim();
        let Some(payload) = line.strip_prefix("data:") else {
            continue;
        };
        let payload = payload.trim();
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(payload) else {
            continue;
        };
        if parsed.id.is_none() {
            parsed.id = value
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string);
        }
        if let Some(usage) = plugin_ai_usage_from_value(&value) {
            parsed.usage = Some(usage);
        }
        let Some(choice) = value
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
        else {
            continue;
        };
        let text = choice
            .get("delta")
            .and_then(|delta| delta.get("content"))
            .and_then(Value::as_str)
            .or_else(|| {
                choice
                    .get("message")
                    .and_then(|message| message.get("content"))
                    .and_then(Value::as_str)
            });
        let finish = choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(text) = text {
            if !text.is_empty() {
                parsed.content.push_str(text);
                parsed.chunks.push(PluginAiStreamChunk {
                    delta: text.to_string(),
                    finish_reason: finish.clone(),
                });
            }
        }
        if let Some(reason) = finish {
            parsed.finish_reason = Some(reason.clone());
            let already_marked = parsed
                .chunks
                .last()
                .is_some_and(|chunk| chunk.finish_reason.as_deref() == Some(reason.as_str()));
            if !already_marked {
                parsed.chunks.push(PluginAiStreamChunk {
                    delta: String::new(),
                    finish_reason: Some(reason),
                });
            }
        }
    }
    parsed
}

fn plugin_ai_proxy_error(response: &ProxyResponse) -> IpcError {
    let body = response.json_body();
    let error = body.as_ref().and_then(|value| value.get("error"));
    let code = response
        .error_code
        .clone()
        .or_else(|| {
            error
                .and_then(|value| value.get("code"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_default();
    let message = error
        .and_then(|value| value.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("AI gateway request failed")
        .to_string();
    let (ipc_code, detail) = match code.as_str() {
        "invalid_request" | "max_tokens_exceeded" | "upstream_rejected" => {
            (IpcErrorCode::Validation, "invalid_argument")
        }
        "model_forbidden" | "policy_disabled" | "token_scope_forbidden" => {
            (IpcErrorCode::Forbidden, "forbidden")
        }
        "model_not_found" => (IpcErrorCode::NotFound, "not_found"),
        "rpm_limit" | "daily_request_limit" | "daily_token_limit" => {
            (IpcErrorCode::QuotaExceeded, "quota_exceeded")
        }
        "concurrency_limit" => (IpcErrorCode::Conflict, "concurrency_limit"),
        "upstream_unavailable" => (IpcErrorCode::Unavailable, "gateway_unavailable"),
        "storage" => (IpcErrorCode::Storage, "storage"),
        _ => match response.status_code {
            400 => (IpcErrorCode::Validation, "invalid_argument"),
            401 | 403 => (IpcErrorCode::Forbidden, "forbidden"),
            404 => (IpcErrorCode::NotFound, "not_found"),
            429 => (IpcErrorCode::QuotaExceeded, "quota_exceeded"),
            502 | 503 => (IpcErrorCode::Unavailable, "gateway_unavailable"),
            _ => (IpcErrorCode::Internal, "internal_error"),
        },
    };
    IpcError::new(ipc_code, message).with_detail(detail)
}

impl AppState {
    // -- window.pm AI gateway (PMSP §6.2 / doc/03 §27.3) -------------------

    fn require_plugin_ai_access(&self, registration_id: &str) -> Result<(), IpcError> {
        let db = self.lifecycle.database();
        let detail = PluginHostService::new(&db)
            .package_detail(registration_id)
            .map_err(IpcError::from)?;
        if !detail.trusted
            || !detail.available
            || !detail
                .permissions
                .iter()
                .any(|permission| permission == "ai.gateway")
        {
            return Err(IpcError::new(
                IpcErrorCode::Forbidden,
                "ai.gateway permission is required",
            )
            .with_detail("forbidden"));
        }
        Ok(())
    }

    fn require_gateway_enabled(&self) -> Result<(), IpcError> {
        let settings = self
            .ai_gateway()
            .get_gateway_settings()
            .map_err(IpcError::from)?;
        if !settings.enabled {
            return Err(IpcError::new(
                IpcErrorCode::Unavailable,
                "AI gateway is not enabled",
            )
            .with_detail("gateway_unavailable"));
        }
        Ok(())
    }

    fn resolve_plugin_chat_model(
        gateway: &AiGateway,
        registration_id: &str,
        requested: Option<String>,
    ) -> Result<String, IpcError> {
        if let Some(model) = requested {
            return Ok(model);
        }
        let policy = gateway
            .get_script_ai_policy(registration_id)
            .map_err(IpcError::from)?;
        match policy {
            Some(policy) if policy.enabled => policy.default_model.ok_or_else(|| {
                plugin_bridge_invalid_argument("defaultModel is null; request.model is required")
            }),
            Some(_) => Err(IpcError::new(
                IpcErrorCode::Forbidden,
                "script AI policy is disabled",
            )
            .with_detail("forbidden")),
            None => Err(IpcError::new(
                IpcErrorCode::Forbidden,
                "script AI policy is not configured",
            )
            .with_detail("forbidden")),
        }
    }

    fn complete_plugin_chat(
        response: ProxyResponse,
        alias: &str,
        stream: bool,
    ) -> Result<PluginAiStreamResult, IpcError> {
        if response.status_code != 200 {
            return Err(plugin_ai_proxy_error(&response));
        }
        if stream {
            let parsed = parse_plugin_ai_stream(&response.body);
            let usage = parsed
                .usage
                .or_else(|| plugin_ai_usage_from_response(&response));
            let id = parsed.id.unwrap_or_else(|| {
                format!("chatcmpl-{}", response.audit_id.unwrap_or_default())
            });
            let chat = PluginAiChatResponse {
                id,
                model: alias.to_string(),
                content: parsed.content,
                finish_reason: parsed.finish_reason,
                usage,
            };
            return Ok(PluginAiStreamResult {
                chunks: parsed.chunks,
                response: chat,
            });
        }
        let body: Value = serde_json::from_str(&response.body).map_err(|_| {
            IpcError::new(
                IpcErrorCode::Internal,
                "AI gateway response is not valid JSON",
            )
            .with_detail("internal_error")
        })?;
        let id = body
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| {
                format!("chatcmpl-{}", response.audit_id.unwrap_or_default())
            });
        let choice = body
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first());
        let content = choice
            .and_then(|choice| choice.get("message"))
            .and_then(|message| message.get("content"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let finish_reason = choice
            .and_then(|choice| choice.get("finish_reason"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let usage = plugin_ai_usage_from_value(&body)
            .or_else(|| plugin_ai_usage_from_response(&response));
        Ok(PluginAiStreamResult {
            chunks: Vec::new(),
            response: PluginAiChatResponse {
                id,
                model: alias.to_string(),
                content,
                finish_reason,
                usage,
            },
        })
    }

    pub fn plugin_ai_models(&self, registration_id: &str) -> Result<PluginAiModels, IpcError> {
        self.require_plugin_ai_access(registration_id)?;
        self.require_gateway_enabled()?;
        let gateway = self.ai_gateway();
        let policy = gateway
            .get_script_ai_policy(registration_id)
            .map_err(IpcError::from)?
            .ok_or_else(|| {
                IpcError::new(
                    IpcErrorCode::Forbidden,
                    "script AI policy is not configured",
                )
                .with_detail("forbidden")
            })?;
        if !policy.enabled {
            return Err(IpcError::new(
                IpcErrorCode::Forbidden,
                "script AI policy is disabled",
            )
            .with_detail("forbidden"));
        }
        let routes = gateway.list_ai_model_routes().map_err(IpcError::from)?;
        let enabled: Vec<&str> = routes
            .iter()
            .filter(|route| route.enabled)
            .map(|route| route.alias.as_str())
            .collect();
        let models = policy
            .allowed_models
            .iter()
            .filter(|alias| enabled.iter().any(|candidate| candidate == &alias.as_str()))
            .map(|alias| PluginAiModel {
                alias: alias.clone(),
                label: None,
            })
            .collect();
        Ok(PluginAiModels {
            default_model: policy.default_model,
            models,
        })
    }

    pub fn plugin_ai_chat(
        &self,
        registration_id: &str,
        request: Value,
    ) -> Result<PluginAiChatResponse, IpcError> {
        self.require_plugin_ai_access(registration_id)?;
        self.require_gateway_enabled()?;
        let validated = validate_plugin_ai_chat_request(request)?;
        let gateway = self.ai_gateway();
        let alias = Self::resolve_plugin_chat_model(&gateway, registration_id, validated.model.clone())?;
        let gateway_request = build_plugin_gateway_request(validated, &alias, false);
        let response = gateway.proxy_chat_completion_for_plugin(registration_id, gateway_request);
        Ok(Self::complete_plugin_chat(response, &alias, false)?.response)
    }

    pub fn plugin_ai_chat_stream(
        &self,
        registration_id: &str,
        request: Value,
    ) -> Result<PluginAiStreamResult, IpcError> {
        self.require_plugin_ai_access(registration_id)?;
        self.require_gateway_enabled()?;
        let validated = validate_plugin_ai_chat_request(request)?;
        let gateway = self.ai_gateway();
        let alias = Self::resolve_plugin_chat_model(&gateway, registration_id, validated.model.clone())?;
        let gateway_request = build_plugin_gateway_request(validated, &alias, true);
        let response = gateway.proxy_chat_completion_for_plugin(registration_id, gateway_request);
        Self::complete_plugin_chat(response, &alias, true)
    }

    pub fn abort_plugin_ai_stream(
        &self,
        registration_id: &str,
        stream_id: &str,
    ) -> Result<(), IpcError> {
        self.require_plugin_ai_access(registration_id)?;
        if stream_id.trim().is_empty() {
            return Err(plugin_bridge_invalid_argument(
                "streamId must be a non-empty string",
            ));
        }
        Ok(())
    }
}
#[tauri::command]
#[specta::specta]
pub async fn plugin_ai_models(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<PluginAiModels, IpcError> {
    run_blocking(state, move |app| app.plugin_ai_models(&registration_id)).await
}
#[tauri::command]
#[specta::specta]
pub async fn plugin_ai_chat(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    request: Value,
) -> Result<PluginAiChatResponse, IpcError> {
    run_blocking(state, move |app| {
        app.plugin_ai_chat(&registration_id, request)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn plugin_ai_chat_stream(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    request: Value,
) -> Result<PluginAiStreamResult, IpcError> {
    run_blocking(state, move |app| {
        app.plugin_ai_chat_stream(&registration_id, request)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn abort_plugin_ai_stream(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    stream_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| {
        app.abort_plugin_ai_stream(&registration_id, &stream_id)
    })
    .await
}
