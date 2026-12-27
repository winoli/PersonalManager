//! MCP Streamable HTTP application handler (doc/02 §19.3, doc/03 §28.5/§30).
//!
//! The MCP surface exposes only authorized task/service tools to external
//! callers. It shares authentication, control-plane rate limiting, audit and
//! business operations with HTTP API and Tauri through `CapabilitiesService`;
//! tool calls always re-check the target ACL and binding.
#![allow(dead_code)]

use crate::application::capabilities::{
    CapabilitiesService, CapabilityCaller, CapabilityError, CapabilityTarget,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};

const MAX_TOOL_NAME_LEN: usize = 64;
const HASH_LENGTHS: [usize; 6] = [6, 8, 12, 16, 32, 64];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolAction {
    TaskStatus,
    TaskRun,
    TaskRequest,
    TaskCancelRequest,
    TaskExecution,
    TaskResult,
    TaskArtifacts,
    TaskStop,
    ServiceStatus,
    ServiceStart,
    ServiceRestart,
    ServiceStop,
}

impl ToolAction {
    fn prefix(self) -> &'static str {
        match self {
            Self::TaskStatus => "task_status__",
            Self::TaskRun => "task_run__",
            Self::TaskRequest => "task_request__",
            Self::TaskCancelRequest => "task_cancel_request__",
            Self::TaskExecution => "task_execution__",
            Self::TaskResult => "task_result__",
            Self::TaskArtifacts => "task_artifacts__",
            Self::TaskStop => "task_stop__",
            Self::ServiceStatus => "service_status__",
            Self::ServiceStart => "service_start__",
            Self::ServiceRestart => "service_restart__",
            Self::ServiceStop => "service_stop__",
        }
    }

    fn description(self, display_name: &str, manifest_id: &str) -> String {
        let action = match self {
            Self::TaskStatus => "Read coarse task status for",
            Self::TaskRun => "Submit a parameterized run request for",
            Self::TaskRequest => "Read one request owned by or readable for",
            Self::TaskCancelRequest => "Cancel a queued request for",
            Self::TaskExecution => "Read an execution snapshot for",
            Self::TaskResult => "Read paginated results for a terminal execution of",
            Self::TaskArtifacts => "Read paginated artifact metadata for a terminal execution of",
            Self::TaskStop => "Stop a running execution of",
            Self::ServiceStatus => "Read service status for",
            Self::ServiceStart => "Start",
            Self::ServiceRestart => "Restart",
            Self::ServiceStop => "Stop",
        };
        format!("{action} {display_name} ({manifest_id})")
    }

    fn input_schema(self) -> Value {
        let property = |name: &str, schema: Value| {
            let mut map = Map::new();
            map.insert(name.to_string(), schema);
            map
        };
        match self {
            Self::TaskStatus
            | Self::ServiceStatus
            | Self::ServiceStart
            | Self::ServiceRestart
            | Self::ServiceStop => json!({
                "type": "object",
                "properties": {},
                "additionalProperties": false,
            }),
            Self::TaskRun => json!({
                "type": "object",
                "properties": {
                    "inputs": {"type": "object", "additionalProperties": true},
                    "idempotencyKey": {
                        "type": "string",
                        "pattern": "^[A-Za-z0-9_-]{1,64}$"
                    }
                },
                "additionalProperties": false,
            }),
            Self::TaskRequest | Self::TaskCancelRequest => json!({
                "type": "object",
                "properties": property("requestId", json!({"type": "string", "minLength": 1})),
                "required": ["requestId"],
                "additionalProperties": false,
            }),
            Self::TaskExecution | Self::TaskStop => json!({
                "type": "object",
                "properties": property("executionId", json!({"type": "string", "minLength": 1})),
                "required": ["executionId"],
                "additionalProperties": false,
            }),
            Self::TaskResult | Self::TaskArtifacts => json!({
                "type": "object",
                "properties": {
                    "executionId": {"type": "string", "minLength": 1},
                    "cursor": {"type": "string"}
                },
                "required": ["executionId"],
                "additionalProperties": false,
            }),
        }
    }
}

