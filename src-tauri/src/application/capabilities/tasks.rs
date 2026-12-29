//! Capability task/execution operations (run, query, stop, results, artifacts).

use super::{
    caller_principal, row_flag, row_text, trigger_type_for, CapabilitiesService, CapabilityCaller,
    CapabilityError, GatewayCapabilityKind, TaskRunReceipt, RESULT_PAGE_LIMIT,
};
use crate::application::task_service::ExecutionSnapshot;
use crate::domain::request_state::RequestOutcome;
use crate::domain::types::ExecutionState;
use crate::infrastructure::db::Database;
use serde_json::{json, Map, Value};
use std::time::Instant;

impl CapabilitiesService {
    // -- Task operations ---------------------------------------------------

    pub fn run_task(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
        inputs: Option<Map<String, Value>>,
        idempotency_key: Option<&str>,
    ) -> Result<TaskRunReceipt, CapabilityError> {
        let started = Instant::now();
        let result = self.run_task_inner(caller, registration_id, inputs, idempotency_key);
        self.audit_ok(
            caller,
            "task.run",
            Some(registration_id),
            202,
            result,
            started,
        )
    }

    fn run_task_inner(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
        inputs: Option<Map<String, Value>>,
        idempotency_key: Option<&str>,
    ) -> Result<TaskRunReceipt, CapabilityError> {
        let (registration, _) =
            self.require_target_grant(caller, registration_id, GatewayCapabilityKind::Trigger)?;
        if row_text(&registration, "kind") != "task" {
            return Err(CapabilityError::not_found(
                "task registration was not found",
            ));
        }
        if let Some(key) = idempotency_key {
            if !valid_idempotency_key(key) {
                return Err(CapabilityError::invalid_argument(
                    "Idempotency-Key must match ^[A-Za-z0-9_-]{1,64}$",
                ));
            }
        }
        let mut request = crate::application::task_service::SubmitRequest::new(
            registration_id,
            caller_principal(caller),
        )
        .with_trigger(trigger_type_for(caller));
        if let Some(inputs) = inputs {
            request = request.with_inputs(inputs);
        }
        if let Some(key) = idempotency_key {
            request = request.with_idempotency_key(key);
        }
        let receipt = self.tasks.submit(request)?;
        let outcome = match receipt.outcome {
            RequestOutcome::Started => "started",
            RequestOutcome::Queued => "queued",
            RequestOutcome::Skipped => "skipped",
        };
        Ok(TaskRunReceipt {
            request_id: receipt.request_id,
            outcome: outcome.to_string(),
            execution_id: receipt.execution_id,
        })
    }

    pub fn get_request(
        &self,
        caller: &CapabilityCaller,
        request_id: &str,
    ) -> Result<Value, CapabilityError> {
        self.get_request_scoped(caller, None, request_id)
    }

    pub fn get_request_scoped(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        request_id: &str,
    ) -> Result<Value, CapabilityError> {
        let started = Instant::now();
        let result = self.get_request_inner(caller, bound_registration_id, request_id);
        let target = self
            .tasks
            .get_request(request_id)
            .ok()
            .flatten()
            .map(|view| view.registration_id)
            .or_else(|| bound_registration_id.map(str::to_string));
        self.audit_ok(
            caller,
            "request.get",
            target.as_deref(),
            200,
            result,
            started,
        )
    }

    fn get_request_inner(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        request_id: &str,
    ) -> Result<Value, CapabilityError> {
        self.ensure_caller_active(caller)?;
        if request_id.trim().is_empty() {
            return Err(CapabilityError::invalid_argument(
                "requestId must be a non-empty string",
            ));
        }
        let Some(view) = self.tasks.get_request(request_id)? else {
            return Err(CapabilityError::not_found("request was not found"));
        };
        if bound_registration_id.is_some_and(|bound| bound != view.registration_id) {
            return Err(CapabilityError::not_found("request was not found"));
        }
        let grants = self.grants_for(caller, &view.registration_id)?;
        if !grants.any() {
            return Err(CapabilityError::not_found("request was not found"));
        }
        if !grants.read {
            if grants.trigger {
                let owner = self
                    .tasks
                    .request_principal(request_id)?
                    .is_some_and(|principal| principal == caller_principal(caller));
                if !owner {
                    return Err(CapabilityError::not_found("request was not found"));
                }
            } else {
                return Err(CapabilityError::acl_denied());
            }
        }
        serde_json::to_value(view).map_err(|error| CapabilityError::internal(error.to_string()))
    }

