use super::rows::{
    load_row_conn, require_live_row, row_flag, row_i64, row_opt_i64, row_opt_text, row_text,
};
use super::*;
use crate::application::ai_gateway::AiGateway;
use crate::application::registration_service::{insert_activity, now_rfc3339, RegistrationService};
use crate::infrastructure::db::{Database, DbError, ReadRow};
use crate::protocol::context_builder::{
    build_environment, build_plugin_action_context, ActionInput, ContextBase, ContextPaths,
};
use crate::protocol::event_parser::ProtocolVersion;
use crate::protocol::manifest_loader::Manifest;
use crate::protocol::path_resolver::{
    resolve_executable, resolve_working_directory, WindowsPathEnv,
};
use crate::runtime::process_supervisor::CancelReason;
use chrono::{SecondsFormat, Utc};
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Plugin action runs (supervised via ProcessSupervisor)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum PluginActionState {
    Running,
    Succeeded,
    Failed,
    TimedOut,
    Cancelled,
    Interrupted,
}

impl PluginActionState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }

    fn from_wire(raw: &str) -> Self {
        match raw {
            "succeeded" => Self::Succeeded,
            "failed" => Self::Failed,
            "timed_out" => Self::TimedOut,
            "cancelled" => Self::Cancelled,
            "interrupted" => Self::Interrupted,
            _ => Self::Running,
        }
    }

    fn is_terminal(self) -> bool {
        !matches!(self, Self::Running)
    }
}

/// Terminal action status carried by `pm-plugin-action` events.
fn terminal_event_status(state: PluginActionState) -> Option<&'static str> {
    match state {
        PluginActionState::Succeeded => Some("succeeded"),
        PluginActionState::Failed => Some("failed"),
        PluginActionState::Cancelled => Some("cancelled"),
        PluginActionState::TimedOut => Some("timeout"),
        PluginActionState::Running | PluginActionState::Interrupted => None,
    }
}

/// Payload of the `pm-plugin-action` event: emitted once after a plugin
/// action run reaches a terminal state (succeeded / failed / cancelled /
/// timeout).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PluginActionTerminalEvent {
    pub registration_id: String,
    pub run_id: String,
    pub status: String,
    pub exit_code: Option<i64>,
    pub error_message: Option<String>,
    pub finished_at: String,
}