#[derive(Debug, Clone)]
struct ToolEntry {
    action: ToolAction,
    registration_id: String,
    manifest_id: String,
    display_name: String,
    preferred_name: String,
}

#[derive(Debug, Clone)]
pub struct McpToolBinding {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    action: ToolAction,
    registration_id: String,
}

impl McpToolBinding {
    pub fn definition(&self) -> Value {
        json!({
            "name": self.name,
            "description": self.description,
            "inputSchema": self.input_schema,
        })
    }
}

fn slug(manifest_id: &str) -> String {
    manifest_id.replace('.', "_")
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

fn truncate_ascii(text: &str, max: usize) -> &str {
    let end = text.len().min(max);
    &text[..end]
}

fn build_tool_entries(targets: &[CapabilityTarget]) -> Vec<ToolEntry> {
    let mut entries = Vec::new();
    let mut push = |target: &CapabilityTarget, action: ToolAction| {
        entries.push(ToolEntry {
            action,
            registration_id: target.registration_id.clone(),
            manifest_id: target.manifest_id.clone(),
            display_name: target.name.clone(),
            preferred_name: format!("{}{}", action.prefix(), slug(&target.manifest_id)),
        });
    };
    for target in targets {
        let grants = target.grants;
        if target.kind == "task" {
            if grants.read {
                push(target, ToolAction::TaskStatus);
                push(target, ToolAction::TaskRequest);
                push(target, ToolAction::TaskExecution);
                push(target, ToolAction::TaskResult);
                push(target, ToolAction::TaskArtifacts);
            }
            if grants.trigger {
                push(target, ToolAction::TaskRun);
            }
            if grants.stop {
                push(target, ToolAction::TaskCancelRequest);
                push(target, ToolAction::TaskStop);
            }
        } else if target.kind == "service" {
            if grants.read {
                push(target, ToolAction::ServiceStatus);
            }
            if grants.trigger {
                push(target, ToolAction::ServiceStart);
            }
            if grants.trigger && grants.stop {
                push(target, ToolAction::ServiceRestart);
            }
            if grants.stop {
                push(target, ToolAction::ServiceStop);
            }
        }
    }
    entries
}

fn resolve_tool_names(entries: Vec<ToolEntry>) -> Vec<McpToolBinding> {
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (index, entry) in entries.iter().enumerate() {
        groups
            .entry(entry.preferred_name.clone())
            .or_default()
            .push(index);
    }
    let mut used: HashSet<String> = HashSet::new();
    let mut assigned: Vec<Option<String>> = vec![None; entries.len()];
    let mut pending: Vec<usize> = Vec::new();
    for (preferred, indices) in &groups {
        if indices.len() == 1
            && preferred.len() <= MAX_TOOL_NAME_LEN
            && preferred
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
        {
            assigned[indices[0]] = Some(preferred.clone());
            used.insert(preferred.clone());
        } else {
            pending.extend(indices.iter().copied());
        }
    }
    pending.sort_by(|left, right| {
        let l = &entries[*left];
        let r = &entries[*right];
        (l.preferred_name.as_str(), l.registration_id.as_str())
            .cmp(&(r.preferred_name.as_str(), r.registration_id.as_str()))
    });
    for index in pending {
        let entry = &entries[index];
        let hash = sha256_hex(&entry.manifest_id);
        let prefix = entry.action.prefix();
        let manifest_slug = slug(&entry.manifest_id);
        let mut chosen = None;
        for hash_len in HASH_LENGTHS {
            if prefix.len() + 1 + hash_len > MAX_TOOL_NAME_LEN {
                continue;
            }
            let available_slug = MAX_TOOL_NAME_LEN - prefix.len() - 1 - hash_len;
            let slug_part = truncate_ascii(&manifest_slug, available_slug);
            let candidate = format!("{prefix}{slug_part}_{}", &hash[..hash_len]);
            if candidate.len() <= MAX_TOOL_NAME_LEN && !used.contains(&candidate) {
                chosen = Some(candidate);
                break;
            }
        }
        if let Some(name) = chosen {
            used.insert(name.clone());
            assigned[index] = Some(name);
        }
    }
    entries
        .into_iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let name = assigned[index].clone()?;
            Some(McpToolBinding {
                name,
                description: entry.action.description(&entry.display_name, &entry.manifest_id),
                input_schema: entry.action.input_schema(),
                action: entry.action,
                registration_id: entry.registration_id,
            })
        })
        .collect()
}