    pub fn cancel_request(
        &self,
        caller: &CapabilityCaller,
        request_id: &str,
    ) -> Result<Value, CapabilityError> {
        self.cancel_request_scoped(caller, None, request_id)
    }

    pub fn cancel_request_scoped(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        request_id: &str,
    ) -> Result<Value, CapabilityError> {
        let started = Instant::now();
        let result = self.cancel_request_inner(caller, bound_registration_id, request_id);
        let target = self
            .tasks
            .get_request(request_id)
            .ok()
            .flatten()
            .map(|view| view.registration_id)
            .or_else(|| bound_registration_id.map(str::to_string));
        self.audit_ok(
            caller,
            "request.cancel",
            target.as_deref(),
            200,
            result,
            started,
        )
    }

    fn cancel_request_inner(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        request_id: &str,
    ) -> Result<Value, CapabilityError> {
        self.ensure_caller_active(caller)?;
        if request_id.trim().is_empty() {
            return Err(CapabilityError::invalid_argument(
                "requestId must be a non-empty string",
            ));
        }
        let Some(view) = self.tasks.get_request(request_id)? else {
            return Err(CapabilityError::not_found("request was not found"));
        };
        if bound_registration_id.is_some_and(|bound| bound != view.registration_id) {
            return Err(CapabilityError::not_found("request was not found"));
        }
        let grants = self.grants_for(caller, &view.registration_id)?;
        if !grants.any() {
            return Err(CapabilityError::not_found("request was not found"));
        }
        if !grants.stop {
            return Err(CapabilityError::acl_denied());
        }
        let cancelled = self.tasks.cancel_request(request_id)?;
        serde_json::to_value(cancelled)
            .map_err(|error| CapabilityError::internal(error.to_string()))
    }

    pub fn get_execution(
        &self,
        caller: &CapabilityCaller,
        execution_id: &str,
    ) -> Result<Value, CapabilityError> {
        self.get_execution_scoped(caller, None, execution_id)
    }

    pub fn get_execution_scoped(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        execution_id: &str,
    ) -> Result<Value, CapabilityError> {
        let started = Instant::now();
        let result = self.get_execution_inner(caller, bound_registration_id, execution_id);
        let target = self
            .tasks
            .get_execution(execution_id)
            .ok()
            .flatten()
            .map(|snapshot| snapshot.registration_id)
            .or_else(|| bound_registration_id.map(str::to_string));
        self.audit_ok(
            caller,
            "execution.get",
            target.as_deref(),
            200,
            result,
            started,
        )
    }

    fn get_execution_inner(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        execution_id: &str,
    ) -> Result<Value, CapabilityError> {
        self.ensure_caller_active(caller)?;
        if execution_id.trim().is_empty() {
            return Err(CapabilityError::invalid_argument(
                "executionId must be a non-empty string",
            ));
        }
        let Some(snapshot) = self.tasks.get_execution(execution_id)? else {
            return Err(CapabilityError::not_found("execution was not found"));
        };
        self.authorize_execution_view(caller, bound_registration_id, &snapshot)?;
        serde_json::to_value(snapshot)
            .map_err(|error| CapabilityError::internal(error.to_string()))
    }

    fn authorize_execution_view(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        snapshot: &ExecutionSnapshot,
    ) -> Result<(), CapabilityError> {
        if bound_registration_id.is_some_and(|bound| bound != snapshot.registration_id) {
            return Err(CapabilityError::not_found("execution was not found"));
        }
        let grants = self.grants_for(caller, &snapshot.registration_id)?;
        if !grants.any() {
            return Err(CapabilityError::not_found("execution was not found"));
        }
        if grants.read {
            return Ok(());
        }
        if grants.trigger {
            let owner = self
                .tasks
                .request_principal(&snapshot.request_id)?
                .is_some_and(|principal| principal == caller_principal(caller));
            if owner {
                return Ok(());
            }
            return Err(CapabilityError::not_found("execution was not found"));
        }
        Err(CapabilityError::acl_denied())
    }

