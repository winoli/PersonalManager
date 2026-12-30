//! Dashboard read model: overview summary, active executions, dashboard
//! services, upcoming schedules and plugin dashboard widgets.

use crate::application::plugins::{
    ContributionSlotView, ContributionsView, EnabledSlots, PluginSlotKind,
};
use crate::application::task_service::{ProgressInfo, StageInfo};
use crate::domain::schedule::ScheduleSpec;
use crate::domain::service_state::ServiceState;
use crate::domain::types::{ExecutionState, FailureReason};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::activity::ActivityItem;
use super::shared::{
    effective_service_state, execution_card_from_row, flag, opt_int, opt_text,
    service_summary_kind, slot_enabled, text_or, u32_from, ReadyLinkDto, SummaryKind,
};
use super::{ReadModelError, ReadModels};

// ---------------------------------------------------------------------------
// Dashboard
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionCard {
    pub execution_id: String,
    pub request_id: String,
    pub registration_id: String,
    pub status: ExecutionState,
    pub attempt: u32,
    pub run_id: Option<String>,
    pub trigger_type: Option<String>,
    pub principal_type: Option<String>,
    pub principal_id: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub next_retry_at: Option<String>,
    pub exit_code: Option<i64>,
    pub failure_reason: Option<FailureReason>,
    /// Redacted request digest: key names only, never raw input values.
    pub inputs_summary: Option<String>,
    pub stage: Option<StageInfo>,
    pub progress: Option<ProgressInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct TaskSchedule {
    pub schedule_id: Option<String>,
    pub spec: Option<ScheduleSpec>,
    pub enabled: bool,
    pub last_occurrence_utc: Option<String>,
    pub next_occurrence_utc: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleSummary {
    pub schedule_id: String,
    pub registration_id: String,
    pub task_name: String,
    pub spec: ScheduleSpec,
    pub enabled: bool,
    pub next_occurrence_utc: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DashboardService {
    pub registration_id: String,
    pub name: String,
    pub summary_kind: SummaryKind,
    pub state: ServiceState,
    pub session_id: Option<String>,
    pub pid: Option<i64>,
    pub started_at: Option<String>,
    pub ready_url: Option<String>,
    pub ready_links: Vec<ReadyLinkDto>,
    pub restart_attempt: u32,
    pub restart_budget_used: u32,
    pub remaining_restarts: u32,
    pub next_restart_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DashboardSummary {
    pub active_task_count: u32,
    pub active_execution_count: u32,
    pub ready_service_count: u32,
    pub attention_count: u32,
    pub next_scheduled_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DashboardSnapshot {
    pub revision: i64,
    pub summary: DashboardSummary,
    pub active_executions: Vec<ExecutionCard>,
    pub services: Vec<DashboardService>,
    pub next_scheduled: Vec<ScheduleSummary>,
    pub recent_activity: Vec<ActivityItem>,
    /// Plugin overview widgets: no plugin contribution storage yet.
    pub dashboard_widgets: Vec<Value>,
}

impl ReadModels {
    fn dashboard_widgets(&self) -> Result<Vec<Value>, ReadModelError> {
        let mut widgets = Vec::new();
        for row in self.plugin_contribution_rows()? {
            if !flag(&row, "trusted") || !flag(&row, "available") {
                continue;
            }
            let registration_id = text_or(&row, "id");
            let manifest_id = text_or(&row, "manifest_id");
            let plugin_name = text_or(&row, "name");
            let Some(contributions) = opt_text(&row, "contributions_json")
                .and_then(|raw| serde_json::from_str::<ContributionsView>(&raw).ok())
            else {
                continue;
            };
            let enabled = opt_text(&row, "enabled_slots_json")
                .and_then(|raw| serde_json::from_str::<EnabledSlots>(&raw).ok());
            let declared: Vec<&ContributionSlotView> =
                contributions.dashboard_widgets.iter().collect();
            let declared_ids: Vec<String> = declared.iter().map(|slot| slot.id.clone()).collect();
            let mut ordered_ids = opt_text(&row, "widget_order_json")
                .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
                .unwrap_or_default();
            ordered_ids.retain(|id| declared_ids.iter().any(|declared| declared == id));
            for id in &declared_ids {
                if !ordered_ids.contains(id) {
                    ordered_ids.push(id.clone());
                }
            }
            for id in ordered_ids {
                let Some(slot) = declared.iter().find(|slot| slot.id == id) else {
                    continue;
                };
                if !slot_enabled(&enabled, PluginSlotKind::DashboardWidgets, &slot.id) {
                    continue;
                }
                widgets.push(serde_json::json!({
                    "registrationId": registration_id,
                    "manifestId": manifest_id,
                    "pluginName": plugin_name,
                    "slotId": slot.id,
                    "title": slot.title.clone().or_else(|| slot.label.clone()).unwrap_or_else(|| slot.id.clone()),
                    "size": slot.size,
                    "renderer": slot.renderer,
                    "source": slot.source,
                    "entry": slot.entry,
                    "actionId": slot.action_id,
                    "refreshSeconds": slot.refresh_seconds,
                    "available": true,
                }));
            }
        }
        Ok(widgets)
    }

    // -- Dashboard ----------------------------------------------------------

    pub fn dashboard(&self) -> Result<DashboardSnapshot, ReadModelError> {
        let items = self.navigation_items()?;
        let active_executions = self.active_execution_cards()?;
        let services = self.dashboard_services()?;
        let next_scheduled = self.upcoming_schedules(10)?;
        let recent_activity = self.recent_activities(10, true)?;
        let dashboard_widgets = self.dashboard_widgets()?;
        let revision = self.db.current_revision()?;

        let mut active_tasks = std::collections::HashSet::new();
        for execution in &active_executions {
            active_tasks.insert(execution.registration_id.clone());
        }
        let ready_service_count = services
            .iter()
            .filter(|service| service.summary_kind == SummaryKind::Running)
            .count() as u32;
        let attention_count = items
            .iter()
            .filter(|item| item.attention)
            .count() as u32;
        let next_scheduled_at = next_scheduled
            .first()
            .and_then(|schedule| schedule.next_occurrence_utc.clone());

        Ok(DashboardSnapshot {
            revision,
            summary: DashboardSummary {
                active_task_count: active_tasks.len() as u32,
                active_execution_count: active_executions.len() as u32,
                ready_service_count,
                attention_count,
                next_scheduled_at,
            },
            active_executions,
            services,
            next_scheduled,
            recent_activity,
            dashboard_widgets,
        })
    }

    fn active_execution_cards(&self) -> Result<Vec<ExecutionCard>, ReadModelError> {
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
             WHERE e.state IN ('starting', 'running', 'waiting_retry', 'stopping')
             ORDER BY COALESCE(e.started_at, e.created_at) ASC, e.id ASC",
            &[],
        )?;
        rows.iter().map(execution_card_from_row).collect()
    }

    fn dashboard_services(&self) -> Result<Vec<DashboardService>, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT r.id AS registration_id, r.trusted AS trusted, r.available AS available,
                    r.auto_start AS auto_start, s.id AS service_id,
                    s.display_name AS display_name, s.max_restarts AS max_restarts
             FROM registered_scripts r
             JOIN service_definitions s ON s.registration_id = r.id
             WHERE r.removed_at IS NULL AND r.kind = 'service'
             ORDER BY s.display_name COLLATE NOCASE, r.id",
            &[],
        )?;
        let mut services = Vec::with_capacity(rows.len());
        for row in &rows {
            let registration_id = text_or(row, "registration_id");
            let service_id = text_or(row, "service_id");
            let max_restarts = u32_from(opt_int(row, "max_restarts").unwrap_or(0));
            let runnable = flag(row, "trusted") && flag(row, "available");
            let sessions = self.service_sessions_for(&service_id, 1)?;
            let current = sessions.into_iter().next();
            let chain = self.latest_recovery_chain(&service_id)?;
            let state = effective_service_state(current.as_ref(), chain.as_ref());
            let summary_kind = service_summary_kind(
                runnable,
                current.as_ref().map(|session| session.state),
                chain.as_ref().map(|chain| chain.state.as_str()),
            );
            let ready_url = current
                .as_ref()
                .filter(|session| session.state == ServiceState::Ready)
                .and_then(|session| session.ready_url.clone());
            let ready_links = current
                .as_ref()
                .filter(|session| session.state == ServiceState::Ready)
                .map(|session| session.ready_links.clone())
                .unwrap_or_default();
            let budget_used = chain
                .as_ref()
                .map(|chain| chain.restart_budget_used)
                .unwrap_or(0);
            services.push(DashboardService {
                registration_id,
                name: text_or(row, "display_name"),
                summary_kind,
                state,
                session_id: current.as_ref().map(|session| session.session_id.clone()),
                pid: current.as_ref().and_then(|session| session.pid),
                started_at: current.as_ref().and_then(|session| session.started_at.clone()),
                ready_url,
                ready_links,
                restart_attempt: chain.as_ref().map(|chain| chain.restart_attempt).unwrap_or(0),
                restart_budget_used: budget_used,
                remaining_restarts: max_restarts.saturating_sub(budget_used),
                next_restart_at: chain.as_ref().and_then(|chain| chain.next_restart_at.clone()),
            });
        }
        Ok(services)
    }

    fn upcoming_schedules(&self, limit: usize) -> Result<Vec<ScheduleSummary>, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT sc.id AS schedule_id, sc.spec_json AS spec_json, sc.enabled AS enabled,
                    sc.next_occurrence_utc AS next_occurrence_utc,
                    t.registration_id AS registration_id, t.display_name AS task_name
             FROM schedules sc
             JOIN task_definitions t ON t.id = sc.task_id
             JOIN registered_scripts r ON r.id = t.registration_id
             WHERE r.removed_at IS NULL AND sc.enabled = 1
               AND sc.next_occurrence_utc IS NOT NULL
             ORDER BY sc.next_occurrence_utc ASC, sc.id ASC
             LIMIT ?1",
            &[&(limit as i64)],
        )?;
        let mut schedules = Vec::with_capacity(rows.len());
        for row in &rows {
            let spec: ScheduleSpec = serde_json::from_str(&text_or(row, "spec_json"))
                .map_err(|error| ReadModelError::storage(format!("bad schedule spec: {error}")))?;
            schedules.push(ScheduleSummary {
                schedule_id: text_or(row, "schedule_id"),
                registration_id: text_or(row, "registration_id"),
                task_name: text_or(row, "task_name"),
                spec,
                enabled: flag(row, "enabled"),
                next_occurrence_utc: opt_text(row, "next_occurrence_utc"),
            });
        }
        Ok(schedules)
    }
}