pub fn mcp_tools(
    capabilities: &CapabilitiesService,
    caller: &CapabilityCaller,
) -> Result<Vec<McpToolBinding>, CapabilityError> {
    let targets = capabilities.targets(caller)?;
    Ok(resolve_tool_names(build_tool_entries(&targets)))
}

#[derive(Debug, Clone)]
struct RpcError {
    code: i64,
    message: String,
}

impl RpcError {
    fn invalid_params(message: impl Into<String>) -> Self {
        Self {
            code: -32602,
            message: message.into(),
        }
    }
}

fn success_response(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn error_response(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message.into()}
    })
}

fn initialize_result(params: &Value) -> Value {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty() && value.len() <= 32)
        .unwrap_or("2025-03-26");
    json!({
        "protocolVersion": requested,
        "capabilities": {"tools": {"listChanged": false}},
        "serverInfo": {
            "name": "personal-manager",
            "version": env!("CARGO_PKG_VERSION"),
        }
    })
}

fn tool_error_result(error: &CapabilityError) -> Value {
    json!({
        "content": [{
            "type": "text",
            "text": error.to_json().to_string(),
        }],
        "isError": true,
    })
}

fn tool_success_result(value: &Value) -> Value {
    json!({
        "content": [{
            "type": "text",
            "text": value.to_string(),
        }],
        "isError": false,
    })
}

fn required_string(args: &Map<String, Value>, key: &str) -> Result<String, CapabilityError> {
    match args.get(key).and_then(Value::as_str) {
        Some(value) if !value.trim().is_empty() => Ok(value.to_string()),
        _ => Err(CapabilityError::invalid_argument(format!(
            "argument `{key}` must be a non-empty string"
        ))),
    }
}

fn optional_string(args: &Map<String, Value>, key: &str) -> Result<Option<String>, CapabilityError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if !value.trim().is_empty() => Ok(Some(value.clone())),
        Some(_) => Err(CapabilityError::invalid_argument(format!(
            "argument `{key}` must be a non-empty string"
        ))),
    }
}

fn ensure_no_extra_args(args: &Map<String, Value>, allowed: &[&str]) -> Result<(), CapabilityError> {
    if let Some(extra) = args.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(CapabilityError::invalid_argument(format!(
            "unexpected argument `{extra}`"
        )));
    }
    Ok(())
}