    pub fn stop_execution(
        &self,
        caller: &CapabilityCaller,
        execution_id: &str,
    ) -> Result<Value, CapabilityError> {
        self.stop_execution_scoped(caller, None, execution_id)
    }

    pub fn stop_execution_scoped(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        execution_id: &str,
    ) -> Result<Value, CapabilityError> {
        let started = Instant::now();
        let result = self.stop_execution_inner(caller, bound_registration_id, execution_id);
        let target = self
            .tasks
            .get_execution(execution_id)
            .ok()
            .flatten()
            .map(|snapshot| snapshot.registration_id)
            .or_else(|| bound_registration_id.map(str::to_string));
        self.audit_ok(
            caller,
            "execution.stop",
            target.as_deref(),
            202,
            result,
            started,
        )
    }

    fn stop_execution_inner(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        execution_id: &str,
    ) -> Result<Value, CapabilityError> {
        self.ensure_caller_active(caller)?;
        if execution_id.trim().is_empty() {
            return Err(CapabilityError::invalid_argument(
                "executionId must be a non-empty string",
            ));
        }
        let Some(snapshot) = self.tasks.get_execution(execution_id)? else {
            return Err(CapabilityError::not_found("execution was not found"));
        };
        if bound_registration_id.is_some_and(|bound| bound != snapshot.registration_id) {
            return Err(CapabilityError::not_found("execution was not found"));
        }
        let grants = self.grants_for(caller, &snapshot.registration_id)?;
        if !grants.any() {
            return Err(CapabilityError::not_found("execution was not found"));
        }
        if !grants.stop {
            return Err(CapabilityError::acl_denied());
        }
        let stopped = self.tasks.stop_execution(execution_id)?;
        serde_json::to_value(stopped)
            .map_err(|error| CapabilityError::internal(error.to_string()))
    }

    // -- Execution result / artifacts -------------------------------------

    pub fn get_execution_result(
        &self,
        caller: &CapabilityCaller,
        execution_id: &str,
        cursor: Option<&str>,
    ) -> Result<Value, CapabilityError> {
        self.get_execution_result_scoped(caller, None, execution_id, cursor)
    }

    pub fn get_execution_result_scoped(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        execution_id: &str,
        cursor: Option<&str>,
    ) -> Result<Value, CapabilityError> {
        let started = Instant::now();
        let result =
            self.get_execution_result_inner(caller, bound_registration_id, execution_id, cursor);
        let target = self
            .tasks
            .get_execution(execution_id)
            .ok()
            .flatten()
            .map(|snapshot| snapshot.registration_id)
            .or_else(|| bound_registration_id.map(str::to_string));
        self.audit_ok(
            caller,
            "execution.result",
            target.as_deref(),
            200,
            result,
            started,
        )
    }

    fn get_execution_result_inner(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        execution_id: &str,
        cursor: Option<&str>,
    ) -> Result<Value, CapabilityError> {
        self.ensure_caller_active(caller)?;
        if execution_id.trim().is_empty() {
            return Err(CapabilityError::invalid_argument(
                "executionId must be a non-empty string",
            ));
        }
        let Some(snapshot) = self.tasks.get_execution(execution_id)? else {
            return Err(CapabilityError::not_found("execution was not found"));
        };
        self.authorize_execution_view(caller, bound_registration_id, &snapshot)?;
        ensure_terminal(&snapshot)?;
        let offset = match cursor {
            Some(cursor) => decode_cursor("result", &caller.caller_id, execution_id, cursor)?,
            None => 0,
        };
        let attempt = load_last_attempt_meta(&self.db, execution_id, snapshot.run_id.as_deref())?;
        let rows = self.db.read_json(
            "SELECT event_type, payload_json
             FROM structured_events
             WHERE execution_id = ?1 AND event_type IN ('result', 'link')
             ORDER BY seq ASC, id ASC",
            &[&execution_id],
        )?;
        let mut items = Vec::new();
        for row in &rows {
            let event_type = row_text(row, "event_type");
            let payload_text = row_text(row, "payload_json");
            let Ok(payload) = serde_json::from_str::<Value>(&payload_text) else {
                continue;
            };
            if let Some(item) = map_result_item(&event_type, &payload) {
                items.push(item);
            }
        }
        let page = paginate(items, offset, |offset, surface, execution| {
            encode_cursor(surface, &caller.caller_id, execution, offset)
        }, "result", &caller.caller_id, execution_id)?;
        Ok(json!({
            "executionId": execution_id,
            "runId": snapshot.run_id,
            "items": page.items,
            "nextCursor": page.next_cursor,
            "truncated": attempt.results_truncated,
        }))
    }

