//! Service lifecycle and service policy commands.

use crate::application::management_service::{ManagementService, ServicePolicySnapshot};
use crate::application::read_models::{ReadyLinkDto, ServiceDetail};
use crate::application::registration_service::ServicePolicy;
use crate::domain::service_state::ServiceState;
use crate::runtime::service_supervisor::{ServiceSnapshot, ServiceTrigger};
use chrono::SecondsFormat;
use serde::{Deserialize, Serialize};

use super::error::IpcError;
use super::state::{deny_allowed_action, run_blocking, AppState};

/// Result of a service start/stop/restart command. The service actor may still
/// be settling (`starting`, `stopping`, or pending confirmation); callers
/// re-read `getServiceDetail` for authoritative state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ServiceActionSnapshot {
    pub revision: i64,
    pub registration_id: String,
    pub state: ServiceState,
    pub session_id: Option<String>,
    pub recovery_chain_id: Option<String>,
    pub restart_attempt: u32,
    pub restart_budget_used: u32,
    pub remaining_restarts: u32,
    pub pid: Option<u32>,
    pub ready_url: Option<String>,
    pub ready_message: Option<String>,
    pub ready_links: Vec<ReadyLinkDto>,
    pub next_restart_at: Option<String>,
    pub stop_requested: bool,
}

impl ServiceActionSnapshot {
    pub(super) fn from_snapshot(
        registration_id: &str,
        snapshot: ServiceSnapshot,
        revision: i64,
    ) -> Self {
        let (ready_url, ready_message, ready_links) = match snapshot.ready {
            Some(ready) => (
                Some(ready.url),
                ready.message,
                ready
                    .links
                    .into_iter()
                    .map(|link| ReadyLinkDto {
                        label: link.label,
                        url: link.url,
                    })
                    .collect(),
            ),
            None => (None, None, Vec::new()),
        };
        Self {
            revision,
            registration_id: registration_id.to_string(),
            state: snapshot.state,
            session_id: snapshot.session_id,
            recovery_chain_id: snapshot.recovery_chain_id,
            restart_attempt: snapshot.restart_attempt,
            restart_budget_used: snapshot.restart_budget_used,
            remaining_restarts: snapshot.remaining_restarts,
            pid: snapshot.pid,
            ready_url,
            ready_message,
            ready_links,
            next_restart_at: snapshot
                .next_restart_at
                .map(|at| at.to_rfc3339_opts(SecondsFormat::Millis, true)),
            stop_requested: snapshot.stop_requested,
        }
    }
}

impl AppState {
    pub fn get_service_detail(&self, registration_id: &str) -> Result<ServiceDetail, IpcError> {
        let mut detail = self.read_models.service_detail(registration_id)?;
        if self.lifecycle.is_shutting_down() {
            for action in ["start", "restart"] {
                deny_allowed_action(
                    &mut detail.allowed_actions,
                    action,
                    "application is shutting down",
                );
            }
        }
        Ok(detail)
    }

    pub fn update_service_policy(
        &self,
        registration_id: &str,
        policy: &ServicePolicy,
    ) -> Result<ServicePolicySnapshot, IpcError> {
        let db = self.lifecycle.database();
        let scheduler = self.lifecycle.scheduler();
        ManagementService::new(db.as_ref(), &scheduler, self.lifecycle.is_shutting_down())
            .update_service_policy(registration_id, policy)
            .map_err(Into::into)
    }

    pub fn start_service(&self, registration_id: &str) -> Result<ServiceActionSnapshot, IpcError> {
        if self.lifecycle.is_shutting_down() {
            return Err(IpcError::shutting_down());
        }
        let snapshot = self
            .lifecycle
            .start_service(registration_id, ServiceTrigger::Manual)
            .map_err(IpcError::from)?;
        let revision = self
            .lifecycle
            .database()
            .current_revision()
            .map_err(IpcError::from)?;
        Ok(ServiceActionSnapshot::from_snapshot(
            registration_id,
            snapshot,
            revision,
        ))
    }

    pub fn stop_service(&self, registration_id: &str) -> Result<ServiceActionSnapshot, IpcError> {
        let snapshot = self
            .lifecycle
            .service_service()
            .stop(registration_id)
            .map_err(IpcError::from)?;
        let revision = self
            .lifecycle
            .database()
            .current_revision()
            .map_err(IpcError::from)?;
        Ok(ServiceActionSnapshot::from_snapshot(
            registration_id,
            snapshot,
            revision,
        ))
    }

    pub fn restart_service(
        &self,
        registration_id: &str,
    ) -> Result<ServiceActionSnapshot, IpcError> {
        if self.lifecycle.is_shutting_down() {
            return Err(IpcError::shutting_down());
        }
        let snapshot = self
            .lifecycle
            .service_service()
            .restart(registration_id)
            .map_err(IpcError::from)?;
        let revision = self
            .lifecycle
            .database()
            .current_revision()
            .map_err(IpcError::from)?;
        Ok(ServiceActionSnapshot::from_snapshot(
            registration_id,
            snapshot,
            revision,
        ))
    }
}
#[tauri::command]
#[specta::specta]
pub async fn get_service_detail(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<ServiceDetail, IpcError> {
    run_blocking(state, move |app| {
        app.get_service_detail(&registration_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn update_service_policy(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    policy: ServicePolicy,
) -> Result<ServicePolicySnapshot, IpcError> {
    run_blocking(state, move |app| {
        app.update_service_policy(&registration_id, &policy)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn start_service(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<ServiceActionSnapshot, IpcError> {
    run_blocking(state, move |app| app.start_service(&registration_id)).await
}
#[tauri::command]
#[specta::specta]
pub async fn stop_service(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<ServiceActionSnapshot, IpcError> {
    run_blocking(state, move |app| app.stop_service(&registration_id)).await
}
#[tauri::command]
#[specta::specta]
pub async fn restart_service(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<ServiceActionSnapshot, IpcError> {
    run_blocking(state, move |app| app.restart_service(&registration_id)).await
}