fn call_tool(
    capabilities: &CapabilitiesService,
    caller: &CapabilityCaller,
    binding: &McpToolBinding,
    args: &Map<String, Value>,
) -> Value {
    let execution = || -> Result<Value, CapabilityError> {
        let registration_id = binding.registration_id.as_str();
        match binding.action {
            ToolAction::TaskStatus => {
                ensure_no_extra_args(args, &[])?;
                serde_json::to_value(capabilities.task_status(caller, registration_id)?)
                    .map_err(|error| CapabilityError::internal(error.to_string()))
            }
            ToolAction::TaskRun => {
                ensure_no_extra_args(args, &["inputs", "idempotencyKey"])?;
                let inputs = match args.get("inputs") {
                    None | Some(Value::Null) => None,
                    Some(Value::Object(map)) => Some(map.clone()),
                    Some(_) => {
                        return Err(CapabilityError::invalid_argument(
                            "argument `inputs` must be an object",
                        ))
                    }
                };
                let key = optional_string(args, "idempotencyKey")?;
                serde_json::to_value(capabilities.run_task(
                    caller,
                    registration_id,
                    inputs,
                    key.as_deref(),
                )?)
                .map_err(|error| CapabilityError::internal(error.to_string()))
            }
            ToolAction::TaskRequest => {
                ensure_no_extra_args(args, &["requestId"])?;
                let request_id = required_string(args, "requestId")?;
                capabilities.get_request_scoped(caller, Some(registration_id), &request_id)
            }
            ToolAction::TaskCancelRequest => {
                ensure_no_extra_args(args, &["requestId"])?;
                let request_id = required_string(args, "requestId")?;
                capabilities.cancel_request_scoped(caller, Some(registration_id), &request_id)
            }
            ToolAction::TaskExecution => {
                ensure_no_extra_args(args, &["executionId"])?;
                let execution_id = required_string(args, "executionId")?;
                capabilities.get_execution_scoped(caller, Some(registration_id), &execution_id)
            }
            ToolAction::TaskResult => {
                ensure_no_extra_args(args, &["executionId", "cursor"])?;
                let execution_id = required_string(args, "executionId")?;
                let cursor = optional_string(args, "cursor")?;
                capabilities.get_execution_result_scoped(
                    caller,
                    Some(registration_id),
                    &execution_id,
                    cursor.as_deref(),
                )
            }
            ToolAction::TaskArtifacts => {
                ensure_no_extra_args(args, &["executionId", "cursor"])?;
                let execution_id = required_string(args, "executionId")?;
                let cursor = optional_string(args, "cursor")?;
                capabilities.get_artifacts_scoped(
                    caller,
                    Some(registration_id),
                    &execution_id,
                    cursor.as_deref(),
                )
            }
            ToolAction::TaskStop => {
                ensure_no_extra_args(args, &["executionId"])?;
                let execution_id = required_string(args, "executionId")?;
                capabilities.stop_execution_scoped(caller, Some(registration_id), &execution_id)
            }
            ToolAction::ServiceStatus => {
                ensure_no_extra_args(args, &[])?;
                capabilities.service_status(caller, registration_id)
            }
            ToolAction::ServiceStart => {
                ensure_no_extra_args(args, &[])?;
                serde_json::to_value(capabilities.service_start(caller, registration_id)?)
                    .map_err(|error| CapabilityError::internal(error.to_string()))
            }
            ToolAction::ServiceRestart => {
                ensure_no_extra_args(args, &[])?;
                serde_json::to_value(capabilities.service_restart(caller, registration_id)?)
                    .map_err(|error| CapabilityError::internal(error.to_string()))
            }
            ToolAction::ServiceStop => {
                ensure_no_extra_args(args, &[])?;
                serde_json::to_value(capabilities.service_stop(caller, registration_id)?)
                    .map_err(|error| CapabilityError::internal(error.to_string()))
            }
        }
    };
    match execution() {
        Ok(value) => tool_success_result(&value),
        Err(error) => tool_error_result(&error),
    }
}

fn handle_tools_call(
    capabilities: &CapabilitiesService,
    caller: &CapabilityCaller,
    params: &Value,
) -> Result<Value, RpcError> {
    let params = params
        .as_object()
        .ok_or_else(|| RpcError::invalid_params("params must be an object"))?;
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| RpcError::invalid_params("params.name must be a non-empty string"))?;
    let arguments = match params.get("arguments") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => {
            return Err(RpcError::invalid_params(
                "params.arguments must be an object",
            ))
        }
    };
    let targets = capabilities
        .targets(caller)
        .map_err(|error| RpcError::invalid_params(error.message))?;
    let bindings = resolve_tool_names(build_tool_entries(&targets));
    let Some(binding) = bindings.into_iter().find(|binding| binding.name == name) else {
        return Err(RpcError::invalid_params(format!(
            "tool `{name}` was not found or is not authorized"
        )));
    };
    Ok(call_tool(capabilities, caller, &binding, &arguments))
}