/// Optional sink receiving terminal plugin-action events (injected by the
/// composition root; `None` keeps headless/test operation unchanged).
pub type PluginActionEventSink = Arc<dyn Fn(PluginActionTerminalEvent) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PluginActionResultSummary {
    pub run_id: String,
    pub exit_code: Option<i64>,
    pub timed_out: bool,
    pub cancelled: bool,
    pub results: Vec<Value>,
    pub ui_blocks: Vec<Value>,
    pub artifacts: Vec<Value>,
    pub links: Vec<Value>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PluginActionRunView {
    pub id: String,
    pub registration_id: String,
    pub action_id: String,
    pub slot: String,
    pub target_registration_id: Option<String>,
    pub payload_keys: Vec<String>,
    pub package_generation: i64,
    pub state: PluginActionState,
    pub exit_code: Option<i64>,
    pub timed_out: bool,
    pub cancelled: bool,
    pub result: Option<Value>,
    pub log_path: Option<String>,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub duration_ms: Option<i64>,
}

fn parse_payload_keys(raw: Option<&str>) -> Vec<String> {
    raw.and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
        .unwrap_or_default()
}

fn view_from_read_row(row: &ReadRow) -> PluginActionRunView {
    let result = row_opt_text(row, "result")
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .filter(|value| !value.is_null());
    PluginActionRunView {
        id: row_text(row, "id"),
        registration_id: row_text(row, "registration_id"),
        action_id: row_text(row, "action_id"),
        slot: row_text(row, "slot"),
        target_registration_id: row_opt_text(row, "target_registration_id"),
        payload_keys: parse_payload_keys(row_opt_text(row, "payload_summary_json").as_deref()),
        package_generation: row_i64(row, "package_generation"),
        state: PluginActionState::from_wire(&row_text(row, "state")),
        exit_code: row_opt_i64(row, "exit_code"),
        timed_out: row_flag(row, "timed_out"),
        cancelled: row_flag(row, "cancelled"),
        result,
        log_path: row_opt_text(row, "log_path"),
        started_at: row_text(row, "started_at"),
        finished_at: row_opt_text(row, "finished_at"),
        duration_ms: row_opt_i64(row, "duration_ms"),
    }
}

const RUN_COLUMNS: &str = "id, registration_id, action_id, slot, target_registration_id,
    payload_summary_json, package_generation, state, exit_code, timed_out, cancelled,
    result_json, log_path, started_at, finished_at, duration_ms";

fn load_run_view(db: &Database, run_id: &str) -> Result<Option<PluginActionRunView>, PluginError> {
    let sql = format!(
        "SELECT {RUN_COLUMNS}, result_json AS result FROM plugin_action_runs WHERE id = ?1"
    );
    let rows = db
        .read_json(&sql, &[&run_id])
        .map_err(PluginError::storage)?;
    Ok(rows.first().map(view_from_read_row))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct StartPluginActionRequest {
    pub registration_id: String,
    pub action_id: String,
    pub slot: String,
    pub payload: Value,
    pub target_registration_id: Option<String>,
}

impl StartPluginActionRequest {
    pub fn new(
        registration_id: impl Into<String>,
        action_id: impl Into<String>,
        slot: impl Into<String>,
    ) -> Self {
        Self {
            registration_id: registration_id.into(),
            action_id: action_id.into(),
            slot: slot.into(),
            payload: Value::Object(Map::new()),
            target_registration_id: None,
        }
    }

    pub fn with_payload(mut self, payload: Value) -> Self {
        self.payload = payload;
        self
    }

    pub fn with_target_registration_id(mut self, target: Option<String>) -> Self {
        self.target_registration_id = target;
        self
    }
}

#[derive(Debug, Clone)]
pub struct PluginActionJob {
    pub run_id: String,
    pub registration_id: String,
    pub package_dir: PathBuf,
    pub run_dir: PathBuf,
    pub cancel_file: PathBuf,
    pub log_file: PathBuf,
    pub manifest: Manifest,
    pub negotiated: crate::protocol::manifest_loader::Negotiated,
    pub resolved_executable: crate::protocol::path_resolver::ResolvedExecutable,
    pub args: Vec<String>,
    pub working_dir: PathBuf,
    pub environment: BTreeMap<String, String>,
    pub context_json: String,
    pub timeout_seconds: u64,
    pub stop_grace_seconds: u64,
    pub context: Arc<crate::application::task_service::RunContextFile>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PluginActionOutcome {
    pub exit_code: Option<i64>,
    pub timed_out: bool,
    pub cancelled: bool,
    pub results: Vec<Value>,
    pub ui_blocks: Vec<Value>,
    pub artifacts: Vec<Value>,
    pub links: Vec<Value>,
    pub warnings: Vec<String>,
    pub failure_message: Option<String>,
}

impl PluginActionOutcome {
    pub fn exited(exit_code: i64) -> Self {
        Self {
            exit_code: Some(exit_code),
            timed_out: false,
            cancelled: false,
            results: Vec::new(),
            ui_blocks: Vec::new(),
            artifacts: Vec::new(),
            links: Vec::new(),
            warnings: Vec::new(),
            failure_message: None,
        }
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            exit_code: None,
            timed_out: false,
            cancelled: false,
            results: Vec::new(),
            ui_blocks: Vec::new(),
            artifacts: Vec::new(),
            links: Vec::new(),
            warnings: Vec::new(),
            failure_message: Some(message.into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginActionExecError {
    pub message: String,
}

impl PluginActionExecError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for PluginActionExecError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PluginActionExecError {}

#[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
struct FinalizePayload {
    state: PluginActionState,
    exit_code: Option<i64>,
    timed_out: bool,
    cancelled: bool,
    summary: PluginActionResultSummary,
    started_at_instant: Instant,
}

/// Shared registry of active action controls plus database-backed run
/// records. Safe to share across Tauri commands via `Arc`.
pub struct PluginActionManager {
    db: Arc<Database>,
    data_dir: PathBuf,
    executor: Arc<dyn PluginActionExecutor>,
    controls: Arc<Mutex<HashMap<String, Arc<PluginActionControl>>>>,
    gateway_port: u16,
    ai_gateway: Option<AiGateway>,
    event_sink: Mutex<Option<PluginActionEventSink>>,
}

impl PluginActionManager {
    pub fn new(db: Arc<Database>, data_dir: PathBuf) -> Self {
        Self::with_executor(
            db,
            data_dir,
            Arc::new(ProcessPluginActionExecutor),
            DEFAULT_HOST_GATEWAY_PORT,
        )
    }

    pub fn with_executor(
        db: Arc<Database>,
        data_dir: PathBuf,
        executor: Arc<dyn PluginActionExecutor>,
        gateway_port: u16,
    ) -> Self {
        Self {
            db,
            data_dir,
            executor,
            controls: Arc::new(Mutex::new(HashMap::new())),
            gateway_port,
            ai_gateway: None,
            event_sink: Mutex::new(None),
        }
    }

    pub fn with_ai_gateway(mut self, gateway: AiGateway) -> Self {
        self.ai_gateway = Some(gateway);
        self
    }

    /// Inject the terminal-event sink (e.g. a Tauri `AppHandle::emit` bridge).
    pub fn with_event_sink(self, sink: PluginActionEventSink) -> Self {
        self.set_event_sink(sink);
        self
    }

    /// Install/replace the terminal-event sink. Without a sink no event is
    /// produced and run behaviour is unchanged.
    pub fn set_event_sink(&self, sink: PluginActionEventSink) {
        *self
            .event_sink
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(sink);
    }

    pub fn clear_event_sink(&self) {
        *self
            .event_sink
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    fn snapshot_event_sink(&self) -> Option<PluginActionEventSink> {
        self.event_sink
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn database(&self) -> Arc<Database> {
        self.db.clone()
    }

    /// Number of plugin action runs currently owned by this host generation.
    pub fn active_run_count(&self) -> usize {
        self.controls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    fn revoke_run_gateway(&self, run_id: &str) {
        if let Some(gateway) = &self.ai_gateway {
            gateway.revoke_run(run_id);
        }
    }

    pub fn list_runs(
        &self,
        registration_id: &str,
        limit: Option<u32>,
    ) -> Result<Vec<PluginActionRunView>, PluginError> {
        let _ = require_live_row(&self.db, registration_id)?;
        let limit = limit.unwrap_or(50).clamp(1, 200);
        let sql = format!(
            "SELECT {RUN_COLUMNS}, result_json AS result FROM plugin_action_runs
             WHERE registration_id = ?1
             ORDER BY started_at DESC, id DESC LIMIT ?2"
        );
        let rows = self
            .db
            .read_json(&sql, &[&registration_id, &(limit as i64)])
            .map_err(PluginError::storage)?;
        Ok(rows.iter().map(view_from_read_row).collect())
    }

    pub fn get_run(&self, run_id: &str) -> Result<PluginActionRunView, PluginError> {
        load_run_view(&self.db, run_id)?.ok_or_else(|| {
            PluginError::new(
                PluginErrorCode::ActionRunNotFound,
                format!("plugin action run `{run_id}` was not found"),
            )
        })
    }

    pub fn start(
        &self,
        request: StartPluginActionRequest,
    ) -> Result<PluginActionRunView, PluginError> {
        let row = require_live_row(&self.db, &request.registration_id)?;
        if row.kind != "plugin" {
            return Err(PluginError::new(
                PluginErrorCode::NotPlugin,
                "only kind: plugin packages can run plugin actions",
            ));
        }
        if !row.trusted || !row.available {
            return Err(PluginError::new(
                PluginErrorCode::Unavailable,
                "plugin package is not trusted/available",
            ));
        }
        let manifest = row.manifest()?;
        let permissions = row.permissions(&manifest);
        if !permissions.iter().any(|permission| permission == "actions") {
            return Err(PluginError::new(
                PluginErrorCode::PermissionRequired,
                "plugin does not have the `actions` permission",
            ));
        }
        let action = manifest
            .actions
            .iter()
            .find(|action| action.id == request.action_id)
            .ok_or_else(|| {
                PluginError::new(
                    PluginErrorCode::ActionNotFound,
                    format!(
                        "action `{}` is not declared by this plugin",
                        request.action_id
                    ),
                )
            })?;
        if !request.payload.is_object() {
            return Err(PluginError::new(
                PluginErrorCode::InvalidArgument,
                "action payload must be a JSON object",
            ));
        }
        let payload_size = serde_json::to_string(&request.payload)
            .map_err(|error| PluginError::invalid(error.to_string()))?
            .len();
        if payload_size > MAX_ACTION_PAYLOAD_BYTES {
            return Err(PluginError::new(
                PluginErrorCode::InvalidArgument,
                "action payload exceeds 64 KiB",
            ));
        }
        let negotiated = manifest
            .negotiate(&crate::protocol::manifest_loader::HostSupport::v1_3_default())
            .map_err(|error| PluginError::new(PluginErrorCode::InvalidManifest, error.message))?;
        let package_dir = PathBuf::from(&row.path);
        let resolved_executable = resolve_executable(
            &package_dir,
            &action.executable,
            &WindowsPathEnv::from_current_process(),
        )
        .map_err(|error| PluginError::invalid(error.message))?;
        let working_dir = resolve_working_directory(&package_dir, &action.working_directory)
            .map_err(|error| PluginError::invalid(error.message))?;
        let run_id = Uuid::now_v7().to_string();
        let started_at = Utc::now();
        let started_at_text = started_at.to_rfc3339_opts(SecondsFormat::Millis, true);
        let run_dir = self.data_dir.join("runs").join(&run_id);
        let log_dir = self
            .data_dir
            .join("logs")
            .join("plugins")
            .join(&request.registration_id)
            .join(&run_id);
        let log_file = log_dir.join("run.log");
        let cancel_file = run_dir.join("cancel.requested");
        let context_file = run_dir.join("context.json");
        let registration_uuid = Uuid::parse_str(&request.registration_id)
            .map_err(|error| PluginError::invalid(format!("invalid registration id: {error}")))?;
        let run_uuid =
            Uuid::parse_str(&run_id).map_err(|error| PluginError::invalid(error.to_string()))?;
        let target_uuid = match &request.target_registration_id {
            Some(target) => Some(Uuid::parse_str(target).map_err(|error| {
                PluginError::invalid(format!("invalid target registration id: {error}"))
            })?),
            None => None,
        };
        let mut base = ContextBase::new(
            env!("CARGO_PKG_VERSION"),
            registration_uuid,
            run_uuid,
            started_at,
            "zh-CN",
            "UTC",
            ContextPaths::new(
                package_dir.to_string_lossy().into_owned(),
                run_dir.to_string_lossy().into_owned(),
                log_dir.to_string_lossy().into_owned(),
                cancel_file.to_string_lossy().into_owned(),
            ),
            10,
        );
        if let Some(gateway) = &self.ai_gateway {
            let manifest_allows = manifest.has_permission("ai.gateway")
                && negotiated.core.at_least(ProtocolVersion::new(1, 2));
            if let Some(prepared) =
                gateway.prepare_run_gateway(&request.registration_id, &run_id, manifest_allows)
            {
                base = base.with_ai_gateway(prepared.context);
            }
        }
        let action_input = ActionInput::new(
            action.id.clone(),
            request.slot.clone(),
            request.payload.clone(),
        )
        .with_target_registration_id(target_uuid);
        let context_value =
            match build_plugin_action_context(&manifest, &negotiated, &base, &action_input) {
                Ok(value) => value,
                Err(error) => {
                    self.revoke_run_gateway(&run_id);
                    return Err(PluginError::invalid(error.message));
                }
            };
        let context_json = match serde_json::to_string_pretty(&context_value) {
            Ok(value) => value,
            Err(error) => {
                self.revoke_run_gateway(&run_id);
                return Err(PluginError::invalid(error.to_string()));
            }
        };
        let environment = build_environment(&manifest, &negotiated, &base, "context.json");
        let environment = {
            let mut env_map = environment;
            env_map.insert(
                "PM_CONTEXT_FILE".to_string(),
                context_file.to_string_lossy().into_owned(),
            );
            env_map
        };
        let payload_keys: Vec<String> = request
            .payload
            .as_object()
            .map(|object| object.keys().cloned().collect())
            .unwrap_or_default();
        let payload_summary_json = serde_json::to_string(&payload_keys).unwrap_or_default();
        let per_plugin_limit = row.effective_action_concurrency() as i64;

        let registration = RegistrationService::new(&self.db);
        let mut captured: Option<PluginError> = None;
        let insert_result = registration.write_txn(|tx| {
            let current = match load_row_conn(tx, &request.registration_id) {
                Ok(Some(row)) if row.removed_at.is_none() => row,
                Ok(_) => {
                    let error = PluginError::new(
                        PluginErrorCode::RegistrationNotFound,
                        "plugin registration is no longer available",
                    );
                    captured = Some(error.clone());
                    return Err(RegistrationError::new(
                        RegistrationErrorCode::RegistrationNotFound,
                        error.message,
                    ));
                }
                Err(error) => {
                    captured = Some(error.clone());
                    return Err(RegistrationError::new(
                        RegistrationErrorCode::Storage,
                        error.message,
                    ));
                }
            };
            if !current.trusted || !current.available {
                let error = PluginError::new(
                    PluginErrorCode::Unavailable,
                    "plugin package is not trusted/available",
                );
                captured = Some(error.clone());
                return Err(RegistrationError::new(
                    RegistrationErrorCode::InvalidPolicy,
                    error.message,
                ));
            }
            let active_for_plugin: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM plugin_action_runs
                     WHERE registration_id = ?1 AND state = 'running'",
                    params![request.registration_id],
                    |row| row.get(0),
                )
                .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
            if active_for_plugin >= per_plugin_limit {
                let error = PluginError::new(
                    PluginErrorCode::ConcurrencyLimit,
                    format!(
                        "plugin action concurrency limit reached ({active_for_plugin}/{per_plugin_limit})"
                    ),
                );
                captured = Some(error.clone());
                return Err(RegistrationError::new(
                    RegistrationErrorCode::InvalidPolicy,
                    error.message,
                ));
            }
            let active_global: i64 = tx
                .query_row(
                    "SELECT COUNT(*) FROM plugin_action_runs WHERE state = 'running'",
                    [],
                    |row| row.get(0),
                )
                .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
            if active_global >= GLOBAL_ACTION_CONCURRENCY as i64 {
                let error = PluginError::new(
                    PluginErrorCode::ConcurrencyLimit,
                    format!(
                        "global plugin action concurrency limit reached ({active_global}/{GLOBAL_ACTION_CONCURRENCY})"
                    ),
                );
                captured = Some(error.clone());
                return Err(RegistrationError::new(
                    RegistrationErrorCode::InvalidPolicy,
                    error.message,
                ));
            }
            tx.execute(
                "INSERT INTO plugin_action_runs
                     (id, registration_id, action_id, slot, target_registration_id,
                      payload_summary_json, package_generation, state, timed_out, cancelled,
                      log_path, started_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'running', 0, 0, ?8, ?9)",
                params![
                    run_id,
                    request.registration_id,
                    request.action_id,
                    request.slot,
                    request.target_registration_id,
                    payload_summary_json,
                    current.package_generation,
                    log_file.to_string_lossy().into_owned(),
                    started_at_text,
                ],
            )
            .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
            Ok(())
        });
        if let Err(error) = insert_result {
            self.revoke_run_gateway(&run_id);
            return Err(match captured {
                Some(error) => error,
                None => PluginError::from_registration(error),
            });
        }

        let job = match self.prepare_job(
            run_id.clone(),
            &request.registration_id,
            &package_dir,
            &run_dir,
            &log_dir,
            &cancel_file,
            &context_file,
            &context_json,
            manifest.clone(),
            negotiated.clone(),
            resolved_executable,
            action.args.clone(),
            working_dir,
            environment,
            action.timeout_seconds as u64,
            10,
        ) {
            Ok(Some(job)) => job,
            Ok(None) => {
                self.revoke_run_gateway(&run_id);
                let outcome = PluginActionOutcome::failed("failed to create action run files");
                return self.finalize_run(&run_id, outcome, started_at_text, Instant::now());
            }
            Err(error) => {
                self.revoke_run_gateway(&run_id);
                let message = error.message.clone();
                let outcome = PluginActionOutcome::failed(message);
                let _ = self.finalize_run(&run_id, outcome, started_at_text, Instant::now());
                return Err(error);
            }
        };
        let control = Arc::new(PluginActionControl::new());
        self.controls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(run_id.clone(), control.clone());
        let manager_db = self.db.clone();
        let manager_executor = self.executor.clone();
        let manager_controls = self.controls.clone();
        let manager_gateway = self.ai_gateway.clone();
        let manager_event_sink = self.snapshot_event_sink();
        let thread_run_id = run_id.clone();
        let thread_started_at = started_at_text.clone();
        let started_instant = Instant::now();
        let spawn_result = std::thread::Builder::new()
            .name(format!("plugin-action-{run_id}"))
            .spawn(move || {
                let outcome = match manager_executor.execute(job.clone(), control.clone()) {
                    Ok(outcome) => outcome,
                    Err(error) => PluginActionOutcome::failed(error.message),
                };
                if let Some(gateway) = &manager_gateway {
                    gateway.revoke_run(&thread_run_id);
                }
                let _ = job.context.scrub_and_remove();
                let _ = fs::remove_file(&job.cancel_file);
                let _ = fs::remove_dir(&job.run_dir);
                let control = manager_controls
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&thread_run_id);
                let _ = finalize_run_in_db(
                    &manager_db,
                    &thread_run_id,
                    outcome,
                    thread_started_at,
                    started_instant,
                    control.as_deref(),
                    manager_event_sink.as_ref(),
                );
            });
        if let Err(error) = spawn_result {
            self.revoke_run_gateway(&run_id);
            self.controls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&run_id);
            let _ = self.finalize_run(
                &run_id,
                PluginActionOutcome::failed(format!("cannot start action thread: {error}")),
                started_at_text,
                Instant::now(),
            );
            return Err(PluginError::new(
                PluginErrorCode::Unavailable,
                format!("cannot start plugin action thread: {error}"),
            ));
        }
        self.get_run(&run_id)
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_job(
        &self,
        run_id: String,
        registration_id: &str,
        package_dir: &Path,
        run_dir: &Path,
        log_dir: &Path,
        cancel_file: &Path,
        context_file: &Path,
        context_json: &str,
        manifest: Manifest,
        negotiated: crate::protocol::manifest_loader::Negotiated,
        resolved_executable: crate::protocol::path_resolver::ResolvedExecutable,
        args: Vec<String>,
        working_dir: PathBuf,
        environment: BTreeMap<String, String>,
        timeout_seconds: u64,
        stop_grace_seconds: u64,
    ) -> Result<Option<PluginActionJob>, PluginError> {
        fs::create_dir_all(run_dir).map_err(|error| {
            PluginError::storage(format!("cannot create run directory: {error}"))
        })?;
        if let Err(error) = fs::create_dir_all(log_dir) {
            let _ = fs::remove_dir(run_dir);
            return Err(PluginError::storage(format!(
                "cannot create log directory: {error}"
            )));
        }
        let context = match crate::application::task_service::RunContextFile::create(
            context_file,
            context_json.as_bytes(),
        ) {
            Ok(context) => context,
            Err(error) => {
                let _ = fs::remove_dir(run_dir);
                return Err(PluginError::storage(error.to_string()));
            }
        };
        Ok(Some(PluginActionJob {
            run_id,
            registration_id: registration_id.to_string(),
            package_dir: package_dir.to_path_buf(),
            run_dir: run_dir.to_path_buf(),
            cancel_file: cancel_file.to_path_buf(),
            log_file: log_dir.join("run.log"),
            manifest,
            negotiated,
            resolved_executable,
            args,
            working_dir,
            environment,
            context_json: context_json.to_string(),
            timeout_seconds,
            stop_grace_seconds,
            context,
        }))
    }

    pub fn cancel(&self, run_id: &str) -> Result<PluginActionRunView, PluginError> {
        let view = self.get_run(run_id)?;
        if view.state.is_terminal() {
            return Ok(view);
        }
        let control = self
            .controls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(run_id)
            .cloned();
        if let Some(control) = control {
            control.request_cancel(CancelReason::User);
            self.revoke_run_gateway(run_id);
            Ok(self.get_run(run_id)?)
        } else {
            // A persisted running row without an in-process control belongs
            // to a previous host generation and can only be interrupted.
            let registration = RegistrationService::new(&self.db);
            let ts = now_rfc3339();
            let _ = registration.write_txn(|tx| {
                tx.execute(
                    "UPDATE plugin_action_runs
                     SET state = 'interrupted', cancelled = 1, finished_at = ?1
                     WHERE id = ?2 AND state = 'running'",
                    params![ts, run_id],
                )
                .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
                Ok(())
            });
            self.revoke_run_gateway(run_id);
            self.get_run(run_id)
        }
    }

    pub fn cancel_all_for_registration(&self, registration_id: &str) -> usize {
        let active_ids: Vec<String> = {
            let controls = self
                .controls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            controls
                .iter()
                .filter_map(|(run_id, control)| {
                    if !control.is_cancelled() {
                        // Registration membership is confirmed against the DB
                        // below to avoid a second in-memory index.
                        Some(run_id.clone())
                    } else {
                        None
                    }
                })
                .collect()
        };
        let mut cancelled = 0;
        for run_id in active_ids {
            let Ok(Some(view)) = load_run_view(&self.db, &run_id) else {
                continue;
            };
            if view.registration_id != registration_id || view.state.is_terminal() {
                continue;
            }
            let control = self
                .controls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&run_id)
                .cloned();
            if let Some(control) = control {
                if control.request_cancel(CancelReason::User) {
                    cancelled += 1;
                }
                self.revoke_run_gateway(&run_id);
            }
        }
        cancelled
    }

    pub fn request_shutdown(&self) {
        let run_ids: Vec<String> = {
            let controls = self
                .controls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for control in controls.values() {
                control.request_cancel(CancelReason::Shutdown);
            }
            controls.keys().cloned().collect()
        };
        for run_id in run_ids {
            self.revoke_run_gateway(&run_id);
        }
    }

    /// Force-terminates plugin action runs that did not exit after their
    /// cooperative shutdown grace period elapsed (bounded shutdown deadline).
    pub fn force_shutdown(&self) -> usize {
        let controls = self
            .controls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for control in controls.values() {
            control.request_cancel(CancelReason::Shutdown);
            control.request_force_terminate();
        }
        controls.len()
    }

    pub fn recover_interrupted_runs(&self) -> Result<usize, PluginError> {
        let registration = RegistrationService::new(&self.db);
        let mut recovered = 0usize;
        let ts = now_rfc3339();
        registration
            .write_txn(|tx| {
                let rows: Vec<(String, String, Option<String>)> = {
                    let mut stmt = tx
                        .prepare(
                            "SELECT id, registration_id, started_at
                             FROM plugin_action_runs WHERE state = 'running'",
                        )
                        .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
                    let mapped = stmt
                        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
                        .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
                    mapped
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(|error| RegistrationError::storage(DbError::from(error)))?
                };
                for (run_id, registration_id, _started_at) in rows {
                    tx.execute(
                        "UPDATE plugin_action_runs
                         SET state = 'interrupted', finished_at = ?1,
                             duration_ms = COALESCE(duration_ms, 0)
                         WHERE id = ?2 AND state = 'running'",
                        params![ts, run_id],
                    )
                    .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
                    insert_activity(
                        tx,
                        "plugin",
                        &registration_id,
                        "plugin_action_interrupted",
                        "Plugin action run interrupted by application restart",
                        Some(&json!({"runId": run_id})),
                        &ts,
                    )
                    .map_err(RegistrationError::storage)?;
                    recovered += 1;
                }
                Ok(())
            })
            .map_err(PluginError::from_registration)?;
        Ok(recovered)
    }

    fn finalize_run(
        &self,
        run_id: &str,
        outcome: PluginActionOutcome,
        started_at: String,
        started_instant: Instant,
    ) -> Result<PluginActionRunView, PluginError> {
        let sink = self.snapshot_event_sink();
        finalize_run_in_db(
            &self.db,
            run_id,
            outcome,
            started_at,
            started_instant,
            None,
            sink.as_ref(),
        )?;
        self.get_run(run_id)
    }

    pub fn gateway_port(&self) -> u16 {
        self.gateway_port
    }
}

fn finalize_run_in_db(
    db: &Database,
    run_id: &str,
    outcome: PluginActionOutcome,
    _started_at: String,
    started_instant: Instant,
    control: Option<&PluginActionControl>,
    event_sink: Option<&PluginActionEventSink>,
) -> Result<(), PluginError> {
    let error_message = outcome.failure_message.clone();
    let exit_code = outcome.exit_code;
    let control_reason = control.and_then(|control| control.cancel_reason());
    let timed_out = outcome.timed_out || control_reason == Some(CancelReason::Timeout);
    let cancelled = outcome.cancelled
        || matches!(
            control_reason,
            Some(CancelReason::User) | Some(CancelReason::Shutdown) | Some(CancelReason::Restart)
        );
    let state = if timed_out {
        PluginActionState::TimedOut
    } else if cancelled {
        PluginActionState::Cancelled
    } else if outcome.failure_message.is_some() {
        PluginActionState::Failed
    } else if outcome.exit_code == Some(0) {
        PluginActionState::Succeeded
    } else {
        PluginActionState::Failed
    };
    let duration_ms = i64::try_from(started_instant.elapsed().as_millis()).unwrap_or(i64::MAX);
    let mut summary = PluginActionResultSummary {
        run_id: run_id.to_string(),
        exit_code: outcome.exit_code,
        timed_out,
        cancelled,
        results: outcome.results,
        ui_blocks: outcome.ui_blocks,
        artifacts: outcome.artifacts,
        links: outcome.links,
        warnings: outcome.warnings,
    };
    if let Some(message) = &outcome.failure_message {
        summary.warnings.push(message.clone());
    }
    let result_json = serde_json::to_string(&summary).unwrap_or_else(|_| "{}".to_string());
    let registration = RegistrationService::new(db);
    let mut captured: Option<PluginError> = None;
    // (registration_id, finished_at) recorded only when this call actually
    // moves a `running` row to a terminal state, i.e. emits exactly once.
    let mut finalized: Option<(String, String)> = None;
    let result = registration.write_txn(|tx| {
        let row: Option<(String, String)> = tx
            .query_row(
                "SELECT registration_id, state FROM plugin_action_runs WHERE id = ?1",
                params![run_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
        let Some((registration_id, current_state)) = row else {
            let error = PluginError::new(
                PluginErrorCode::ActionRunNotFound,
                format!("plugin action run `{run_id}` was not found"),
            );
            captured = Some(error.clone());
            return Err(RegistrationError::new(
                RegistrationErrorCode::RegistrationNotFound,
                error.message,
            ));
        };
        if current_state != "running" {
            return Ok(());
        }
        let ts = now_rfc3339();
        tx.execute(
            "UPDATE plugin_action_runs
             SET state = ?1, exit_code = ?2, timed_out = ?3, cancelled = ?4,
                 result_json = ?5, finished_at = ?6, duration_ms = ?7
             WHERE id = ?8 AND state = 'running'",
            params![
                state.as_str(),
                outcome.exit_code,
                i64::from(timed_out),
                i64::from(cancelled),
                result_json,
                ts,
                duration_ms,
                run_id,
            ],
        )
        .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
        insert_activity(
            tx,
            "plugin",
            &registration_id,
            "plugin_action_completed",
            &format!(
                "Plugin action `{}` ended with `{}`",
                summary.run_id,
                state.as_str()
            ),
            Some(&json!({
                "runId": run_id,
                "state": state.as_str(),
                "exitCode": outcome.exit_code,
                "timedOut": timed_out,
                "cancelled": cancelled,
                "durationMs": duration_ms,
            })),
            &ts,
        )
        .map_err(RegistrationError::storage)?;
        finalized = Some((registration_id, ts));
        Ok(())
    });
    match result {
        Ok(()) => {
            if let (Some(sink), Some((registration_id, finished_at)), Some(status)) =
                (event_sink, finalized, terminal_event_status(state))
            {
                sink(PluginActionTerminalEvent {
                    registration_id,
                    run_id: run_id.to_string(),
                    status: status.to_string(),
                    exit_code,
                    error_message,
                    finished_at,
                });
            }
            Ok(())
        }
        Err(error) => Err(match captured {
            Some(error) => error,
            None => PluginError::from_registration(error),
        }),
    }
}
