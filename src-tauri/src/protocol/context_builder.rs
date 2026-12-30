//! Runtime context and environment construction for task, service and plugin
//! action processes (doc/03 搂6鈥?, 搂23; schemas/pmsp/v1/runtime-context).
//!
//! The builder emits only fields allowed by the *negotiated* Core version,
//! never copies the manifest target blindly, keeps task/service/plugin-action
//! context objects mutually exclusive, and validates every produced context
//! with the embedded offline Draft 2020-12 schema before returning it.
//! `PM_AI_TOKEN` is only ever placed in the process environment, never in the
//! context JSON.

use crate::protocol::event_parser::{ProtocolVersion, ScriptKind};
use crate::protocol::manifest_loader::{InputSpec, InputType, Manifest, Negotiated};
use crate::protocol::path_resolver::validate_local_drive_absolute_path;
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;
use uuid::Uuid;

const MAX_ACTION_PAYLOAD_BYTES: usize = 64 * 1024;
#[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
const MAX_PATH_UTF16: usize = 32_767;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextErrorKind {
    WrongKind,
    InvalidInput,
    InvalidAction,
    InvalidArgument,
    ProtocolIncompatible,
    SchemaViolation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextError {
    pub kind: ContextErrorKind,
    pub message: String,
}

impl ContextError {
    fn new(kind: ContextErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ContextError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}

impl std::error::Error for ContextError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextPaths {
    pub package_dir: String,
    pub run_dir: String,
    pub log_dir: String,
    pub cancel_file: String,
}

impl ContextPaths {
    pub fn new(
        package_dir: impl Into<String>,
        run_dir: impl Into<String>,
        log_dir: impl Into<String>,
        cancel_file: impl Into<String>,
    ) -> Self {
        Self {
            package_dir: package_dir.into(),
            run_dir: run_dir.into(),
            log_dir: log_dir.into(),
            cancel_file: cancel_file.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiGatewayContext {
    pub base_url: String,
    pub default_model: Option<String>,
    pub allowed_models: Vec<String>,
    /// Only used by [`build_environment`], never serialized into context.json.
    pub token: Option<String>,
}

impl AiGatewayContext {
    pub fn new(
        base_url: impl Into<String>,
        default_model: Option<&str>,
        allowed_models: &[&str],
        token: Option<&str>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            default_model: default_model.map(str::to_owned),
            allowed_models: allowed_models.iter().map(|m| (*m).to_owned()).collect(),
            token: token.map(str::to_owned),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextBase {
    pub client_version: String,
    pub registration_id: Uuid,
    pub run_id: Uuid,
    pub started_at: DateTime<Utc>,
    pub locale: String,
    pub time_zone: String,
    pub paths: ContextPaths,
    pub grace_period_seconds: u32,
    pub ai_gateway: Option<AiGatewayContext>,
}

impl ContextBase {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        client_version: impl Into<String>,
        registration_id: Uuid,
        run_id: Uuid,
        started_at: DateTime<Utc>,
        locale: impl Into<String>,
        time_zone: impl Into<String>,
        paths: ContextPaths,
        grace_period_seconds: u32,
    ) -> Self {
        Self {
            client_version: client_version.into(),
            registration_id,
            run_id,
            started_at,
            locale: locale.into(),
            time_zone: time_zone.into(),
            paths,
            grace_period_seconds,
            ai_gateway: None,
        }
    }

    pub fn with_ai_gateway(mut self, gateway: AiGatewayContext) -> Self {
        self.ai_gateway = Some(gateway);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionInput {
    pub id: Uuid,
    pub attempt: u32,
    pub request_id: Option<String>,
}

impl ExecutionInput {
    pub fn new(id: Uuid, attempt: u32) -> Self {
        Self {
            id,
            attempt,
            request_id: None,
        }
    }

    pub fn with_request_id(mut self, request_id: impl Into<String>) -> Self {
        self.request_id = Some(request_id.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceInput {
    pub recovery_chain_id: Uuid,
    pub restart_attempt: u32,
}

impl ServiceInput {
    pub fn new(recovery_chain_id: Uuid, restart_attempt: u32) -> Self {
        Self {
            recovery_chain_id,
            restart_attempt,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ActionInput {
    pub id: String,
    pub slot: String,
    pub payload: Value,
    pub target_registration_id: Option<Uuid>,
}

impl ActionInput {
    pub fn new(id: impl Into<String>, slot: impl Into<String>, payload: Value) -> Self {
        Self {
            id: id.into(),
            slot: slot.into(),
            payload,
            target_registration_id: None,
        }
    }

    pub fn with_target_registration_id(mut self, target: Option<Uuid>) -> Self {
        self.target_registration_id = target;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalCaller {
    pub id: String,
    pub name: String,
}

impl ExternalCaller {
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TriggerInput {
    Manual,
    Schedule { scheduled_at: DateTime<Utc> },
    AutoStart,
    Restart,
    Api { caller: ExternalCaller },
    Mcp { caller: ExternalCaller },
    Plugin { plugin_id: String, plugin_name: String },
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    PluginAction,
}

fn format_core(version: ProtocolVersion) -> String {
    format!("{}.{}", version.major, version.minor)
}

fn format_started_at(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn format_scheduled_at(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn runtime_context_schema() -> &'static jsonschema::Validator {
    static VALIDATOR: OnceLock<jsonschema::Validator> = OnceLock::new();
    VALIDATOR.get_or_init(|| {
        let raw = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../schemas/pmsp/v1/runtime-context.schema.json"
        ));
        let document: Value = serde_json::from_str(raw)
            .expect("embedded PMSP runtime context schema must be valid JSON");
        jsonschema::draft202012::options()
            .should_validate_formats(true)
            .build(&document)
            .expect("embedded PMSP runtime context schema must compile")
    })
}

/// Compile the embedded offline runtime context schema.
pub fn validate_runtime_context(value: &Value) -> Result<(), String> {
    runtime_context_schema()
        .iter_errors(value)
        .next()
        .map(|error| error.to_string())
        .map_or(Ok(()), Err)
}

fn input_error(message: impl Into<String>) -> ContextError {
    ContextError::new(ContextErrorKind::InvalidInput, message)
}

fn action_error(message: impl Into<String>) -> ContextError {
    ContextError::new(ContextErrorKind::InvalidAction, message)
}

fn normalize_input_value(input: &InputSpec, value: Value) -> Result<Value, ContextError> {
    match input.input_type {
        InputType::String | InputType::Text => {
            let Value::String(text) = value else {
                return Err(input_error(format!(
                    "input `{}` must be a string",
                    input.key
                )));
            };
            let default_max = if input.input_type == InputType::String {
                4096
            } else {
                32_768
            };
            let min_len = input.min_length.unwrap_or(0);
            let max_len = input.max_length.unwrap_or(default_max);
            let length = text.chars().count() as u64;
            if length < min_len || length > max_len {
                return Err(input_error(format!(
                    "input `{}` length {length} is outside {min_len}..={max_len}",
                    input.key
                )));
            }
            if let Some(pattern) = &input.pattern {
                let regex = regex::Regex::new(pattern).map_err(|e| {
                    input_error(format!("input `{}` pattern is invalid: {e}", input.key))
                })?;
                if !regex.is_match(&text) {
                    return Err(input_error(format!(
                        "input `{}` does not match its pattern",
                        input.key
                    )));
                }
            }
            Ok(Value::String(text))
        }
        InputType::Number => {
            let number = value.as_f64().ok_or_else(|| {
                input_error(format!("input `{}` must be a number", input.key))
            })?;
            if !number.is_finite() {
                return Err(input_error(format!(
                    "input `{}` must be a finite number",
                    input.key
                )));
            }
            if input.integer && number.fract() != 0.0 {
                return Err(input_error(format!(
                    "input `{}` must be an integer",
                    input.key
                )));
            }
            if input.min.is_some_and(|min| number < min) {
                return Err(input_error(format!(
                    "input `{}` is below min",
                    input.key
                )));
            }
            if input.max.is_some_and(|max| number > max) {
                return Err(input_error(format!(
                    "input `{}` is above max",
                    input.key
                )));
            }
            if input.integer {
                if number >= i64::MIN as f64 && number <= i64::MAX as f64 {
                    Ok(Value::from(number as i64))
                } else {
                    Err(input_error(format!(
                        "input `{}` integer is out of range",
                        input.key
                    )))
                }
            } else {
                serde_json::Number::from_f64(number)
                    .map(Value::Number)
                    .ok_or_else(|| {
                        input_error(format!("input `{}` must be a finite number", input.key))
                    })
            }
        }
        InputType::Boolean => match value {
            Value::Bool(flag) => Ok(Value::Bool(flag)),
            _ => Err(input_error(format!(
                "input `{}` must be a boolean",
                input.key
            ))),
        },
        InputType::Select => {
            let Value::String(selected) = value else {
                return Err(input_error(format!(
                    "input `{}` must be a string option value",
                    input.key
                )));
            };
            if !input.options.iter().any(|option| option.value == selected) {
                return Err(input_error(format!(
                    "input `{}` value `{selected}` is not one of the declared options",
                    input.key
                )));
            }
            Ok(Value::String(selected))
        }
        InputType::File | InputType::Directory => {
            let Value::String(path) = value else {
                return Err(input_error(format!(
                    "input `{}` must be a path string",
                    input.key
                )));
            };
            validate_local_drive_absolute_path(&path).map_err(|e| {
                input_error(format!("input `{}` path is invalid: {e}", input.key))
            })?;
            if input.input_type == InputType::File && !input.extensions.is_empty() {
                let actual = Path::new(&path)
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .map(|ext| format!(".{}", ext.to_ascii_lowercase()))
                    .ok_or_else(|| {
                        input_error(format!(
                            "input `{}` file must match one of the declared extensions",
                            input.key
                        ))
                    })?;
                if !input
                    .extensions
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(&actual))
                {
                    return Err(input_error(format!(
                        "input `{}` file extension `{actual}` is not allowed",
                        input.key
                    )));
                }
            }
            let must_exist = input.must_exist.unwrap_or(true);
            if must_exist {
                let metadata = std::fs::metadata(&path).map_err(|_| {
                    input_error(format!(
                        "input `{}` path does not exist: `{path}`",
                        input.key
                    ))
                })?;
                let valid = if input.input_type == InputType::File {
                    metadata.is_file()
                } else {
                    metadata.is_dir()
                };
                if !valid {
                    return Err(input_error(format!(
                        "input `{}` path has the wrong type: `{path}`",
                        input.key
                    )));
                }
            }
            Ok(Value::String(path))
        }
    }
}

/// Normalize, default-fill and validate declared task inputs.
pub fn resolve_task_inputs(
    manifest: &Manifest,
    provided: &Map<String, Value>,
) -> Result<Map<String, Value>, ContextError> {
    let declared = manifest.inputs.as_deref().unwrap_or(&[]);
    let declared_keys: HashSet<&str> = declared.iter().map(|input| input.key.as_str()).collect();
    for key in provided.keys() {
        if !declared_keys.contains(key.as_str()) {
            return Err(input_error(format!(
                "input `{key}` is not declared by this manifest"
            )));
        }
    }
    let mut resolved = Map::new();
    for input in declared {
        let provided_value = provided.get(&input.key);
        let normalized = match provided_value {
            None | Some(Value::Null) => None,
            Some(Value::String(text))
                if text.is_empty()
                    && matches!(
                        input.input_type,
                        InputType::String
                            | InputType::Text
                            | InputType::Select
                            | InputType::File
                            | InputType::Directory
                    ) =>
            {
                None
            }
            Some(value) => Some(value.clone()),
        };
        let value = match normalized {
            Some(value) => value,
            None => {
                if let Some(default) = &input.default {
                    default.clone()
                } else if input.input_type == InputType::Boolean {
                    Value::Bool(false)
                } else if input.required {
                    return Err(input_error(format!(
                        "required input `{}` was not provided",
                        input.key
                    )));
                } else {
                    continue;
                }
            }
        };
        let value = normalize_input_value(input, value)?;
        resolved.insert(input.key.clone(), value);
    }
    Ok(resolved)
}

fn protocol_consistent(manifest: &Manifest, negotiated: &Negotiated) -> Result<(), ContextError> {
    if manifest.protocol_version.major != negotiated.core.major
        || !manifest.protocol_version.at_least(negotiated.core)
    {
        return Err(ContextError::new(
            ContextErrorKind::ProtocolIncompatible,
            format!(
                "negotiated Core {}.{} is outside manifest target {}.{}",
                negotiated.core.major,
                negotiated.core.minor,
                manifest.protocol_version.major,
                manifest.protocol_version.minor
            ),
        ));
    }
    Ok(())
}

fn ai_gateway_allowed(manifest: &Manifest) -> bool {
    manifest.kind != ScriptKind::Plugin || manifest.has_permission("ai.gateway")
}

fn ai_gateway_json(gateway: &AiGatewayContext) -> Value {
    let mut object = Map::new();
    object.insert("baseUrl".to_string(), json!(gateway.base_url));
    object.insert("allowedModels".to_string(), json!(gateway.allowed_models));
    if let Some(default_model) = &gateway.default_model {
        if !default_model.is_empty() {
            object.insert("defaultModel".to_string(), json!(default_model));
        }
    }
    Value::Object(object)
}

fn negotiated_json(negotiated: &Negotiated) -> Value {
    json!({
        "core": format_core(negotiated.core),
        "capabilities": negotiated.capability_strings(),
        "missingOptional": negotiated.missing_optional,
    })
}

fn base_context_json(
    manifest: &Manifest,
    negotiated: &Negotiated,
    base: &ContextBase,
    kind: &str,
) -> Map<String, Value> {
    let mut object = Map::new();
    object.insert(
        "protocolVersion".to_string(),
        json!(format_core(negotiated.core)),
    );
    object.insert("clientVersion".to_string(), json!(base.client_version));
    object.insert(
        "registrationId".to_string(),
        json!(base.registration_id.to_string()),
    );
    object.insert("packageId".to_string(), json!(manifest.id));
    object.insert("kind".to_string(), json!(kind));
    object.insert("runId".to_string(), json!(base.run_id.to_string()));
    if negotiated.core.at_least(ProtocolVersion::new(1, 3)) {
        object.insert("negotiated".to_string(), negotiated_json(negotiated));
    }
    object.insert(
        "startedAt".to_string(),
        json!(format_started_at(base.started_at)),
    );
    object.insert("locale".to_string(), json!(base.locale));
    object.insert("timeZone".to_string(), json!(base.time_zone));
    object.insert(
        "paths".to_string(),
        json!({
            "packageDir": base.paths.package_dir,
            "runDir": base.paths.run_dir,
            "logDir": base.paths.log_dir,
            "cancelFile": base.paths.cancel_file,
        }),
    );
    object.insert(
        "cancellation".to_string(),
        json!({"gracePeriodSeconds": base.grace_period_seconds}),
    );
    if negotiated.core.at_least(ProtocolVersion::new(1, 1)) && ai_gateway_allowed(manifest) {
        if let Some(gateway) = &base.ai_gateway {
            object.insert("aiGateway".to_string(), ai_gateway_json(gateway));
        }
    }
    object
}

fn external_trigger_json(
    trigger_type: &str,
    caller: &ExternalCaller,
    negotiated: ProtocolVersion,
) -> Value {
    if !negotiated.at_least(ProtocolVersion::new(1, 1)) {
        return json!({"type": "manual"});
    }
    if !negotiated.at_least(ProtocolVersion::new(1, 2)) {
        return json!({
            "type": trigger_type,
            "caller": {"id": caller.id, "name": caller.name}
        });
    }
    json!({
        "type": trigger_type,
        "caller": {"id": caller.id, "name": caller.name, "type": "external_caller"}
    })
}

fn plugin_trigger_json(
    plugin_id: &str,
    plugin_name: &str,
    negotiated: ProtocolVersion,
) -> Value {
    if !negotiated.at_least(ProtocolVersion::new(1, 1)) {
        return json!({"type": "manual"});
    }
    if !negotiated.at_least(ProtocolVersion::new(1, 2)) {
        return json!({
            "type": "api",
            "caller": {
                "id": format!("plugin:{plugin_id}"),
                "name": plugin_name
            }
        });
    }
    json!({
        "type": "plugin",
        "caller": {
            "id": plugin_id,
            "name": plugin_name,
            "type": "plugin"
        }
    })
}

fn trigger_json(
    trigger: &TriggerInput,
    kind: ScriptKind,
    negotiated: ProtocolVersion,
) -> Result<Value, ContextError> {
    let invalid = |message: &str| ContextError::new(ContextErrorKind::InvalidArgument, message);
    let value = match (kind, trigger) {
        (ScriptKind::Task, TriggerInput::Manual) | (ScriptKind::Service, TriggerInput::Manual) => {
            json!({"type": "manual"})
        }
        (ScriptKind::Task, TriggerInput::Schedule { scheduled_at }) => json!({
            "type": "schedule",
            "scheduledAt": format_scheduled_at(*scheduled_at)
        }),
        (ScriptKind::Service, TriggerInput::Schedule { .. }) => {
            return Err(invalid("service triggers do not support schedule/scheduledAt"))
        }
        (ScriptKind::Service, TriggerInput::AutoStart) => json!({"type": "auto-start"}),
        (ScriptKind::Service, TriggerInput::Restart) => json!({"type": "restart"}),
        (ScriptKind::Task, TriggerInput::AutoStart) | (ScriptKind::Task, TriggerInput::Restart) => {
            return Err(invalid("task triggers do not support auto-start or restart"))
        }
        (_, TriggerInput::Api { caller }) => external_trigger_json("api", caller, negotiated),
        (_, TriggerInput::Mcp { caller }) => external_trigger_json("mcp", caller, negotiated),
        (_, TriggerInput::Plugin { plugin_id, plugin_name }) => {
            plugin_trigger_json(plugin_id, plugin_name, negotiated)
        }
        (_, TriggerInput::PluginAction) => {
            return Err(invalid("plugin-action trigger is only valid for plugin actions"))
        }
        (ScriptKind::Plugin, _) => {
            return Err(invalid("plugin manifests only use fixed plugin-action triggers"))
        }
    };
    Ok(value)
}

fn execution_json(
    negotiated: ProtocolVersion,
    execution: &ExecutionInput,
) -> Result<Value, ContextError> {
    if execution.attempt == 0 {
        return Err(input_error("execution.attempt must be >= 1"));
    }
    let mut object = Map::new();
    object.insert("id".to_string(), json!(execution.id.to_string()));
    object.insert("attempt".to_string(), json!(execution.attempt));
    if negotiated.at_least(ProtocolVersion::new(1, 3)) {
        let request_id = execution.request_id.as_deref().ok_or_else(|| {
            input_error("Core >= 1.3 task execution requires execution.requestId")
        })?;
        object.insert("requestId".to_string(), json!(request_id));
    }
    Ok(Value::Object(object))
}

fn validate_and_finish_context(value: Value) -> Result<Value, ContextError> {
    validate_runtime_context(&value).map_err(|message| {
        ContextError::new(
            ContextErrorKind::SchemaViolation,
            format!("built runtime context failed offline schema validation: {message}"),
        )
    })?;
    Ok(value)
}

/// Build a task runtime context (doc/03 搂7.1, 搂7.3).
pub fn build_task_context(
    manifest: &Manifest,
    negotiated: &Negotiated,
    base: &ContextBase,
    execution: &ExecutionInput,
    trigger: &TriggerInput,
    inputs: &Map<String, Value>,
) -> Result<Value, ContextError> {
    if manifest.kind != ScriptKind::Task {
        return Err(ContextError::new(
            ContextErrorKind::WrongKind,
            "build_task_context requires kind: task",
        ));
    }
    protocol_consistent(manifest, negotiated)?;
    let trigger_value = trigger_json(trigger, ScriptKind::Task, negotiated.core)?;
    let execution_value = execution_json(negotiated.core, execution)?;
    let mut object = base_context_json(manifest, negotiated, base, "task");
    object.insert("execution".to_string(), execution_value);
    object.insert("trigger".to_string(), trigger_value);
    if let Some(declared_inputs) = &manifest.inputs {
        if !negotiated.core.at_least(ProtocolVersion::new(1, 1)) {
            return Err(ContextError::new(
                ContextErrorKind::ProtocolIncompatible,
                "inputs require negotiated Core >= 1.1",
            ));
        }
        if declared_inputs.is_empty() {
            return Err(input_error("manifest declares an empty inputs array"));
        }
        let resolved = resolve_task_inputs(manifest, inputs)?;
        object.insert("inputs".to_string(), Value::Object(resolved));
    } else if !inputs.is_empty() {
        return Err(input_error(
            "manifest does not declare inputs but input values were supplied",
        ));
    }
    validate_and_finish_context(Value::Object(object))
}

/// Build a service runtime context (doc/03 搂7.3).
pub fn build_service_context(
    manifest: &Manifest,
    negotiated: &Negotiated,
    base: &ContextBase,
    service: &ServiceInput,
    trigger: &TriggerInput,
) -> Result<Value, ContextError> {
    if manifest.kind != ScriptKind::Service {
        return Err(ContextError::new(
            ContextErrorKind::WrongKind,
            "build_service_context requires kind: service",
        ));
    }
    protocol_consistent(manifest, negotiated)?;
    let trigger_value = trigger_json(trigger, ScriptKind::Service, negotiated.core)?;
    let mut object = base_context_json(manifest, negotiated, base, "service");
    object.insert("trigger".to_string(), trigger_value);
    object.insert(
        "service".to_string(),
        json!({
            "sessionId": base.run_id.to_string(),
            "recoveryChainId": service.recovery_chain_id.to_string(),
            "restartAttempt": service.restart_attempt,
        }),
    );
    validate_and_finish_context(Value::Object(object))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlotCategory {
    Detail,
    Other,
}

fn valid_slot_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn validate_action_slot(slot: &str) -> Result<SlotCategory, ContextError> {
    let (slot_type, id) = if let Some(rest) = slot.strip_prefix("iframe:") {
        let (slot_type, id) = rest
            .split_once(':')
            .ok_or_else(|| action_error(format!("invalid action slot `{slot}`")))?;
        if !matches!(slot_type, "sidebarPage" | "dashboardWidget" | "detailTab") {
            return Err(action_error(format!("invalid iframe action slot `{slot}`")));
        }
        (slot_type, id)
    } else {
        let (slot_type, id) = slot
            .split_once(':')
            .ok_or_else(|| action_error(format!("invalid action slot `{slot}`")))?;
        if !matches!(
            slot_type,
            "sidebarPage" | "dashboardWidget" | "detailTab" | "detailAction"
        ) {
            return Err(action_error(format!("invalid action slot `{slot}`")));
        }
        (slot_type, id)
    };
    if !valid_slot_id(id) {
        return Err(action_error(format!("invalid action slot id in `{slot}`")));
    }
    Ok(if matches!(slot_type, "detailTab" | "detailAction") {
        SlotCategory::Detail
    } else {
        SlotCategory::Other
    })
}

/// Build a plugin action runtime context (doc/03 搂7.3).
pub fn build_plugin_action_context(
    manifest: &Manifest,
    negotiated: &Negotiated,
    base: &ContextBase,
    action: &ActionInput,
) -> Result<Value, ContextError> {
    if manifest.kind != ScriptKind::Plugin {
        return Err(ContextError::new(
            ContextErrorKind::WrongKind,
            "build_plugin_action_context requires kind: plugin",
        ));
    }
    protocol_consistent(manifest, negotiated)?;
    if !negotiated.core.at_least(ProtocolVersion::new(1, 2)) {
        return Err(ContextError::new(
            ContextErrorKind::ProtocolIncompatible,
            "plugin actions require negotiated Core >= 1.2",
        ));
    }
    if !manifest.actions.iter().any(|declared| declared.id == action.id) {
        return Err(action_error(format!(
            "action `{}` is not declared by this manifest",
            action.id
        )));
    }
    let category = validate_action_slot(&action.slot)?;
    match (category, action.target_registration_id) {
        (SlotCategory::Detail, None) => {
            return Err(action_error(
                "detailTab/detailAction contexts require targetRegistrationId",
            ))
        }
        (SlotCategory::Other, Some(_)) => {
            return Err(action_error(
                "targetRegistrationId is only valid for detailTab/detailAction contexts",
            ))
        }
        _ => {}
    }
    if !action.payload.is_object() {
        return Err(action_error("action payload must be a JSON object"));
    }
    let payload_size = serde_json::to_string(&action.payload)
        .map_err(|e| action_error(format!("action payload cannot be serialized: {e}")))?
        .len();
    if payload_size > MAX_ACTION_PAYLOAD_BYTES {
        return Err(action_error(format!(
            "action payload exceeds 64 KiB ({payload_size} bytes)"
        )));
    }

    let mut object = base_context_json(manifest, negotiated, base, "plugin");
    object.insert("trigger".to_string(), json!({"type": "plugin-action"}));
    object.insert(
        "action".to_string(),
        json!({
            "id": action.id,
            "slot": action.slot,
            "payload": action.payload,
            "targetRegistrationId": action
                .target_registration_id
                .map(|id| Value::String(id.to_string()))
                .unwrap_or(Value::Null),
        }),
    );
    validate_and_finish_context(Value::Object(object))
}

/// Build the injected process environment variables (doc/03 搂6).
pub fn build_environment(
    manifest: &Manifest,
    negotiated: &Negotiated,
    base: &ContextBase,
    context_file: &str,
) -> BTreeMap<String, String> {
    let mut environment = BTreeMap::new();
    environment.insert(
        "PM_PROTOCOL_VERSION".to_string(),
        negotiated.core_string(),
    );
    environment.insert("PM_CONTEXT_FILE".to_string(), context_file.to_string());
    environment.insert(
        "PM_PACKAGE_DIR".to_string(),
        base.paths.package_dir.clone(),
    );
    environment.insert("PM_RUN_DIR".to_string(), base.paths.run_dir.clone());
    environment.insert(
        "PM_CANCEL_FILE".to_string(),
        base.paths.cancel_file.clone(),
    );
    environment.insert("PM_RUN_ID".to_string(), base.run_id.to_string());
    if let Some(gateway) = &base.ai_gateway {
        let plugin_allowed = manifest.kind != ScriptKind::Plugin
            || (manifest.has_permission("ai.gateway")
                && negotiated.core.at_least(ProtocolVersion::new(1, 2)));
        if plugin_allowed {
            let base_url = gateway.base_url.trim();
            let token = gateway
                .token
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty());
            if !base_url.is_empty() {
                if let Some(token) = token {
                    environment.insert(
                        "PM_AI_BASE_URL".to_string(),
                        gateway.base_url.clone(),
                    );
                    environment.insert("PM_AI_TOKEN".to_string(), token.to_string());
                    if let Some(default_model) = &gateway.default_model {
                        if !default_model.trim().is_empty() {
                            environment.insert(
                                "PM_AI_DEFAULT_MODEL".to_string(),
                                default_model.clone(),
                            );
                        }
                    }
                }
            }
        }
    }
    environment
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::manifest_loader::{parse_manifest_bytes, HostSupport};

    fn uid(raw: &str) -> Uuid {
        Uuid::parse_str(raw).unwrap()
    }

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-11-12T04:00:00.125Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn base() -> ContextBase {
        ContextBase::new(
            "0.2.0",
            uid("019ac19c-6544-7d52-a3dc-58d3aa0841c2"),
            uid("019ac19c-8cbb-72c1-804f-a0a7af713878"),
            now(),
            "zh-CN",
            "Asia/Shanghai",
            ContextPaths::new(
                "D:\\Scripts\\backup",
                "C:\\Users\\user\\AppData\\Local\\PersonalManager\\runs\\019ac19c-8cbb-72c1-804f-a0a7af713878",
                "C:\\Users\\user\\AppData\\Local\\PersonalManager\\logs\\tasks\\019ac19c-7f43-70ea-8177-67510f9bb454\\019ac19c-8cbb-72c1-804f-a0a7af713878",
                "C:\\Users\\user\\AppData\\Local\\PersonalManager\\runs\\019ac19c-8cbb-72c1-804f-a0a7af713878\\cancel.requested",
            ),
            10,
        )
    }

    fn gateway() -> AiGatewayContext {
        AiGatewayContext::new(
            "http://127.0.0.1:17890/v1",
            Some("fast"),
            &["fast", "smart"],
            Some("secret-token-only-in-env"),
        )
    }

    fn parse(v: Value) -> Manifest {
        parse_manifest_bytes(v.to_string().as_bytes())
            .unwrap_or_else(|e| panic!("invalid test manifest {v}: {e}"))
    }

    fn task_1_0() -> Manifest {
        parse(json!({
            "manifestVersion": 1,
            "protocolVersion": "1.0",
            "id": "home.example.backup",
            "name": "Backup",
            "version": "1.0.0",
            "kind": "task",
            "entry": {"executable": "powershell.exe", "args": ["-File", "run.ps1"]}
        }))
    }

    fn task_1_1() -> Manifest {
        parse(json!({
            "manifestVersion": 1,
            "protocolVersion": "1.1",
            "id": "home.example.backup",
            "name": "Backup",
            "version": "1.0.0",
            "kind": "task",
            "entry": {"executable": "powershell.exe", "args": ["-File", "run.ps1"]},
            "inputs": [
                {"key": "targetUrl", "label": "URL", "type": "string", "required": true, "maxLength": 2048, "pattern": "^https?://"},
                {"key": "quality", "label": "Quality", "type": "select", "default": "1080p", "options": [
                    {"label": "HD", "value": "1080p"}, {"label": "4K", "value": "2160p"}
                ]},
                {"key": "maxConcurrency", "label": "N", "type": "number", "integer": true, "min": 1, "max": 16, "default": 4},
                {"key": "overwrite", "label": "O", "type": "boolean"},
                {"key": "notes", "label": "Notes", "type": "text", "maxLength": 20},
                {"key": "outputDir", "label": "Out", "type": "directory", "mustExist": false},
                {"key": "cookieFile", "label": "Cookie", "type": "file", "mustExist": false, "extensions": [".txt"]}
            ]
        }))
    }

    fn service_1(protocol: &str) -> Manifest {
        parse(json!({
            "manifestVersion": 1,
            "protocolVersion": protocol,
            "id": "home.example.media-server",
            "name": "Media Server",
            "version": "1.2.0",
            "kind": "service",
            "entry": {"executable": "powershell.exe", "args": ["-File", "server.ps1"]}
        }))
    }

    fn plugin(protocol: &str, permissions: &[&str]) -> Manifest {
        parse(json!({
            "manifestVersion": 1,
            "protocolVersion": protocol,
            "id": "work.internal.media-studio",
            "name": "Media Studio",
            "version": "1.0.0",
            "kind": "plugin",
            "permissions": permissions,
            "actions": [{
                "id": "list_recent",
                "label": "List recent",
                "executable": "powershell.exe",
                "args": ["-File", "list.ps1"],
                "timeoutSeconds": 30
            }],
            "contributions": {
                "uiRoot": "ui",
                "sidebarPages": [{
                    "id": "studio", "title": "Studio", "renderer": "iframe", "entry": "index.html"
                }],
                "detailTabs": [{
                    "id": "detail-view", "title": "Detail", "renderer": "iframe", "entry": "detail.html",
                    "target": {"manifestIds": ["home.example.backup"]}
                }]
            }
        }))
    }

    fn task_1_3() -> Manifest {
        parse(json!({
            "manifestVersion": 1,
            "protocolVersion": "1.3",
            "id": "home.example.backup",
            "name": "Backup",
            "version": "1.0.0",
            "kind": "task",
            "entry": {"executable": "powershell.exe"}
        }))
    }

    fn negotiate(manifest: &Manifest, host: &HostSupport) -> Negotiated {
        manifest.negotiate(host).unwrap()
    }

    #[test]
    fn task_1_0_context_is_schema_valid_and_versioned() {
        let m = task_1_0();
        let n = negotiate(&m, &HostSupport::v1_3_default());
        let ctx = build_task_context(
            &m,
            &n,
            &base(),
            &ExecutionInput::new(uid("019ac19c-8c00-7000-8000-000000000001"), 1),
            &TriggerInput::Manual,
            &Map::new(),
        )
        .unwrap();
        validate_runtime_context(&ctx).unwrap();
        assert_eq!(ctx["protocolVersion"], "1.0");
        assert_eq!(ctx["kind"], "task");
        assert_eq!(ctx["packageId"], "home.example.backup");
        assert_eq!(ctx["execution"]["attempt"], 1);
        assert!(ctx["execution"].get("requestId").is_none());
        assert!(ctx.get("inputs").is_none());
        assert!(ctx.get("aiGateway").is_none());
        assert!(ctx.get("negotiated").is_none());
        assert_eq!(ctx["trigger"]["type"], "manual");
        assert!(ctx["trigger"].get("caller").is_none());
        assert_eq!(ctx["startedAt"], "2026-11-12T04:00:00.125Z");
        assert_eq!(ctx["cancellation"]["gracePeriodSeconds"], 10);
        assert_eq!(ctx["paths"]["packageDir"], "D:\\Scripts\\backup");

        let env = build_environment(&m, &n, &base(), "C:\\runs\\r1\\context.json");
        assert_eq!(env["PM_PROTOCOL_VERSION"], "1.0");
        assert_eq!(env["PM_CONTEXT_FILE"], "C:\\runs\\r1\\context.json");
        assert_eq!(env["PM_PACKAGE_DIR"], "D:\\Scripts\\backup");
        assert_eq!(
            env["PM_RUN_ID"],
            "019ac19c-8cbb-72c1-804f-a0a7af713878"
        );
        assert!(env.contains_key("PM_RUN_DIR"));
        assert!(env.contains_key("PM_CANCEL_FILE"));
        assert!(!env.keys().any(|k| k.starts_with("PM_AI_")));
        assert_eq!(env.len(), 6);
    }

    #[test]
    fn task_1_1_context_includes_inputs_ai_gateway_and_caller() {
        let m = task_1_1();
        let n = negotiate(&m, &HostSupport::v1_3_default());
        let base = base().with_ai_gateway(gateway());
        let provided = json!({
            "targetUrl": "https://example.com/archive.zip",
            "maxConcurrency": 8,
            "notes": null,
            "cookieFile": ""
        });
        let ctx = build_task_context(
            &m,
            &n,
            &base,
            &ExecutionInput::new(uid("019ac19c-8c00-7000-8000-000000000001"), 2),
            &TriggerInput::Mcp {
                caller: ExternalCaller::new("caller_019ac200", "QQ Bot"),
            },
            provided.as_object().unwrap(),
        )
        .unwrap();
        validate_runtime_context(&ctx).unwrap();
        assert_eq!(ctx["protocolVersion"], "1.1");
        assert_eq!(ctx["execution"]["attempt"], 2);
        assert!(ctx["execution"].get("requestId").is_none());
        assert!(ctx.get("negotiated").is_none());
        assert_eq!(ctx["trigger"]["type"], "mcp");
        assert_eq!(ctx["trigger"]["caller"]["id"], "caller_019ac200");
        assert_eq!(ctx["trigger"]["caller"]["name"], "QQ Bot");
        assert!(ctx["trigger"]["caller"].get("type").is_none());
        let inputs = ctx["inputs"].as_object().unwrap();
        assert_eq!(inputs["targetUrl"], "https://example.com/archive.zip");
        assert_eq!(inputs["quality"], "1080p");
        assert_eq!(inputs["maxConcurrency"], 8);
        assert_eq!(inputs["overwrite"], false);
        assert!(!inputs.contains_key("notes"));
        assert!(!inputs.contains_key("outputDir"));
        assert!(!inputs.contains_key("cookieFile"));
        assert!(inputs.values().all(|v| !v.is_null()));
        assert_eq!(ctx["aiGateway"]["baseUrl"], "http://127.0.0.1:17890/v1");
        assert_eq!(ctx["aiGateway"]["defaultModel"], "fast");
        assert_eq!(ctx["aiGateway"]["allowedModels"], json!(["fast", "smart"]));
        assert!(!ctx.to_string().contains("secret-token-only-in-env"));

        let env = build_environment(&m, &n, &base, "C:\\runs\\r1\\context.json");
        assert_eq!(env["PM_PROTOCOL_VERSION"], "1.1");
        assert_eq!(env["PM_AI_BASE_URL"], "http://127.0.0.1:17890/v1");
        assert_eq!(env["PM_AI_TOKEN"], "secret-token-only-in-env");
        assert_eq!(env["PM_AI_DEFAULT_MODEL"], "fast");

        // Plugin trigger downgraded to api on Core 1.1.
        let ctx = build_task_context(
            &m,
            &n,
            &base,
            &ExecutionInput::new(uid("019ac19c-8c00-7000-8000-000000000001"), 1),
            &TriggerInput::Plugin {
                plugin_id: "work.internal.media-studio".to_string(),
                plugin_name: "Media Studio".to_string(),
            },
            provided.as_object().unwrap(),
        )
        .unwrap();
        validate_runtime_context(&ctx).unwrap();
        assert_eq!(ctx["trigger"]["type"], "api");
        assert_eq!(
            ctx["trigger"]["caller"]["id"],
            "plugin:work.internal.media-studio"
        );
        assert_eq!(ctx["trigger"]["caller"]["name"], "Media Studio");
        assert!(ctx["trigger"]["caller"].get("type").is_none());
    }

    #[test]
    fn task_1_0_downgrades_external_and_plugin_triggers_but_keeps_ai_env() {
        let m = task_1_0();
        let n = negotiate(&m, &HostSupport::v1_3_default());
        let base = base().with_ai_gateway(gateway());
        for trigger in [
            TriggerInput::Api {
                caller: ExternalCaller::new("caller_1", "API"),
            },
            TriggerInput::Mcp {
                caller: ExternalCaller::new("caller_2", "MCP"),
            },
            TriggerInput::Plugin {
                plugin_id: "work.internal.media-studio".to_string(),
                plugin_name: "Media Studio".to_string(),
            },
        ] {
            let ctx = build_task_context(
                &m,
                &n,
                &base,
                &ExecutionInput::new(uid("019ac19c-8c00-7000-8000-000000000001"), 1),
                &trigger,
                &Map::new(),
            )
            .unwrap();
            validate_runtime_context(&ctx).unwrap();
            assert_eq!(ctx["trigger"], json!({"type": "manual"}));
            assert!(ctx.get("inputs").is_none());
            assert!(ctx.get("aiGateway").is_none());
            assert!(ctx.get("negotiated").is_none());
        }
        let env = build_environment(&m, &n, &base, "C:\\runs\\r1\\context.json");
        assert_eq!(env["PM_AI_BASE_URL"], "http://127.0.0.1:17890/v1");
        assert_eq!(env["PM_AI_TOKEN"], "secret-token-only-in-env");
        assert_eq!(env["PM_AI_DEFAULT_MODEL"], "fast");
    }

    #[test]
    fn task_1_2_caller_includes_type() {
        let m = parse(json!({
            "manifestVersion": 1,
            "protocolVersion": "1.2",
            "id": "home.example.backup",
            "name": "Backup",
            "version": "1.0.0",
            "kind": "task",
            "entry": {"executable": "powershell.exe"}
        }));
        let n = negotiate(&m, &HostSupport::v1_3_default());
        assert_eq!(n.core, ProtocolVersion::new(1, 2));

        let plugin_ctx = build_task_context(
            &m,
            &n,
            &base(),
            &ExecutionInput::new(uid("019ac19c-8c00-7000-8000-000000000001"), 1),
            &TriggerInput::Plugin {
                plugin_id: "work.internal.media-studio".to_string(),
                plugin_name: "Media Studio".to_string(),
            },
            &Map::new(),
        )
        .unwrap();
        validate_runtime_context(&plugin_ctx).unwrap();
        assert_eq!(
            plugin_ctx["trigger"],
            json!({
                "type": "plugin",
                "caller": {
                    "id": "work.internal.media-studio",
                    "name": "Media Studio",
                    "type": "plugin"
                }
            })
        );

        let api_ctx = build_task_context(
            &m,
            &n,
            &base(),
            &ExecutionInput::new(uid("019ac19c-8c00-7000-8000-000000000001"), 1),
            &TriggerInput::Api {
                caller: ExternalCaller::new("caller_019ac200", "Bot"),
            },
            &Map::new(),
        )
        .unwrap();
        validate_runtime_context(&api_ctx).unwrap();
        assert_eq!(
            api_ctx["trigger"],
            json!({
                "type": "api",
                "caller": {
                    "id": "caller_019ac200",
                    "name": "Bot",
                    "type": "external_caller"
                }
            })
        );

        let schedule_ctx = build_task_context(
            &m,
            &n,
            &base(),
            &ExecutionInput::new(uid("019ac19c-8c00-7000-8000-000000000001"), 1),
            &TriggerInput::Schedule {
                scheduled_at: now(),
            },
            &Map::new(),
        )
        .unwrap();
        validate_runtime_context(&schedule_ctx).unwrap();
        assert_eq!(
            schedule_ctx["trigger"],
            json!({"type": "schedule", "scheduledAt": "2026-11-12T04:00:00Z"})
        );

        // Service trigger sets are validated too.
        let m = service_1("1.1");
        let n = negotiate(&m, &HostSupport::v1_3_default());
        let ctx = build_service_context(
            &m,
            &n,
            &base(),
            &ServiceInput::new(uid("019ac19c-a4b0-76b1-ab4b-e59c2f90181a"), 0),
            &TriggerInput::Schedule {
                scheduled_at: now(),
            },
        )
        .unwrap_err();
        assert_eq!(ctx.kind, ContextErrorKind::InvalidArgument);
    }

    #[test]
    fn service_context_is_mutually_exclusive_and_version_gated() {
        let m = service_1("1.0");
        let n = negotiate(&m, &HostSupport::v1_3_default());
        let ctx = build_service_context(
            &m,
            &n,
            &base(),
            &ServiceInput::new(uid("019ac19c-a4b0-76b1-ab4b-e59c2f90181a"), 0),
            &TriggerInput::AutoStart,
        )
        .unwrap();
        validate_runtime_context(&ctx).unwrap();
        assert_eq!(ctx["protocolVersion"], "1.0");
        assert_eq!(ctx["kind"], "service");
        assert_eq!(ctx["service"]["sessionId"], ctx["runId"]);
        assert_eq!(ctx["service"]["restartAttempt"], 0);
        assert_eq!(
            ctx["service"]["recoveryChainId"],
            "019ac19c-a4b0-76b1-ab4b-e59c2f90181a"
        );
        assert_eq!(ctx["trigger"], json!({"type": "auto-start"}));
        assert!(ctx.get("execution").is_none());
        assert!(ctx.get("action").is_none());
        assert!(ctx.get("inputs").is_none());
        assert!(ctx.get("negotiated").is_none());

        // External trigger downgrades to manual on 1.0.
        let api_ctx = build_service_context(
            &m,
            &n,
            &base(),
            &ServiceInput::new(uid("019ac19c-a4b0-76b1-ab4b-e59c2f90181a"), 0),
            &TriggerInput::Api {
                caller: ExternalCaller::new("caller_1", "API"),
            },
        )
        .unwrap();
        validate_runtime_context(&api_ctx).unwrap();
        assert_eq!(api_ctx["trigger"], json!({"type": "manual"}));

        // On 1.1 service triggers preserve api/mcp and caller without type.
        let m = service_1("1.1");
        let n = negotiate(&m, &HostSupport::v1_3_default());
        let ctx = build_service_context(
            &m,
            &n,
            &base(),
            &ServiceInput::new(uid("019ac19c-a4b0-76b1-ab4b-e59c2f90181a"), 3),
            &TriggerInput::Mcp {
                caller: ExternalCaller::new("caller_019ac200", "Bot"),
            },
        )
        .unwrap();
        validate_runtime_context(&ctx).unwrap();
        assert_eq!(ctx["trigger"]["type"], "mcp");
        assert_eq!(ctx["trigger"]["caller"], json!({"id": "caller_019ac200", "name": "Bot"}));
        assert_eq!(ctx["service"]["restartAttempt"], 3);
        assert!(ctx.get("inputs").is_none());
        assert!(ctx.get("execution").is_none());

        let env = build_environment(&m, &n, &base(), "C:\\runs\\r1\\context.json");
        assert_eq!(env["PM_PROTOCOL_VERSION"], "1.1");
        assert!(!env.keys().any(|k| k.starts_with("PM_AI_")));

        // Wrong kind is rejected.
        assert_eq!(
            build_service_context(
                &task_1_0(),
                &n,
                &base(),
                &ServiceInput::new(uid("019ac19c-a4b0-76b1-ab4b-e59c2f90181a"), 0),
                &TriggerInput::Manual,
            )
            .unwrap_err()
            .kind,
            ContextErrorKind::WrongKind
        );
    }

    #[test]
    fn plugin_action_context_is_schema_valid_with_action_and_no_task_fields() {
        let m = plugin("1.2", &["actions", "ai.gateway"]);
        let n = negotiate(&m, &HostSupport::v1_3_default());
        assert_eq!(n.core, ProtocolVersion::new(1, 2));
        let base = base().with_ai_gateway(gateway());
        let action = ActionInput::new(
            "list_recent",
            "iframe:sidebarPage:studio",
            json!({"query": "hello", "count": 2}),
        );
        let ctx = build_plugin_action_context(&m, &n, &base, &action).unwrap();
        validate_runtime_context(&ctx).unwrap();
        assert_eq!(ctx["protocolVersion"], "1.2");
        assert_eq!(ctx["kind"], "plugin");
        assert_eq!(ctx["trigger"], json!({"type": "plugin-action"}));
        assert_eq!(ctx["action"]["id"], "list_recent");
        assert_eq!(ctx["action"]["slot"], "iframe:sidebarPage:studio");
        assert_eq!(ctx["action"]["payload"], json!({"query": "hello", "count": 2}));
        assert_eq!(ctx["action"]["targetRegistrationId"], Value::Null);
        assert!(ctx.get("execution").is_none());
        assert!(ctx.get("service").is_none());
        assert!(ctx.get("inputs").is_none());
        assert!(ctx.get("negotiated").is_none());
        assert_eq!(ctx["aiGateway"]["baseUrl"], "http://127.0.0.1:17890/v1");
        assert!(!ctx.to_string().contains("secret-token-only-in-env"));

        let env = build_environment(&m, &n, &base, "C:\\runs\\r1\\context.json");
        assert_eq!(env["PM_PROTOCOL_VERSION"], "1.2");
        assert_eq!(env["PM_AI_BASE_URL"], "http://127.0.0.1:17890/v1");
        assert_eq!(env["PM_AI_TOKEN"], "secret-token-only-in-env");

        // Detail tab target is passed through and payload requires an object.
        let target = uid("019ac19c-7f43-70ea-8177-67510f9bb454");
        let action = ActionInput::new("list_recent", "detailTab:detail-view", json!({}))
            .with_target_registration_id(Some(target));
        let ctx = build_plugin_action_context(&m, &n, &base, &action).unwrap();
        validate_runtime_context(&ctx).unwrap();
        assert_eq!(
            ctx["action"]["targetRegistrationId"],
            "019ac19c-7f43-70ea-8177-67510f9bb454"
        );
    }

    #[test]
    fn plugin_action_context_1_3_includes_negotiated_and_inputs_are_gated() {
        let m = plugin("1.3", &["actions"]);
        let mut host = HostSupport::v1_3_default().without_capability("ui.blocks");
        host = host.with_capability("extension.slots", 1, 0);
        let n = negotiate(&m, &host);
        assert_eq!(n.core, ProtocolVersion::new(1, 3));
        let ctx = build_plugin_action_context(
            &m,
            &n,
            &base(),
            &ActionInput::new("list_recent", "sidebarPage:studio", json!({})),
        )
        .unwrap();
        validate_runtime_context(&ctx).unwrap();
        assert_eq!(ctx["negotiated"]["core"], "1.3");
        assert!(ctx["negotiated"]["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "extension.slots@1.0"));
        assert_eq!(ctx["negotiated"]["missingOptional"], json!([]));
        // No ai.gateway permission: gateway context/env are omitted.
        assert!(ctx.get("aiGateway").is_none());
        let env = build_environment(
            &m,
            &n,
            &base().with_ai_gateway(gateway()),
            "C:\\runs\\r1\\context.json",
        );
        assert_eq!(env["PM_PROTOCOL_VERSION"], "1.3");
        assert!(!env.keys().any(|k| k.starts_with("PM_AI_")));

        // Task 1.3 includes requestId + negotiated; task 1.2 omits requestId.
        let m = task_1_3();
        let host13 = HostSupport::v1_3_default();
        let n = negotiate(&m, &host13);
        let ctx = build_task_context(
            &m,
            &n,
            &base(),
            &ExecutionInput::new(uid("019ac19c-8c00-7000-8000-000000000001"), 2)
                .with_request_id("req_A"),
            &TriggerInput::Manual,
            &Map::new(),
        )
        .unwrap();
        validate_runtime_context(&ctx).unwrap();
        assert_eq!(ctx["protocolVersion"], "1.3");
        assert_eq!(ctx["execution"]["requestId"], "req_A");
        assert_eq!(ctx["execution"]["id"], "019ac19c-8c00-7000-8000-000000000001");
        assert_eq!(ctx["negotiated"]["core"], "1.3");

        let missing_request_id = build_task_context(
            &m,
            &n,
            &base(),
            &ExecutionInput::new(uid("019ac19c-8c00-7000-8000-000000000001"), 1),
            &TriggerInput::Manual,
            &Map::new(),
        )
        .unwrap_err();
        assert_eq!(missing_request_id.kind, ContextErrorKind::InvalidInput);

        let m12 = parse(json!({
            "manifestVersion": 1,
            "protocolVersion": "1.2",
            "id": "home.example.backup",
            "name": "Backup",
            "version": "1.0.0",
            "kind": "task",
            "entry": {"executable": "powershell.exe"}
        }));
        let n12 = negotiate(&m12, &HostSupport::v1_3_default());
        let ctx12 = build_task_context(
            &m12,
            &n12,
            &base(),
            &ExecutionInput::new(uid("019ac19c-8c00-7000-8000-000000000001"), 1)
                .with_request_id("req_A"),
            &TriggerInput::Manual,
            &Map::new(),
        )
        .unwrap();
        validate_runtime_context(&ctx12).unwrap();
        assert!(ctx12["execution"].get("requestId").is_none());
        assert!(ctx12.get("negotiated").is_none());
    }

    #[test]
    fn environment_version_is_the_negotiated_core_not_manifest_target() {
        let mut v = json!({
            "manifestVersion": 1,
            "protocolVersion": "1.2",
            "id": "home.example.backup",
            "name": "Backup",
            "version": "1.0.0",
            "kind": "task",
            "entry": {"executable": "powershell.exe"}
        });
        let m = parse(v.clone());
        let n = negotiate(&m, &HostSupport::v1_3_default());
        let env = build_environment(&m, &n, &base(), "C:\\runs\\r1\\context.json");
        assert_eq!(env["PM_PROTOCOL_VERSION"], "1.2");

        v["manifestVersion"] = json!(2);
        v["protocolVersion"] = json!("1.4");
        v["minProtocolVersion"] = json!("1.2");
        let m = parse(v);
        let n = negotiate(&m, &HostSupport::v1_3_default());
        assert_eq!(n.core, ProtocolVersion::new(1, 3));
        let env = build_environment(&m, &n, &base(), "C:\\runs\\r1\\context.json");
        assert_eq!(env["PM_PROTOCOL_VERSION"], "1.3");

        let host12 = HostSupport::new(ProtocolVersion::new(1, 2));
        let n = negotiate(&m, &host12);
        assert_eq!(n.core, ProtocolVersion::new(1, 2));
        let env = build_environment(&m, &n, &base(), "C:\\runs\\r1\\context.json");
        assert_eq!(env["PM_PROTOCOL_VERSION"], "1.2");
    }

    #[test]
    fn plugin_action_validation_rejects_bad_action_slots_payload_and_kind() {
        let m = plugin("1.2", &["actions"]);
        let n = negotiate(&m, &HostSupport::v1_3_default());
        let base = base();

        let err = build_plugin_action_context(
            &m,
            &n,
            &base,
            &ActionInput::new("missing", "sidebarPage:studio", json!({})),
        )
        .unwrap_err();
        assert_eq!(err.kind, ContextErrorKind::InvalidAction);

        for bad_slot in [
            "",
            "studio",
            "unknown:studio",
            "sidebarPage:",
            "sidebarPage:bad/id",
            "iframe:detailAction:studio",
            "iframe:unknown:studio",
        ] {
            let err = build_plugin_action_context(
                &m,
                &n,
                &base,
                &ActionInput::new("list_recent", bad_slot, json!({})),
            )
            .unwrap_err();
            assert_eq!(err.kind, ContextErrorKind::InvalidAction, "slot={bad_slot}");
        }

        // Detail contexts require targetRegistrationId; others forbid it.
        let target = uid("019ac19c-7f43-70ea-8177-67510f9bb454");
        let err = build_plugin_action_context(
            &m,
            &n,
            &base,
            &ActionInput::new("list_recent", "detailAction:a", json!({}))
                .with_target_registration_id(None),
        )
        .unwrap_err();
        assert_eq!(err.kind, ContextErrorKind::InvalidAction);
        let err = build_plugin_action_context(
            &m,
            &n,
            &base,
            &ActionInput::new("list_recent", "sidebarPage:studio", json!({}))
                .with_target_registration_id(Some(target)),
        )
        .unwrap_err();
        assert_eq!(err.kind, ContextErrorKind::InvalidAction);

        // Payload must be an object <= 64 KiB.
        let err = build_plugin_action_context(
            &m,
            &n,
            &base,
            &ActionInput::new("list_recent", "sidebarPage:studio", json!("not-object")),
        )
        .unwrap_err();
        assert_eq!(err.kind, ContextErrorKind::InvalidAction);
        let huge = json!({"value": "x".repeat(MAX_ACTION_PAYLOAD_BYTES)});
        let err = build_plugin_action_context(
            &m,
            &n,
            &base,
            &ActionInput::new("list_recent", "sidebarPage:studio", huge),
        )
        .unwrap_err();
        assert_eq!(err.kind, ContextErrorKind::InvalidAction);

        // Wrong manifest kind.
        let task = task_1_0();
        let task_n = negotiate(&task, &HostSupport::v1_3_default());
        let err = build_plugin_action_context(
            &task,
            &task_n,
            &base,
            &ActionInput::new("list_recent", "sidebarPage:studio", json!({})),
        )
        .unwrap_err();
        assert_eq!(err.kind, ContextErrorKind::WrongKind);

        let err = build_task_context(
            &m,
            &n,
            &base,
            &ExecutionInput::new(uid("019ac19c-8c00-7000-8000-000000000001"), 1),
            &TriggerInput::Manual,
            &Map::new(),
        )
        .unwrap_err();
        assert_eq!(err.kind, ContextErrorKind::WrongKind);
    }

    #[test]
    fn task_input_resolution_normalizes_defaults_and_rejects_bad_values() {
        let m = task_1_1();

        // Required missing / empty normalized to unprovided.
        for provided in [json!({}), json!({"targetUrl": ""}), json!({"targetUrl": null})] {
            let err = resolve_task_inputs(&m, provided.as_object().unwrap()).unwrap_err();
            assert_eq!(err.kind, ContextErrorKind::InvalidInput, "provided={provided}");
        }

        // Pattern / length / select / number / path validation.
        for (key, value) in [
            ("targetUrl", json!("ftp://bad")),
            ("targetUrl", json!(123)),
            ("quality", json!("invalid")),
            ("maxConcurrency", json!(1.5)),
            ("maxConcurrency", json!(99)),
            ("overwrite", json!("yes")),
            ("notes", json!("x".repeat(21))),
            ("cookieFile", json!("relative\\a.txt")),
            ("cookieFile", json!("\\\\server\\share\\a.txt")),
            ("cookieFile", json!("D:\\file.json")),
        ] {
            let mut provided = serde_json::Map::new();
            provided.insert("targetUrl".into(), json!("https://example.com/x"));
            provided.insert(key.into(), value.clone());
            let err = resolve_task_inputs(&m, &provided).unwrap_err();
            assert_eq!(
                err.kind,
                ContextErrorKind::InvalidInput,
                "key={key} value={value}"
            );
        }

        // Unknown provided key is rejected.
        let unknown = json!({"targetUrl": "https://example.com/x", "nope": 1});
        let err = resolve_task_inputs(&m, unknown.as_object().unwrap()).unwrap_err();
        assert_eq!(err.kind, ContextErrorKind::InvalidInput);

        // Optional boolean without default becomes false; nonrequired empty is omitted.
        let provided = json!({
            "targetUrl": "https://example.com/x",
            "outputDir": "D:\\Downloads",
            "cookieFile": "D:\\cookies.txt",
            "maxConcurrency": 4.0
        });
        let resolved = resolve_task_inputs(&m, provided.as_object().unwrap()).unwrap();
        assert_eq!(resolved["overwrite"], false);
        assert_eq!(resolved["quality"], "1080p");
        assert_eq!(resolved["maxConcurrency"], json!(4));
        assert!(resolved.get("notes").is_none());
        assert_eq!(resolved["outputDir"], "D:\\Downloads");
        assert_eq!(resolved["cookieFile"], "D:\\cookies.txt");
    }

    #[test]
    fn runtime_context_offline_schema_is_enforced() {
        let valid = json!({
            "protocolVersion": "1.0",
            "clientVersion": "0.2.0",
            "registrationId": "019ac19c-6544-7d52-a3dc-58d3aa0841c2",
            "packageId": "home.example.backup",
            "kind": "task",
            "runId": "019ac19c-8cbb-72c1-804f-a0a7af713878",
            "execution": {"id": "019ac19c-8c00-7000-8000-000000000001", "attempt": 1},
            "trigger": {"type": "manual"},
            "startedAt": "2026-11-12T04:00:00.125Z",
            "locale": "zh-CN",
            "timeZone": "Asia/Shanghai",
            "paths": {
                "packageDir": "D:\\Scripts\\backup",
                "runDir": "C:\\runs\\r1",
                "logDir": "C:\\logs\\r1",
                "cancelFile": "C:\\runs\\r1\\cancel.requested"
            },
            "cancellation": {"gracePeriodSeconds": 10}
        });
        validate_runtime_context(&valid).unwrap();

        let mut invalid = valid.clone();
        invalid.as_object_mut().unwrap().remove("execution");
        assert!(validate_runtime_context(&invalid).is_err());

        let mut invalid = valid.clone();
        invalid["inputs"] = json!({"x": "y"});
        assert!(validate_runtime_context(&invalid).is_err());

        let mut invalid = valid.clone();
        invalid["protocolVersion"] = json!("1.3");
        invalid["negotiated"] = json!({"core": "1.3", "capabilities": [], "missingOptional": []});
        // 1.3 requires requestId on task execution.
        assert!(validate_runtime_context(&invalid).is_err());

        // Fields from other context kinds are mutually exclusive.
        let mut invalid = valid;
        invalid["service"] = json!({
            "sessionId": "019ac19c-8cbb-72c1-804f-a0a7af713878",
            "recoveryChainId": "019ac19c-a4b0-76b1-ab4b-e59c2f90181a",
            "restartAttempt": 0
        });
        assert!(validate_runtime_context(&invalid).is_err());
    }
}