/// Handle one JSON-RPC 2.0 request for the MCP Streamable HTTP endpoint.
/// Returns `None` for notifications that must not produce a response body.
pub fn handle_json_rpc(
    capabilities: &CapabilitiesService,
    caller: &CapabilityCaller,
    request: &Value,
) -> Option<Value> {
    let Some(object) = request.as_object() else {
        return Some(error_response(
            Value::Null,
            -32600,
            "Invalid Request: expected a JSON-RPC object",
        ));
    };
    let id = object.get("id").cloned();
    let is_notification = id.is_none();
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        return if is_notification {
            None
        } else {
            Some(error_response(
                id.unwrap_or(Value::Null),
                -32600,
                "Invalid Request: method is required",
            ))
        };
    };
    if is_notification {
        // notifications/initialized, notifications/cancelled, ... are accepted
        // without side effects; this server never initiates requests.
        return None;
    }
    let response_id = id.unwrap_or(Value::Null);
    let params = object.get("params").cloned().unwrap_or(Value::Null);
    match method {
        "initialize" => Some(success_response(response_id, initialize_result(&params))),
        "ping" => Some(success_response(response_id, json!({}))),
        "tools/list" => match mcp_tools(capabilities, caller) {
            Ok(tools) => {
                let list: Vec<Value> = tools.iter().map(McpToolBinding::definition).collect();
                Some(success_response(response_id, json!({"tools": list})))
            }
            Err(error) => Some(success_response(
                response_id,
                json!({"tools": [], "warning": error.to_json()}),
            )),
        },
        "tools/call" => match handle_tools_call(capabilities, caller, &params) {
            Ok(result) => Some(success_response(response_id, result)),
            Err(error) => Some(error_response(response_id, error.code, error.message)),
        },
        other => Some(error_response(
            response_id,
            -32601,
            format!("Method not found: {other}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::capabilities::test_support::{Harness, T0};
    use crate::application::capabilities::CapabilityCaller;
    use crate::application::ai_gateway::{GatewayAuditQuery, GatewayEntryType};
    use rusqlite::params;
    use serde_json::json;
    use std::collections::HashSet;

    fn rpc(id: i64, method: &str, params: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
    }

    fn tool_result_text(response: &Value) -> (bool, Value) {
        let result = &response["result"];
        let is_error = result["isError"].as_bool().unwrap();
        let text = result["content"][0]["text"].as_str().unwrap();
        (is_error, serde_json::from_str(text).unwrap_or_else(|_| json!(text)))
    }

    fn tool_names(h: &Harness, caller: &CapabilityCaller) -> Vec<String> {
        let response =
            handle_json_rpc(&h.capabilities, caller, &rpc(1, "tools/list", json!({}))).unwrap();
        response["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn mcp_json_rpc_lists_authorized_tools_and_calls_tasks_through_shared_capabilities() {
        let h = Harness::new("mcp-tools");
        let caller = h
            .capabilities
            .authenticate(&h.caller_token, GatewayEntryType::Mcp)
            .unwrap();

        // initialize / notifications / ping / errors.
        let initialize = handle_json_rpc(
            &h.capabilities,
            &caller,
            &rpc(
                1,
                "initialize",
                json!({"protocolVersion": "2025-03-26", "capabilities": {}}),
            ),
        )
        .unwrap();
        assert_eq!(initialize["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(initialize["result"]["serverInfo"]["name"], "personal-manager");
        assert!(initialize["result"]["capabilities"]["tools"].is_object());
        assert!(handle_json_rpc(
            &h.capabilities,
            &caller,
            &json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
        )
        .is_none());
        assert_eq!(
            handle_json_rpc(&h.capabilities, &caller, &rpc(2, "ping", json!({}))).unwrap()
                ["result"],
            json!({})
        );
        let unknown = handle_json_rpc(&h.capabilities, &caller, &rpc(3, "missing/method", json!({})))
            .unwrap();
        assert_eq!(unknown["error"]["code"], -32601);

        // No grants -> empty tool list.
        assert!(tool_names(&h, &caller).is_empty());
        let denied_tool = handle_json_rpc(
            &h.capabilities,
            &caller,
            &rpc(
                4,
                "tools/call",
                json!({
                    "name": "task_run__home_test_task-a",
                    "arguments": {"inputs": {"message": "hello"}}
                }),
            ),
        )
        .unwrap();
        assert_eq!(denied_tool["error"]["code"], -32602);

        // read -> read-class tools; trigger -> run; stop -> cancel/stop.
        h.grant(&h.caller_id, &h.task_registration, true, false, false);
        let names = tool_names(&h, &caller);
        assert_eq!(
            names,
            vec![
                "task_status__home_test_task-a",
                "task_request__home_test_task-a",
                "task_execution__home_test_task-a",
                "task_result__home_test_task-a",
                "task_artifacts__home_test_task-a",
            ]
        );
        h.grant(&h.caller_id, &h.task_registration, true, true, true);
        let names = tool_names(&h, &caller);
        assert!(names.contains(&"task_run__home_test_task-a".to_string()));
        assert!(names.contains(&"task_cancel_request__home_test_task-a".to_string()));
        assert!(names.contains(&"task_stop__home_test_task-a".to_string()));

        // tools/call task_run with idempotency key.
        let call = handle_json_rpc(
            &h.capabilities,
            &caller,
            &rpc(
                5,
                "tools/call",
                json!({
                    "name": "task_run__home_test_task-a",
                    "arguments": {
                        "inputs": {"message": "from-mcp"},
                        "idempotencyKey": "mcp-idem-1"
                    }
                }),
            ),
        )
        .unwrap();
        let (is_error, receipt) = tool_result_text(&call);
        assert!(!is_error, "tool result: {call}");
        assert_eq!(receipt["outcome"], "started");
        let request_id = receipt["requestId"].as_str().unwrap().to_string();
        let execution_id = h.wait_execution_terminal(&request_id);
        let rows = h
            .db
            .read_json(
                "SELECT trigger_type, principal_type, principal_id
                 FROM task_requests WHERE id = ?1",
                &[&request_id],
            )
            .unwrap();
        assert_eq!(rows[0]["trigger_type"], "mcp");
        assert_eq!(rows[0]["principal_type"], "external_caller");
        assert_eq!(rows[0]["principal_id"], h.caller_id.as_str());

        // Task reads through MCP tools return the same DTOs as capabilities.
        let read_request = handle_json_rpc(
            &h.capabilities,
            &caller,
            &rpc(
                6,
                "tools/call",
                json!({
                    "name": "task_request__home_test_task-a",
                    "arguments": {"requestId": request_id}
                }),
            ),
        )
        .unwrap();
        let (is_error, request_value) = tool_result_text(&read_request);
        assert!(!is_error);
        assert_eq!(request_value["requestId"], request_id);
        assert_eq!(request_value["status"], "started");
        let read_execution = handle_json_rpc(
            &h.capabilities,
            &caller,
            &rpc(
                7,
                "tools/call",
                json!({
                    "name": "task_execution__home_test_task-a",
                    "arguments": {"executionId": execution_id}
                }),
            ),
        )
        .unwrap();
        let (is_error, execution_value) = tool_result_text(&read_execution);
        assert!(!is_error);
        assert_eq!(execution_value["executionId"], execution_id);

        // Audit rows carry MCP entry type + caller + target registration.
        let audit = h
            .ai_gateway
            .list_gateway_audit(GatewayAuditQuery {
                principal_id: Some(h.caller_id.clone()),
                entry_type: Some(GatewayEntryType::Mcp),
                limit: Some(50),
                ..Default::default()
            })
            .unwrap();
        let run_record = audit
            .iter()
            .find(|record| record.action == "task.run" && record.status_code == 202)
            .expect("mcp task.run audit record");
        assert_eq!(run_record.principal_type.as_str(), "external_caller");
        assert_eq!(
            run_record.target_registration_id.as_deref(),
            Some(h.task_registration.as_str())
        );
        assert!(audit
            .iter()
            .any(|record| record.action == "execution.get" && record.status_code == 200));

        // Tool binding rejects IDs that belong to another target.
        h.grant(&h.caller_id, &h.other_task_registration, true, true, false);
        let other = h
            .capabilities
            .run_task(
                &caller,
                &h.other_task_registration,
                None,
                None,
            )
            .unwrap();
        let other_execution = h.wait_execution_terminal(&other.request_id);
        let mismatch = handle_json_rpc(
            &h.capabilities,
            &caller,
            &rpc(
                8,
                "tools/call",
                json!({
                    "name": "task_execution__home_test_task-a",
                    "arguments": {"executionId": other_execution}
                }),
            ),
        )
        .unwrap();
        let (is_error, mismatch_body) = tool_result_text(&mismatch);
        assert!(is_error);
        assert_eq!(mismatch_body["code"], "not_found");

        // Revoking permissions removes tools and denies calls immediately.
        h.grant(&h.caller_id, &h.task_registration, false, false, false);
        let names = tool_names(&h, &caller);
        assert!(names.iter().all(|name| !name.ends_with("home_test_task-a")));
        let revoked = handle_json_rpc(
            &h.capabilities,
            &caller,
            &rpc(
                9,
                "tools/call",
                json!({
                    "name": "task_status__home_test_task-a",
                    "arguments": {}
                }),
            ),
        )
        .unwrap();
        assert_eq!(revoked["error"]["code"], -32602);
    }

    #[test]
    fn mcp_tool_names_hash_collisions_and_truncate_long_manifest_ids() {
        let h = Harness::new("mcp-names");
        let caller = h
            .capabilities
            .authenticate(&h.caller_token, GatewayEntryType::Mcp)
            .unwrap();
        let long_manifest = format!("home.example.{}", "x".repeat(70));
        let registrations = [
            ("reg-col-1", "a.b_c"),
            ("reg-col-2", "a_b.c"),
            ("reg-long", long_manifest.as_str()),
        ];
        h.db.with_write_txn(|tx| {
            for (index, (id, manifest_id)) in registrations.iter().enumerate() {
                tx.execute(
                    "INSERT INTO registered_scripts
                         (id, path, manifest_id, name, kind, trusted, available,
                          created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?1, 'task', 1, 1, ?4, ?4)",
                    params![
                        id,
                        format!("C:\\pm-test\\col-{index}"),
                        manifest_id,
                        T0
                    ],
                )?;
            }
            Ok(())
        })
        .unwrap();
        for (id, _) in registrations {
            h.grant(&h.caller_id, id, true, false, false);
        }
        let names = tool_names(&h, &caller);
        let unique: HashSet<&String> = names.iter().collect();
        assert_eq!(unique.len(), names.len(), "tool names must be unique: {names:?}");
        assert_eq!(names.len(), registrations.len() * 5);
        for name in &names {
            assert!(
                name.len() <= 64,
                "tool name exceeds 64 characters: {name} (len {})",
                name.len()
            );
            assert!(
                name.chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-'),
                "invalid tool name: {name}"
            );
        }
        let status_names: Vec<&String> = names
            .iter()
            .filter(|name| name.starts_with("task_status__"))
            .collect();
        assert_eq!(status_names.len(), 3);
        for name in status_names {
            // Colliding/long identifiers receive `_<sha256 prefix>` suffix.
            assert!(name.chars().filter(|ch| *ch == '_').count() >= 5, "{name}");
        }
    }
}
