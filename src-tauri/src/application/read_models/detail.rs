//! Task, execution and service detail read models.

use crate::domain::schedule::ScheduleSpec;
use crate::domain::service_state::ServiceState;
use crate::domain::types::{AttemptState, ExecutionState, FailureReason, OverlapPolicy};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

use super::dashboard::{ExecutionCard, TaskSchedule};
use super::shared::{
    effective_service_state, execution_card_from_row, flag, opt_int, opt_text, parse_opt_failure,
    parse_ready, parse_stored, service_summary_kind, task_summary_kind, text_or, u32_from,
    AllowedAction, ReadyLinkDto, ServicePolicyDto, SummaryKind, TaskPolicyDto, TaskStats,
};
use super::{ReadModelError, ReadModels};

// ---------------------------------------------------------------------------
// Task detail
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct QueuedRequestCard {
    pub request_id: String,
    pub registration_id: String,
    pub queued_at: String,
    pub trigger_type: String,
    pub principal_type: String,
    pub principal_id: String,
    pub inputs_summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionResultDto {
    pub execution_id: String,
    pub request_id: String,
    pub status: ExecutionState,
    pub attempt: u32,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub exit_code: Option<i64>,
    pub failure_reason: Option<FailureReason>,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct TaskDetail {
    pub revision: i64,
    pub registration_id: String,
    pub task_definition_id: String,
    pub kind: String,
    pub manifest_id: String,
    pub name: String,
    pub version: Option<String>,
    pub package_path: String,
    pub available: bool,
    pub trusted: bool,
    pub summary_kind: SummaryKind,
    pub policy: TaskPolicyDto,
    /// Manifest `inputs[]` spec objects in declaration order (raw, validated
    /// at registration). Empty when the manifest declares no inputs.
    pub input_specs: Vec<Value>,
    pub schedule: TaskSchedule,
    pub active_executions: Vec<ExecutionCard>,
    pub queued_one: Option<QueuedRequestCard>,
    pub next_retry_at: Option<String>,
    pub recent_result: Option<ExecutionResultDto>,
    /// Not persisted in the v1.3 schema yet (future `last_manual_inputs_json`).
    pub last_manual_inputs: Option<Value>,
    /// Not persisted in the v1.3 schema yet (future `scheduled_inputs_json`).
    pub scheduled_inputs: Option<Value>,
    /// Script AI gateway policy: phase 4.2+.
    pub ai_policy: Option<Value>,
    /// Future `allowed_input_roots_json`.
    pub allowed_input_roots: Vec<String>,
    /// Plugin detail tabs mounted on this task: no plugin contribution
    /// storage/Host yet.
    pub contributed_tabs: Vec<Value>,
    pub contributed_actions: Vec<Value>,
    pub allowed_actions: Vec<AllowedAction>,
}

// ---------------------------------------------------------------------------
// Execution detail
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AttemptDto {
    pub attempt_id: String,
    /// Alias of `attempt_id` for the run-scoped APIs.
    pub run_id: String,
    pub attempt_no: u32,
    pub state: AttemptState,
    pub exit_code: Option<i64>,
    pub failure_reason: Option<FailureReason>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    /// Whether the per-attempt log file still exists on disk.
    pub log_available: bool,
    pub summary: Option<String>,
    pub results_truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactDto {
    pub id: String,
    pub run_id: Option<String>,
    pub kind: String,
    pub path: String,
    pub label: Option<String>,
    pub description: Option<String>,
    pub available: bool,
    pub truncated: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct StructuredEventDto {
    pub id: i64,
    pub seq: i64,
    pub event_type: String,
    pub payload: Value,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionDetail {
    pub revision: i64,
    pub execution: ExecutionCard,
    pub task_name: String,
    pub registration_id: String,
    pub attempts: Vec<AttemptDto>,
    pub artifacts: Vec<ArtifactDto>,
    pub structured_events: Vec<StructuredEventDto>,
    /// PMSP 1.2 declarative `ui.blocks` results: not persisted yet.
    pub ui_blocks: Vec<Value>,
    /// Protocol warnings tied to this execution: not persisted yet.
    pub protocol_warnings: Vec<Value>,
}

// ---------------------------------------------------------------------------
// Service detail
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryChainDto {
    pub chain_id: String,
    /// `active | waiting_restart | restart_failed | cancelled`
    pub state: String,
    pub restart_attempt: u32,
    pub restart_budget_used: u32,
    pub next_restart_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ServiceSessionDto {
    pub session_id: String,
    pub state: ServiceState,
    pub trigger_type: String,
    pub caller_id: Option<String>,
    pub pid: Option<i64>,
    pub started_at: Option<String>,
    pub ready_at: Option<String>,
    pub finished_at: Option<String>,
    pub exit_code: Option<i64>,
    pub summary: Option<String>,
    pub recovery_chain_id: Option<String>,
    pub ready_url: Option<String>,
    pub ready_message: Option<String>,
    pub ready_links: Vec<ReadyLinkDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ServiceDetail {
    pub revision: i64,
    pub registration_id: String,
    pub service_definition_id: String,
    pub kind: String,
    pub manifest_id: String,
    pub name: String,
    pub version: Option<String>,
    pub package_path: String,
    pub available: bool,
    pub trusted: bool,
    pub summary_kind: SummaryKind,
    pub state: ServiceState,
    pub policy: ServicePolicyDto,
    pub current_session: Option<ServiceSessionDto>,
    pub last_session: Option<ServiceSessionDto>,
    pub recent_sessions: Vec<ServiceSessionDto>,
    pub recovery_chain: Option<RecoveryChainDto>,
    pub restart_attempt: u32,
    pub restart_budget_used: u32,
    pub remaining_restarts: u32,
    pub next_restart_at: Option<String>,
    pub ready_url: Option<String>,
    pub ready_message: Option<String>,
    pub ready_links: Vec<ReadyLinkDto>,
    /// Script AI gateway policy: phase 4.2+.
    pub ai_policy: Option<Value>,
    pub contributed_tabs: Vec<Value>,
    pub contributed_actions: Vec<Value>,
    pub allowed_actions: Vec<AllowedAction>,
}

impl ReadModels {
    // -- Task detail --------------------------------------------------------

    pub fn task_detail(&self, registration_id: &str) -> Result<TaskDetail, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT id, path, manifest_id, name, version, kind, manifest_json,
                    trusted, available, removed_at
             FROM registered_scripts WHERE id = ?1",
            &[&registration_id],
        )?;
        let Some(reg) = rows.first() else {
            return Err(ReadModelError::not_found(format!(
                "registration `{registration_id}` was not found"
            )));
        };
        if text_or(reg, "kind") != "task" || opt_text(reg, "removed_at").is_some() {
            return Err(ReadModelError::not_found(format!(
                "task registration `{registration_id}` was not found"
            )));
        }

        let def_rows = self.db.read_json(
            "SELECT id, display_name, timeout_seconds, max_retries, retry_interval_seconds,
                    stop_grace_seconds, overlap_policy, max_parallel_executions, last_manual_inputs_json
             FROM task_definitions WHERE registration_id = ?1 LIMIT 1",
            &[&registration_id],
        )?;
        let Some(def) = def_rows.first() else {
            return Err(ReadModelError::not_found(format!(
                "task definition for `{registration_id}` was not found"
            )));
        };
        let task_id = text_or(def, "id");
        let policy = TaskPolicyDto {
            timeout_seconds: opt_int(def, "timeout_seconds")
                .and_then(|value| u64::try_from(value).ok()),
            max_retries: u32_from(opt_int(def, "max_retries").unwrap_or(0)),
            retry_interval_seconds: u64::try_from(opt_int(def, "retry_interval_seconds").unwrap_or(0))
                .unwrap_or(0),
            stop_grace_seconds: u64::try_from(opt_int(def, "stop_grace_seconds").unwrap_or(0))
                .unwrap_or(0),
            overlap_policy: parse_stored::<OverlapPolicy>(&text_or(def, "overlap_policy"))?,
            max_parallel_executions: u32_from(opt_int(def, "max_parallel_executions").unwrap_or(0)),
        };

        let schedule = self.task_schedule(&task_id)?;
        let manifest_json = opt_text(reg, "manifest_json");
        let input_specs = manifest_inputs(manifest_json.as_deref());
        let last_manual_inputs = opt_text(def, "last_manual_inputs_json")
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
        let scheduled_inputs = self
            .db
            .read_json(
                "SELECT scheduled_inputs_json FROM schedules WHERE task_id = ?1 LIMIT 1",
                &[&task_id],
            )?
            .first()
            .and_then(|row| opt_text(row, "scheduled_inputs_json"))
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());

        let active_executions = self.active_cards_for_task(&task_id)?;
        let queued_one = self.queued_card(registration_id)?;
        let next_retry_at = active_executions
            .iter()
            .filter_map(|card| card.next_retry_at.clone())
            .min();
        let recent_result = self.recent_result_for_task(&task_id)?;

        let runnable = flag(reg, "trusted") && flag(reg, "available");
        let mut stats = TaskStats {
            active: active_executions.len() as u32,
            ..TaskStats::default()
        };
        for card in &active_executions {
            match card.status {
                ExecutionState::Stopping => stats.stopping += 1,
                ExecutionState::Starting | ExecutionState::Running => stats.running += 1,
                ExecutionState::WaitingRetry => stats.waiting_retry += 1,
                _ => {}
            }
        }
        if queued_one.is_some() {
            stats.queued = 1;
        }
        let terminal_attention = recent_result.as_ref().is_some_and(|result| {
            matches!(
                result.status,
                ExecutionState::Failed | ExecutionState::TimedOut | ExecutionState::Interrupted
            )
        });
        let summary_kind = task_summary_kind(runnable, &stats, terminal_attention);

        let mut allowed_actions = Vec::new();
        if runnable {
            allowed_actions.push(AllowedAction::allowed("run"));
        } else {
            allowed_actions.push(AllowedAction::denied(
                "run",
                "script is unavailable or not trusted",
            ));
        }
        if active_executions.is_empty() {
            allowed_actions.push(AllowedAction::denied("stopExecution", "no active execution"));
        } else {
            allowed_actions.push(AllowedAction::allowed("stopExecution"));
        }
        if active_executions.len() > 1 {
            allowed_actions.push(AllowedAction::allowed("stopAll"));
        } else {
            allowed_actions.push(AllowedAction::denied(
                "stopAll",
                "fewer than two active executions",
            ));
        }
        if queued_one.is_some() {
            allowed_actions.push(AllowedAction::allowed("cancelQueued"));
        } else {
            allowed_actions.push(AllowedAction::denied("cancelQueued", "no queued request"));
        }

        Ok(TaskDetail {
            revision: self.db.current_revision()?,
            registration_id: registration_id.to_string(),
            task_definition_id: task_id,
            kind: "task".to_string(),
            manifest_id: text_or(reg, "manifest_id"),
            name: opt_text(def, "display_name")
                .or_else(|| opt_text(reg, "name"))
                .unwrap_or_default(),
            version: opt_text(reg, "version"),
            package_path: text_or(reg, "path"),
            available: runnable,
            trusted: flag(reg, "trusted"),
            summary_kind,
            policy,
            input_specs,
            schedule,
            active_executions,
            queued_one,
            next_retry_at,
            recent_result,
            last_manual_inputs,
            scheduled_inputs,
            ai_policy: None,
            allowed_input_roots: Vec::new(),
            contributed_tabs: Vec::new(),
            contributed_actions: Vec::new(),
            allowed_actions,
        })
    }

    fn task_schedule(&self, task_id: &str) -> Result<TaskSchedule, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT id, spec_json, enabled, last_occurrence_utc, next_occurrence_utc
             FROM schedules WHERE task_id = ?1 LIMIT 1",
            &[&task_id],
        )?;
        let Some(row) = rows.first() else {
            return Ok(TaskSchedule::default());
        };
        let spec: ScheduleSpec = serde_json::from_str(&text_or(row, "spec_json"))
            .map_err(|error| ReadModelError::storage(format!("bad schedule spec: {error}")))?;
        Ok(TaskSchedule {
            schedule_id: opt_text(row, "id"),
            spec: Some(spec),
            enabled: flag(row, "enabled"),
            last_occurrence_utc: opt_text(row, "last_occurrence_utc"),
            next_occurrence_utc: opt_text(row, "next_occurrence_utc"),
        })
    }

    fn active_cards_for_task(&self, task_id: &str) -> Result<Vec<ExecutionCard>, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT e.id AS execution_id, e.request_id AS request_id,
                    t.registration_id AS registration_id, e.state AS state,
                    e.attempt_count AS attempt_count, e.started_at AS started_at,
                    e.finished_at AS finished_at, e.next_retry_at AS next_retry_at,
                    e.exit_code AS exit_code, e.failure_reason AS failure_reason,
                    r.trigger_type AS trigger_type, r.principal_type AS principal_type,
                    r.principal_id AS principal_id, r.inputs_digest AS inputs_summary,
                    (SELECT a.id FROM attempts a
                     WHERE a.execution_id = e.id
                     ORDER BY a.attempt_no DESC LIMIT 1) AS run_id
             FROM executions e
             JOIN task_definitions t ON t.id = e.task_id
             JOIN task_requests r ON r.id = e.request_id
             WHERE e.task_id = ?1 AND e.state IN ('starting', 'running', 'waiting_retry', 'stopping')
             ORDER BY COALESCE(e.started_at, e.created_at) ASC, e.id ASC",
            &[&task_id],
        )?;
        rows.iter().map(execution_card_from_row).collect()
    }

    fn queued_card(&self, registration_id: &str) -> Result<Option<QueuedRequestCard>, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT id, registration_id, created_at, trigger_type, principal_type,
                    principal_id, inputs_digest
             FROM task_requests
             WHERE registration_id = ?1 AND status = 'queued'
             LIMIT 1",
            &[&registration_id],
        )?;
        Ok(rows.first().map(|row| QueuedRequestCard {
            request_id: text_or(row, "id"),
            registration_id: text_or(row, "registration_id"),
            queued_at: text_or(row, "created_at"),
            trigger_type: text_or(row, "trigger_type"),
            principal_type: text_or(row, "principal_type"),
            principal_id: text_or(row, "principal_id"),
            inputs_summary: opt_text(row, "inputs_digest"),
        }))
    }

    fn recent_result_for_task(
        &self,
        task_id: &str,
    ) -> Result<Option<ExecutionResultDto>, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT id, request_id, state, attempt_count, started_at, finished_at,
                    exit_code, failure_reason, summary
             FROM executions
             WHERE task_id = ?1
               AND state IN ('succeeded', 'failed', 'timed_out', 'cancelled', 'interrupted')
             ORDER BY COALESCE(finished_at, updated_at) DESC, id DESC
             LIMIT 1",
            &[&task_id],
        )?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        Ok(Some(ExecutionResultDto {
            execution_id: text_or(row, "id"),
            request_id: text_or(row, "request_id"),
            status: parse_stored::<ExecutionState>(&text_or(row, "state"))?,
            attempt: u32_from(opt_int(row, "attempt_count").unwrap_or(0)),
            started_at: opt_text(row, "started_at"),
            finished_at: opt_text(row, "finished_at"),
            exit_code: opt_int(row, "exit_code"),
            failure_reason: parse_opt_failure(opt_text(row, "failure_reason"))?,
            summary: opt_text(row, "summary"),
        }))
    }

    // -- Execution detail ---------------------------------------------------

    pub fn execution_detail(&self, execution_id: &str) -> Result<ExecutionDetail, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT e.id AS execution_id, e.request_id AS request_id,
                    t.registration_id AS registration_id, t.display_name AS task_name,
                    e.state AS state, e.attempt_count AS attempt_count,
                    e.started_at AS started_at, e.finished_at AS finished_at,
                    e.next_retry_at AS next_retry_at, e.exit_code AS exit_code,
                    e.failure_reason AS failure_reason,
                    r.trigger_type AS trigger_type, r.principal_type AS principal_type,
                    r.principal_id AS principal_id, r.inputs_digest AS inputs_summary,
                    (SELECT a.id FROM attempts a
                     WHERE a.execution_id = e.id
                     ORDER BY a.attempt_no DESC LIMIT 1) AS run_id
             FROM executions e
             JOIN task_definitions t ON t.id = e.task_id
             JOIN task_requests r ON r.id = e.request_id
             WHERE e.id = ?1",
            &[&execution_id],
        )?;
        let Some(row) = rows.first() else {
            return Err(ReadModelError::not_found(format!(
                "execution `{execution_id}` was not found"
            )));
        };
        let execution = execution_card_from_row(row)?;
        let task_name = text_or(row, "task_name");
        let registration_id = text_or(row, "registration_id");

        let attempt_rows = self.db.read_json(
            "SELECT id, attempt_no, state, exit_code, failure_reason, started_at,
                    finished_at, log_path, summary, results_truncated
             FROM attempts WHERE execution_id = ?1
             ORDER BY attempt_no ASC, id ASC",
            &[&execution_id],
        )?;
        let mut attempts = Vec::with_capacity(attempt_rows.len());
        for attempt in &attempt_rows {
            let id = text_or(attempt, "id");
            let log_available = opt_text(attempt, "log_path")
                .is_some_and(|path| !path.is_empty() && Path::new(&path).exists());
            attempts.push(AttemptDto {
                run_id: id.clone(),
                attempt_id: id,
                attempt_no: u32_from(opt_int(attempt, "attempt_no").unwrap_or(0)),
                state: parse_stored::<AttemptState>(&text_or(attempt, "state"))?,
                exit_code: opt_int(attempt, "exit_code"),
                failure_reason: parse_opt_failure(opt_text(attempt, "failure_reason"))?,
                started_at: opt_text(attempt, "started_at"),
                finished_at: opt_text(attempt, "finished_at"),
                log_available,
                summary: opt_text(attempt, "summary"),
                results_truncated: flag(attempt, "results_truncated"),
            });
        }

        let artifact_rows = self.db.read_json(
            "SELECT id, run_id, kind, path, label, description, available, truncated, created_at
             FROM artifacts WHERE execution_id = ?1
             ORDER BY created_at ASC, id ASC",
            &[&execution_id],
        )?;
        let mut artifacts = Vec::with_capacity(artifact_rows.len());
        for artifact in &artifact_rows {
            artifacts.push(ArtifactDto {
                id: text_or(artifact, "id"),
                run_id: opt_text(artifact, "run_id"),
                kind: text_or(artifact, "kind"),
                path: text_or(artifact, "path"),
                label: opt_text(artifact, "label"),
                description: opt_text(artifact, "description"),
                available: flag(artifact, "available"),
                truncated: flag(artifact, "truncated"),
                created_at: text_or(artifact, "created_at"),
            });
        }

        let event_rows = self.db.read_json(
            "SELECT id, seq, event_type, payload_json, created_at
             FROM structured_events WHERE execution_id = ?1
             ORDER BY seq ASC, id ASC",
            &[&execution_id],
        )?;
        let mut structured_events = Vec::with_capacity(event_rows.len());
        for event in &event_rows {
            let payload = opt_text(event, "payload_json")
                .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
                .unwrap_or(Value::Null);
            structured_events.push(StructuredEventDto {
                id: opt_int(event, "id").unwrap_or(0),
                seq: opt_int(event, "seq").unwrap_or(0),
                event_type: text_or(event, "event_type"),
                payload,
                created_at: text_or(event, "created_at"),
            });
        }

        Ok(ExecutionDetail {
            revision: self.db.current_revision()?,
            execution,
            task_name,
            registration_id,
            attempts,
            artifacts,
            structured_events,
            ui_blocks: Vec::new(),
            protocol_warnings: Vec::new(),
        })
    }

    // -- Service detail -----------------------------------------------------

    pub fn service_detail(&self, registration_id: &str) -> Result<ServiceDetail, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT id, path, manifest_id, name, version, kind, trusted, auto_start,
                    available, removed_at
             FROM registered_scripts WHERE id = ?1",
            &[&registration_id],
        )?;
        let Some(reg) = rows.first() else {
            return Err(ReadModelError::not_found(format!(
                "registration `{registration_id}` was not found"
            )));
        };
        if text_or(reg, "kind") != "service" || opt_text(reg, "removed_at").is_some() {
            return Err(ReadModelError::not_found(format!(
                "service registration `{registration_id}` was not found"
            )));
        }
        let def_rows = self.db.read_json(
            "SELECT id, display_name, ready_timeout_seconds, max_restarts,
                    restart_backoff_seconds_json, auto_restart_enabled,
                    stable_reset_seconds, stop_grace_seconds
             FROM service_definitions WHERE registration_id = ?1 LIMIT 1",
            &[&registration_id],
        )?;
        let Some(def) = def_rows.first() else {
            return Err(ReadModelError::not_found(format!(
                "service definition for `{registration_id}` was not found"
            )));
        };
        let service_id = text_or(def, "id");
        let max_restarts = u32_from(opt_int(def, "max_restarts").unwrap_or(0));
        let backoff: Vec<u64> =
            serde_json::from_str(&text_or(def, "restart_backoff_seconds_json")).map_err(
                |error| ReadModelError::storage(format!("bad restartBackoffSeconds JSON: {error}")),
            )?;
        let policy = ServicePolicyDto {
            auto_start: flag(reg, "auto_start"),
            ready_timeout_seconds: u64::try_from(opt_int(def, "ready_timeout_seconds").unwrap_or(0))
                .unwrap_or(0),
            max_restarts,
            restart_backoff_seconds: backoff,
            auto_restart_enabled: flag(def, "auto_restart_enabled"),
            stable_reset_seconds: u64::try_from(opt_int(def, "stable_reset_seconds").unwrap_or(0))
                .unwrap_or(0),
            stop_grace_seconds: u64::try_from(opt_int(def, "stop_grace_seconds").unwrap_or(0))
                .unwrap_or(0),
        };

        let recent_sessions = self.service_sessions_for(&service_id, 20)?;
        let recovery_chain = self.latest_recovery_chain(&service_id)?;
        let current_session = recent_sessions
            .iter()
            .find(|session| session.state != ServiceState::Stopped)
            .cloned();
        let last_session = recent_sessions
            .iter()
            .find(|session| {
                current_session
                    .as_ref()
                    .is_none_or(|current| current.session_id != session.session_id)
            })
            .cloned();
        let state = effective_service_state(current_session.as_ref(), recovery_chain.as_ref());
        let runnable = flag(reg, "trusted") && flag(reg, "available");
        let summary_kind = service_summary_kind(
            runnable,
            current_session.as_ref().map(|session| session.state),
            recovery_chain.as_ref().map(|chain| chain.state.as_str()),
        );
        let (ready_url, ready_message, ready_links) = match &current_session {
            Some(session) if session.state == ServiceState::Ready => (
                session.ready_url.clone(),
                session.ready_message.clone(),
                session.ready_links.clone(),
            ),
            _ => (None, None, Vec::new()),
        };
        let restart_attempt = recovery_chain
            .as_ref()
            .map(|chain| chain.restart_attempt)
            .unwrap_or(0);
        let restart_budget_used = recovery_chain
            .as_ref()
            .map(|chain| chain.restart_budget_used)
            .unwrap_or(0);
        let remaining_restarts = max_restarts.saturating_sub(restart_budget_used);
        let next_restart_at = recovery_chain
            .as_ref()
            .and_then(|chain| chain.next_restart_at.clone());

        let mut allowed_actions = Vec::new();
        if !runnable {
            for action in ["start", "stop", "restart"] {
                allowed_actions.push(AllowedAction::denied(
                    action,
                    "service is unavailable or not trusted",
                ));
            }
        } else {
            let running_like = state.is_running_like();
            let can_stop = running_like || state == ServiceState::WaitingRestart;
            allowed_actions.push(if can_stop {
                AllowedAction::allowed("stop")
            } else {
                AllowedAction::denied("stop", "service is not running")
            });
            let can_start = matches!(
                state,
                ServiceState::Stopped
                    | ServiceState::StartFailed
                    | ServiceState::Crashed
                    | ServiceState::RestartFailed
            );
            allowed_actions.push(if can_start {
                AllowedAction::allowed("start")
            } else if state == ServiceState::WaitingRestart {
                AllowedAction::denied("start", "service is waiting to restart; stop or restart it")
            } else {
                AllowedAction::denied("start", "service is already running")
            });
            // A stopping service may already hold a pending restart request.
            let can_restart = state != ServiceState::Stopping;
            allowed_actions.push(if can_restart {
                AllowedAction::allowed("restart")
            } else {
                AllowedAction::denied("restart", "service is stopping; wait for it to settle")
            });
        }

        Ok(ServiceDetail {
            revision: self.db.current_revision()?,
            registration_id: registration_id.to_string(),
            service_definition_id: service_id,
            kind: "service".to_string(),
            manifest_id: text_or(reg, "manifest_id"),
            name: opt_text(def, "display_name")
                .or_else(|| opt_text(reg, "name"))
                .unwrap_or_default(),
            version: opt_text(reg, "version"),
            package_path: text_or(reg, "path"),
            available: runnable,
            trusted: flag(reg, "trusted"),
            summary_kind,
            state,
            policy,
            current_session,
            last_session,
            recent_sessions,
            recovery_chain,
            restart_attempt,
            restart_budget_used,
            remaining_restarts,
            next_restart_at,
            ready_url,
            ready_message,
            ready_links,
            ai_policy: None,
            contributed_tabs: Vec::new(),
            contributed_actions: Vec::new(),
            allowed_actions,
        })
    }

    pub(super) fn service_sessions_for(
        &self,
        service_id: &str,
        limit: usize,
    ) -> Result<Vec<ServiceSessionDto>, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT id, recovery_chain_id, trigger_type, caller_id, state, pid,
                    started_at, ready_at, finished_at, exit_code, ready_addresses_json,
                    summary
             FROM service_sessions
             WHERE service_id = ?1
             ORDER BY COALESCE(started_at, created_at) DESC, rowid DESC
             LIMIT ?2",
            &[&service_id, &(limit as i64)],
        )?;
        let mut sessions = Vec::with_capacity(rows.len());
        for row in &rows {
            let (ready_url, ready_message, ready_links) =
                parse_ready(opt_text(row, "ready_addresses_json").as_deref())
                    .unwrap_or((None, None, Vec::new()));
            sessions.push(ServiceSessionDto {
                session_id: text_or(row, "id"),
                state: parse_stored::<ServiceState>(&text_or(row, "state"))?,
                trigger_type: text_or(row, "trigger_type"),
                caller_id: opt_text(row, "caller_id"),
                pid: opt_int(row, "pid"),
                started_at: opt_text(row, "started_at"),
                ready_at: opt_text(row, "ready_at"),
                finished_at: opt_text(row, "finished_at"),
                exit_code: opt_int(row, "exit_code"),
                summary: opt_text(row, "summary"),
                recovery_chain_id: opt_text(row, "recovery_chain_id"),
                ready_url,
                ready_message,
                ready_links,
            });
        }
        Ok(sessions)
    }

    pub(super) fn latest_recovery_chain(
        &self,
        service_id: &str,
    ) -> Result<Option<RecoveryChainDto>, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT id, state, restart_attempt, restart_budget_used, next_restart_at,
                    created_at, updated_at
             FROM recovery_chains
             WHERE service_id = ?1
             ORDER BY created_at DESC, rowid DESC
             LIMIT 1",
            &[&service_id],
        )?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        let state = text_or(row, "state");
        if !matches!(
            state.as_str(),
            "active" | "waiting_restart" | "restart_failed" | "cancelled"
        ) {
            return Err(ReadModelError::storage(format!(
                "invalid stored recovery chain state `{state}`"
            )));
        }
        Ok(Some(RecoveryChainDto {
            chain_id: text_or(row, "id"),
            state,
            restart_attempt: u32_from(opt_int(row, "restart_attempt").unwrap_or(0)),
            restart_budget_used: u32_from(opt_int(row, "restart_budget_used").unwrap_or(0)),
            next_restart_at: opt_text(row, "next_restart_at"),
            created_at: text_or(row, "created_at"),
            updated_at: text_or(row, "updated_at"),
        }))
    }
}

fn manifest_inputs(manifest_json: Option<&str>) -> Vec<Value> {
    manifest_json
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|manifest| manifest.get("inputs").and_then(Value::as_array).cloned())
        .unwrap_or_default()
}