    pub fn get_artifacts(
        &self,
        caller: &CapabilityCaller,
        execution_id: &str,
        cursor: Option<&str>,
    ) -> Result<Value, CapabilityError> {
        self.get_artifacts_scoped(caller, None, execution_id, cursor)
    }

    pub fn get_artifacts_scoped(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        execution_id: &str,
        cursor: Option<&str>,
    ) -> Result<Value, CapabilityError> {
        let started = Instant::now();
        let result = self.get_artifacts_inner(caller, bound_registration_id, execution_id, cursor);
        let target = self
            .tasks
            .get_execution(execution_id)
            .ok()
            .flatten()
            .map(|snapshot| snapshot.registration_id)
            .or_else(|| bound_registration_id.map(str::to_string));
        self.audit_ok(
            caller,
            "execution.artifacts",
            target.as_deref(),
            200,
            result,
            started,
        )
    }

    fn get_artifacts_inner(
        &self,
        caller: &CapabilityCaller,
        bound_registration_id: Option<&str>,
        execution_id: &str,
        cursor: Option<&str>,
    ) -> Result<Value, CapabilityError> {
        self.ensure_caller_active(caller)?;
        if execution_id.trim().is_empty() {
            return Err(CapabilityError::invalid_argument(
                "executionId must be a non-empty string",
            ));
        }
        let Some(snapshot) = self.tasks.get_execution(execution_id)? else {
            return Err(CapabilityError::not_found("execution was not found"));
        };
        self.authorize_execution_view(caller, bound_registration_id, &snapshot)?;
        ensure_terminal(&snapshot)?;
        let offset = match cursor {
            Some(cursor) => decode_cursor("artifacts", &caller.caller_id, execution_id, cursor)?,
            None => 0,
        };
        let attempt = load_last_attempt_meta(&self.db, execution_id, snapshot.run_id.as_deref())?;
        let rows = self.db.read_json(
            "SELECT id, kind, label, description, available, truncated
             FROM artifacts
             WHERE execution_id = ?1 AND (run_id IS NULL OR run_id = ?2)
             ORDER BY created_at ASC, id ASC",
            &[&execution_id, &snapshot.run_id],
        )?;
        let truncated = rows.iter().any(|row| row_flag(row, "truncated"))
            || attempt.results_truncated;
        let mut items = Vec::new();
        for row in &rows {
            let mut item = Map::new();
            item.insert("artifactId".to_string(), json!(row_text(row, "id")));
            item.insert("kind".to_string(), json!(row_text(row, "kind")));
            if let Some(label) = row.get("label").and_then(Value::as_str) {
                item.insert("label".to_string(), json!(label));
            }
            if let Some(description) = row.get("description").and_then(Value::as_str) {
                item.insert("description".to_string(), json!(description));
            }
            item.insert("available".to_string(), json!(row_flag(row, "available")));
            items.push(Value::Object(item));
        }
        let page = paginate(items, offset, |offset, surface, execution| {
            encode_cursor(surface, &caller.caller_id, execution, offset)
        }, "artifacts", &caller.caller_id, execution_id)?;
        Ok(json!({
            "executionId": execution_id,
            "runId": snapshot.run_id,
            "items": page.items,
            "nextCursor": page.next_cursor,
            "truncated": truncated,
        }))
    }
}

fn valid_idempotency_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

fn ensure_terminal(snapshot: &ExecutionSnapshot) -> Result<(), CapabilityError> {
    match snapshot.status {
        ExecutionState::Succeeded
        | ExecutionState::Failed
        | ExecutionState::TimedOut
        | ExecutionState::Cancelled
        | ExecutionState::Interrupted => Ok(()),
        _ => Err(CapabilityError::not_ready(
            "execution has not reached a terminal state",
        )),
    }
}

struct AttemptMeta {
    results_truncated: bool,
}

