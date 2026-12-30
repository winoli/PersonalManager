//! Small DTOs, row helpers and mapping helpers shared across read model
//! subdomains.

use crate::application::plugins::{EnabledSlots, PluginSlotKind};
use crate::domain::service_state::ServiceState;
use crate::domain::types::{ExecutionState, FailureReason, OverlapPolicy};
use crate::infrastructure::db::{DbError, ReadRow};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::dashboard::ExecutionCard;
use super::ReadModelError;
use super::detail::{RecoveryChainDto, ServiceSessionDto};

// ---------------------------------------------------------------------------
// Shared small DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AllowedAction {
    pub action: String,
    pub allowed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl AllowedAction {
    pub fn allowed(action: impl Into<String>) -> Self {
        Self {
            action: action.into(),
            allowed: true,
            reason: None,
        }
    }

    pub fn denied(action: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            action: action.into(),
            allowed: false,
            reason: Some(reason.into()),
        }
    }
}

/// Backend-computed main status dot (doc/04 §3.4): the first matching
/// condition wins, in the order `unavailable → stopping → running → waiting
/// → attention → idle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum SummaryKind {
    Unavailable,
    Stopping,
    Running,
    Waiting,
    Attention,
    Idle,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ReadyLinkDto {
    pub label: String,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, specta::Type)]
#[serde(rename_all = "camelCase")]
struct ReadyDetailsRaw {
    #[serde(default)]
    url: String,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    links: Vec<ReadyLinkDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct TaskPolicyDto {
    pub timeout_seconds: Option<u64>,
    pub max_retries: u32,
    pub retry_interval_seconds: u64,
    pub stop_grace_seconds: u64,
    pub overlap_policy: OverlapPolicy,
    pub max_parallel_executions: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ServicePolicyDto {
    pub auto_start: bool,
    pub ready_timeout_seconds: u64,
    pub max_restarts: u32,
    pub restart_backoff_seconds: Vec<u64>,
    pub auto_restart_enabled: bool,
    pub stable_reset_seconds: u64,
    pub stop_grace_seconds: u64,
}

// ---------------------------------------------------------------------------
// Row helpers
// ---------------------------------------------------------------------------

pub(super) fn opt_text(row: &ReadRow, key: &str) -> Option<String> {
    row.get(key).and_then(Value::as_str).map(str::to_owned)
}

pub(super) fn text_or(row: &ReadRow, key: &str) -> String {
    opt_text(row, key).unwrap_or_default()
}

pub(super) fn opt_int(row: &ReadRow, key: &str) -> Option<i64> {
    row.get(key).and_then(Value::as_i64)
}

pub(super) fn flag(row: &ReadRow, key: &str) -> bool {
    opt_int(row, key).unwrap_or(0) != 0
}

pub(super) fn parse_stored<T: serde::de::DeserializeOwned>(raw: &str) -> Result<T, ReadModelError> {
    serde_json::from_value(Value::String(raw.to_string()))
        .map_err(|error| ReadModelError::storage(format!("invalid stored enum value `{raw}`: {error}")))
}

pub(super) fn parse_opt_failure(raw: Option<String>) -> Result<Option<FailureReason>, ReadModelError> {
    match raw {
        Some(value) => Ok(Some(parse_stored(&value)?)),
        None => Ok(None),
    }
}

pub(super) fn u32_from(value: i64) -> u32 {
    u32::try_from(value.max(0)).unwrap_or(u32::MAX)
}

pub(super) fn parse_ready(raw: Option<&str>) -> Option<(Option<String>, Option<String>, Vec<ReadyLinkDto>)> {
    let raw = raw?;
    let details: ReadyDetailsRaw = serde_json::from_str(raw).ok()?;
    let url = Some(details.url).filter(|url| !url.is_empty());
    if url.is_none() && details.links.is_empty() {
        return None;
    }
    Some((url, details.message, details.links))
}

pub(super) fn upsert_setting_tx(
    tx: &rusqlite::Transaction<'_>,
    key: &str,
    value_json: &str,
) -> Result<(), DbError> {
    tx.execute(
        "INSERT INTO settings (key, value_json) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
        params![key, value_json],
    )?;
    Ok(())
}

pub(super) fn slot_enabled(enabled: &Option<EnabledSlots>, kind: PluginSlotKind, slot_id: &str) -> bool {
    match enabled {
        Some(slots) => slots.is_enabled(kind, slot_id),
        // Legacy rows without an enabled_slots_json snapshot follow the
        // declared contribution list (same fallback as package_detail).
        None => true,
    }
}

pub(super) fn execution_card_from_row(row: &ReadRow) -> Result<ExecutionCard, ReadModelError> {
    Ok(ExecutionCard {
        execution_id: text_or(row, "execution_id"),
        request_id: text_or(row, "request_id"),
        registration_id: text_or(row, "registration_id"),
        status: parse_stored::<ExecutionState>(&text_or(row, "state"))?,
        attempt: u32_from(opt_int(row, "attempt_count").unwrap_or(0)),
        run_id: opt_text(row, "run_id"),
        trigger_type: opt_text(row, "trigger_type"),
        principal_type: opt_text(row, "principal_type"),
        principal_id: opt_text(row, "principal_id"),
        started_at: opt_text(row, "started_at"),
        finished_at: opt_text(row, "finished_at"),
        next_retry_at: opt_text(row, "next_retry_at"),
        exit_code: opt_int(row, "exit_code"),
        failure_reason: parse_opt_failure(opt_text(row, "failure_reason"))?,
        inputs_summary: opt_text(row, "inputs_summary"),
        stage: None,
        progress: None,
    })
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct TaskStats {
    pub(super) stopping: u32,
    pub(super) running: u32,
    pub(super) waiting_retry: u32,
    pub(super) active: u32,
    pub(super) queued: u32,
}

pub(super) fn task_summary_kind(available: bool, stats: &TaskStats, terminal_attention: bool) -> SummaryKind {
    if !available {
        SummaryKind::Unavailable
    } else if stats.stopping > 0 {
        SummaryKind::Stopping
    } else if stats.running > 0 {
        SummaryKind::Running
    } else if stats.waiting_retry > 0 || stats.queued > 0 {
        SummaryKind::Waiting
    } else if terminal_attention {
        SummaryKind::Attention
    } else {
        SummaryKind::Idle
    }
}

pub(super) fn service_summary_kind(
    available: bool,
    session_state: Option<ServiceState>,
    chain_state: Option<&str>,
) -> SummaryKind {
    if !available {
        return SummaryKind::Unavailable;
    }
    match session_state {
        Some(ServiceState::Stopping) => SummaryKind::Stopping,
        Some(ServiceState::Ready) => SummaryKind::Running,
        Some(ServiceState::Starting) | Some(ServiceState::RunningNotReady) => {
            SummaryKind::Waiting
        }
        Some(ServiceState::Crashed)
        | Some(ServiceState::StartFailed)
        | Some(ServiceState::RestartFailed)
        | Some(ServiceState::WaitingRestart) => SummaryKind::Attention,
        Some(ServiceState::Stopped) | None => {
            if chain_state == Some("waiting_restart") {
                SummaryKind::Attention
            } else {
                SummaryKind::Idle
            }
        }
    }
}

pub(super) fn effective_service_state(
    current_session: Option<&ServiceSessionDto>,
    chain: Option<&RecoveryChainDto>,
) -> ServiceState {
    match current_session {
        Some(session) => session.state,
        None => {
            if chain.is_some_and(|chain| chain.state == "waiting_restart") {
                ServiceState::WaitingRestart
            } else {
                ServiceState::Stopped
            }
        }
    }
}
