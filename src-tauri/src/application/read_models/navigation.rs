//! Shell navigation read models: navigation items and plugin sidebar pages.

use crate::application::plugins::{ContributionsView, EnabledSlots, PluginSlotKind};
use crate::domain::service_state::ServiceState;
use crate::domain::types::ExecutionState;
use crate::infrastructure::db::ReadRow;
use serde::{Deserialize, Serialize};
use std::collections::hash_map::Entry;
use std::collections::HashMap;

use super::shared::{
    flag, opt_int, opt_text, parse_stored, service_summary_kind, slot_enabled, task_summary_kind,
    text_or, u32_from, SummaryKind, TaskStats,
};
use super::{ReadModelError, ReadModels};

// ---------------------------------------------------------------------------
// Shell navigation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct NavigationItem {
    pub id: String,
    pub kind: String,
    pub manifest_id: String,
    pub name: String,
    pub available: bool,
    pub summary_kind: SummaryKind,
    /// Active executions (tasks) or 1 for a running-like service session.
    pub active_count: u32,
    pub queued: bool,
    pub attention: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PluginSidebarEntry {
    pub registration_id: String,
    pub view_id: String,
    pub title: String,
    pub icon: Option<String>,
    pub order: Option<i64>,
    pub available: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum GatewayNavStatus {
    Ready,
    Idle,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct GatewayNavSummary {
    pub status: GatewayNavStatus,
    pub active_alerts: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ShellNavigationSnapshot {
    pub revision: i64,
    pub items: Vec<NavigationItem>,
    pub plugin_sidebar_entries: Vec<PluginSidebarEntry>,
    pub gateway_nav: GatewayNavSummary,
    pub unread_notification_count: u32,
    pub latest_notification_id: Option<i64>,
}

impl ReadModels {
    // -- Shell navigation ---------------------------------------------------

    pub fn shell_navigation(&self) -> Result<ShellNavigationSnapshot, ReadModelError> {
        // Local gateway listener state is projected by the Tauri layer through
        // `shell_navigation_with_gateway`; the pure read model keeps an honest
        // idle placeholder when no runtime listener is available.
        self.shell_navigation_with_gateway(GatewayNavSummary {
            status: GatewayNavStatus::Idle,
            active_alerts: 0,
        })
    }

    pub fn shell_navigation_with_gateway(
        &self,
        gateway_nav: GatewayNavSummary,
    ) -> Result<ShellNavigationSnapshot, ReadModelError> {
        let items = self.navigation_items()?;
        let plugin_sidebar_entries = self.plugin_sidebar_entries()?;
        let (unread, latest) = self.notification_stats()?;
        let revision = self.db.current_revision()?;
        Ok(ShellNavigationSnapshot {
            revision,
            items,
            plugin_sidebar_entries,
            gateway_nav,
            unread_notification_count: u32_from(unread),
            latest_notification_id: latest,
        })
    }

    pub(super) fn plugin_contribution_rows(&self) -> Result<Vec<ReadRow>, ReadModelError> {
        Ok(self.db.read_json(
            "SELECT id, manifest_id, name, trusted, available, contributions_json,
                    enabled_slots_json, widget_order_json
             FROM registered_scripts
             WHERE removed_at IS NULL AND contributions_json IS NOT NULL
             ORDER BY name COLLATE NOCASE, id",
            &[],
        )?)
    }

    fn plugin_sidebar_entries(&self) -> Result<Vec<PluginSidebarEntry>, ReadModelError> {
        let mut entries: Vec<(i64, String, String, usize, PluginSidebarEntry)> = Vec::new();
        for row in self.plugin_contribution_rows()? {
            let registration_id = text_or(&row, "id");
            let name = text_or(&row, "name");
            let trusted = flag(&row, "trusted");
            let available = flag(&row, "available");
            let Some(contributions) = opt_text(&row, "contributions_json")
                .and_then(|raw| serde_json::from_str::<ContributionsView>(&raw).ok())
            else {
                continue;
            };
            let enabled = opt_text(&row, "enabled_slots_json")
                .and_then(|raw| serde_json::from_str::<EnabledSlots>(&raw).ok());
            for (index, slot) in contributions.sidebar_pages.iter().enumerate() {
                if !slot_enabled(&enabled, PluginSlotKind::SidebarPages, &slot.id) {
                    continue;
                }
                let title = slot
                    .title
                    .clone()
                    .or_else(|| slot.label.clone())
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or_else(|| slot.id.clone());
                let order = slot.order.map(i64::from);
                entries.push((
                    order.unwrap_or(0),
                    name.to_lowercase(),
                    registration_id.clone(),
                    index,
                    PluginSidebarEntry {
                        registration_id: registration_id.clone(),
                        view_id: slot.id.clone(),
                        title,
                        icon: slot.icon.clone(),
                        order,
                        available: trusted && available,
                    },
                ));
            }
        }
        entries.sort_by(|left, right| {
            (left.0, &left.1, &left.2, left.3).cmp(&(right.0, &right.1, &right.2, right.3))
        });
        Ok(entries.into_iter().map(|(_, _, _, _, entry)| entry).collect())
    }

    pub(super) fn navigation_items(&self) -> Result<Vec<NavigationItem>, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT r.id AS id, r.manifest_id AS manifest_id, r.kind AS kind,
                    r.name AS name, r.trusted AS trusted, r.available AS available,
                    t.id AS task_definition_id, t.display_name AS task_name,
                    s.id AS service_definition_id, s.display_name AS service_name
             FROM registered_scripts r
             LEFT JOIN task_definitions t ON t.registration_id = r.id
             LEFT JOIN service_definitions s ON s.registration_id = r.id
             WHERE r.removed_at IS NULL AND r.kind IN ('task', 'service', 'plugin')
             ORDER BY COALESCE(t.display_name, s.display_name, r.name) COLLATE NOCASE, r.id",
            &[],
        )?;

        let mut task_stats: HashMap<String, TaskStats> = HashMap::new();
        for row in self.db.read_json(
            "SELECT t.registration_id AS registration_id, e.state AS state, COUNT(*) AS n
             FROM executions e JOIN task_definitions t ON t.id = e.task_id
             WHERE e.state IN ('starting', 'running', 'waiting_retry', 'stopping')
             GROUP BY t.registration_id, e.state",
            &[],
        )? {
            let Some(reg) = opt_text(&row, "registration_id") else {
                continue;
            };
            let count = opt_int(&row, "n").unwrap_or(0).max(0) as u32;
            let stats = task_stats.entry(reg).or_default();
            match text_or(&row, "state").as_str() {
                "starting" | "running" => {
                    stats.running += count;
                    stats.active += count;
                }
                "waiting_retry" => {
                    stats.waiting_retry += count;
                    stats.active += count;
                }
                "stopping" => {
                    stats.stopping += count;
                    stats.active += count;
                }
                _ => {}
            }
        }
        for row in self.db.read_json(
            "SELECT registration_id AS registration_id, COUNT(*) AS n
             FROM task_requests WHERE status = 'queued' GROUP BY registration_id",
            &[],
        )? {
            if let Some(reg) = opt_text(&row, "registration_id") {
                task_stats.entry(reg).or_default().queued =
                    opt_int(&row, "n").unwrap_or(0).max(0) as u32;
            }
        }
        // Latest terminal execution per registration decides `attention`.
        let mut latest_terminal: HashMap<String, ExecutionState> = HashMap::new();
        for row in self.db.read_json(
            "SELECT t.registration_id AS registration_id, e.state AS state
             FROM executions e JOIN task_definitions t ON t.id = e.task_id
             WHERE e.state IN ('succeeded', 'failed', 'timed_out', 'cancelled', 'interrupted')
             ORDER BY COALESCE(e.finished_at, e.updated_at) DESC, e.id DESC",
            &[],
        )? {
            if let Some(reg) = opt_text(&row, "registration_id") {
                if let Entry::Vacant(entry) = latest_terminal.entry(reg) {
                    if let Ok(state) = parse_stored::<ExecutionState>(&text_or(&row, "state")) {
                        entry.insert(state);
                    }
                }
            }
        }

        let mut latest_service_session: HashMap<String, String> = HashMap::new();
        for row in self.db.read_json(
            "SELECT d.registration_id AS registration_id, ss.state AS state
             FROM service_sessions ss JOIN service_definitions d ON d.id = ss.service_id
             ORDER BY COALESCE(ss.started_at, ss.created_at) DESC, ss.rowid DESC",
            &[],
        )? {
            if let Some(reg) = opt_text(&row, "registration_id") {
                latest_service_session
                    .entry(reg)
                    .or_insert_with(|| text_or(&row, "state"));
            }
        }
        let mut latest_service_chain: HashMap<String, String> = HashMap::new();
        for row in self.db.read_json(
            "SELECT d.registration_id AS registration_id, c.state AS state
             FROM recovery_chains c JOIN service_definitions d ON d.id = c.service_id
             ORDER BY c.created_at DESC, c.rowid DESC",
            &[],
        )? {
            if let Some(reg) = opt_text(&row, "registration_id") {
                latest_service_chain
                    .entry(reg)
                    .or_insert_with(|| text_or(&row, "state"));
            }
        }

        let mut items = Vec::with_capacity(rows.len());
        for row in &rows {
            let id = text_or(row, "id");
            let kind = text_or(row, "kind");
            let manifest_id = text_or(row, "manifest_id");
            let runnable = flag(row, "available") && flag(row, "trusted");
            match kind.as_str() {
                "task" => {
                    let stats = task_stats.get(&id).cloned().unwrap_or_default();
                    let task_available = runnable && opt_text(row, "task_definition_id").is_some();
                    let terminal_attention = latest_terminal.get(&id).is_some_and(|state| {
                        matches!(
                            state,
                            ExecutionState::Failed
                                | ExecutionState::TimedOut
                                | ExecutionState::Interrupted
                        )
                    });
                    let summary_kind = task_summary_kind(task_available, &stats, terminal_attention);
                    items.push(NavigationItem {
                        id,
                        kind,
                        manifest_id,
                        name: opt_text(row, "task_name")
                            .or_else(|| opt_text(row, "name"))
                            .unwrap_or_default(),
                        available: task_available,
                        summary_kind,
                        active_count: stats.active,
                        queued: stats.queued > 0,
                        attention: summary_kind == SummaryKind::Attention,
                    });
                }
                "service" => {
                    let service_available =
                        runnable && opt_text(row, "service_definition_id").is_some();
                    let session_state = latest_service_session
                        .get(&id)
                        .and_then(|raw| parse_stored::<ServiceState>(raw).ok());
                    let chain_state = latest_service_chain.get(&id).map(String::as_str);
                    let summary_kind =
                        service_summary_kind(service_available, session_state, chain_state);
                    let active = session_state.is_some_and(service_session_active)
                        || chain_state == Some("waiting_restart");
                    items.push(NavigationItem {
                        id,
                        kind,
                        manifest_id,
                        name: opt_text(row, "service_name")
                            .or_else(|| opt_text(row, "name"))
                            .unwrap_or_default(),
                        available: service_available,
                        summary_kind,
                        active_count: u32::from(active),
                        queued: false,
                        attention: summary_kind == SummaryKind::Attention,
                    });
                }
                "plugin" => {
                    // Plugins have no long-running task/service execution state.
                    // Summary semantics reuse the existing enum: `Idle` means
                    // the registration is trusted and its package is available
                    // (usable in the sidebar/overview); `Unavailable` means it
                    // is untrusted or its package directory is unavailable.
                    let plugin_available = runnable;
                    items.push(NavigationItem {
                        id,
                        kind,
                        manifest_id,
                        name: opt_text(row, "name").unwrap_or_default(),
                        available: plugin_available,
                        summary_kind: if plugin_available {
                            SummaryKind::Idle
                        } else {
                            SummaryKind::Unavailable
                        },
                        active_count: 0,
                        queued: false,
                        attention: false,
                    });
                }
                _ => {}
            }
        }
        Ok(items)
    }
}

fn service_session_active(state: ServiceState) -> bool {
    matches!(
        state,
        ServiceState::Starting
            | ServiceState::Ready
            | ServiceState::RunningNotReady
            | ServiceState::WaitingRestart
            | ServiceState::Stopping
    )
}