fn load_last_attempt_meta(
    db: &Database,
    execution_id: &str,
    run_id: Option<&str>,
) -> Result<AttemptMeta, CapabilityError> {
    let Some(run_id) = run_id else {
        return Ok(AttemptMeta {
            results_truncated: false,
        });
    };
    let rows = db.read_json(
        "SELECT results_truncated FROM attempts WHERE id = ?1 AND execution_id = ?2",
        &[&run_id, &execution_id],
    )?;
    Ok(AttemptMeta {
        results_truncated: rows
            .first()
            .is_some_and(|row| row_flag(row, "results_truncated")),
    })
}

fn map_result_item(event_type: &str, payload: &Value) -> Option<Value> {
    match event_type {
        "result" => {
            let items = payload.get("items")?.as_array()?;
            let mut mapped_items = Vec::new();
            for item in items {
                let label = item.get("label")?.as_str()?;
                let value = item.get("value")?;
                if !matches!(
                    value,
                    Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null
                ) {
                    continue;
                }
                mapped_items.push(json!({"label": label, "value": value}));
            }
            let mut object = Map::new();
            object.insert("type".to_string(), json!("result"));
            if let Some(title) = payload.get("title").and_then(Value::as_str) {
                object.insert("title".to_string(), json!(title));
            }
            object.insert("items".to_string(), Value::Array(mapped_items));
            Some(Value::Object(object))
        }
        "link" => {
            let label = payload.get("label")?.as_str()?;
            let url = payload.get("url")?.as_str()?;
            let parsed = url::Url::parse(url).ok()?;
            if !matches!(parsed.scheme(), "http" | "https") {
                return None;
            }
            let mut object = Map::new();
            object.insert("type".to_string(), json!("link"));
            object.insert("label".to_string(), json!(label));
            object.insert("url".to_string(), json!(url));
            if let Some(description) = payload.get("description").and_then(Value::as_str) {
                object.insert("description".to_string(), json!(description));
            }
            Some(Value::Object(object))
        }
        _ => None,
    }
}

struct Page<T> {
    items: Vec<T>,
    next_cursor: Option<String>,
}

fn paginate<F>(
    items: Vec<Value>,
    offset: usize,
    make_cursor: F,
    surface: &str,
    caller_id: &str,
    execution_id: &str,
) -> Result<Page<Value>, CapabilityError>
where
    F: Fn(usize, &str, &str) -> String,
{
    if offset > items.len() {
        return Err(CapabilityError::invalid_argument("cursor is invalid"));
    }
    let end = (offset + RESULT_PAGE_LIMIT).min(items.len());
    let page_items: Vec<Value> = items[offset..end].to_vec();
    let next_cursor = if end < items.len() {
        Some(make_cursor(end, surface, execution_id))
    } else {
        None
    };
    let _ = caller_id;
    Ok(Page {
        items: page_items,
        next_cursor,
    })
}

fn decode_cursor(
    surface: &str,
    caller_id: &str,
    execution_id: &str,
    cursor: &str,
) -> Result<usize, CapabilityError> {
    let bytes = hex_decode(cursor).ok_or_else(|| CapabilityError::invalid_argument("cursor is invalid"))?;
    let text = String::from_utf8(bytes)
        .map_err(|_| CapabilityError::invalid_argument("cursor is invalid"))?;
    let parts: Vec<&str> = text.split('\n').collect();
    if parts.len() != 4
        || parts[0] != surface
        || parts[1] != caller_id
        || parts[2] != execution_id
    {
        return Err(CapabilityError::invalid_argument("cursor is invalid"));
    }
    parts[3]
        .parse::<usize>()
        .map_err(|_| CapabilityError::invalid_argument("cursor is invalid"))
}

fn encode_cursor(surface: &str, caller_id: &str, execution_id: &str, offset: usize) -> String {
    hex_encode(format!("{surface}\n{caller_id}\n{execution_id}\n{offset}").as_bytes())
}

fn hex_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(TABLE[(byte >> 4) as usize] as char);
        out.push(TABLE[(byte & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || text.is_empty() {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        let high = (pair[0] as char).to_digit(16)?;
        let low = (pair[1] as char).to_digit(16)?;
        out.push(((high << 4) | low) as u8);
    }
    Some(out)
}
