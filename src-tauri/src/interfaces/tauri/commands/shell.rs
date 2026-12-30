//! Shell navigation, search, appearance and invalidation commands.

use crate::application::read_models::{
    AppearanceSettings, DashboardSnapshot, ShellNavigationSnapshot, ShellSearchResponse,
    UpdateAppearanceSettingsRequest,
};

use super::error::IpcError;
use super::state::{run_blocking, AppState};

impl AppState {
    pub fn get_shell_navigation(&self) -> Result<ShellNavigationSnapshot, IpcError> {
        use crate::application::read_models::{GatewayNavStatus, GatewayNavSummary};

        let status = self.get_gateway_status()?;
        let nav_status = if status.listening {
            GatewayNavStatus::Ready
        } else if status.bind_error.is_some() {
            GatewayNavStatus::Error
        } else {
            GatewayNavStatus::Idle
        };
        let gateway_nav = GatewayNavSummary {
            status: nav_status,
            active_alerts: status.circuit_principals.len() as u32,
        };
        self.read_models
            .shell_navigation_with_gateway(gateway_nav)
            .map_err(Into::into)
    }

    pub fn get_dashboard(&self) -> Result<DashboardSnapshot, IpcError> {
        self.read_models.dashboard().map_err(Into::into)
    }

    pub fn get_appearance_settings(&self) -> Result<AppearanceSettings, IpcError> {
        self.read_models.appearance_settings().map_err(Into::into)
    }

    pub fn search_shell(
        &self,
        query: &str,
        limit: Option<u32>,
    ) -> Result<ShellSearchResponse, IpcError> {
        self.read_models
            .search_shell(query, limit)
            .map_err(Into::into)
    }

    pub fn update_appearance_settings(
        &self,
        request: UpdateAppearanceSettingsRequest,
    ) -> Result<AppearanceSettings, IpcError> {
        self.read_models
            .update_appearance_settings(&request)
            .map_err(Into::into)
    }
}
#[tauri::command]
#[specta::specta]
pub async fn get_shell_navigation(
    state: tauri::State<'_, AppState>,
) -> Result<ShellNavigationSnapshot, IpcError> {
    run_blocking(state, |app| app.get_shell_navigation()).await
}
#[tauri::command]
#[specta::specta]
pub async fn get_dashboard(
    state: tauri::State<'_, AppState>,
) -> Result<DashboardSnapshot, IpcError> {
    run_blocking(state, |app| app.get_dashboard()).await
}
#[tauri::command]
#[specta::specta]
pub async fn get_appearance_settings(
    state: tauri::State<'_, AppState>,
) -> Result<AppearanceSettings, IpcError> {
    run_blocking(state, |app| app.get_appearance_settings()).await
}
#[tauri::command]
#[specta::specta]
pub async fn search_shell(
    state: tauri::State<'_, AppState>,
    query: String,
    limit: Option<u32>,
) -> Result<ShellSearchResponse, IpcError> {
    run_blocking(state, move |app| app.search_shell(&query, limit)).await
}
#[tauri::command]
#[specta::specta]
pub async fn update_appearance_settings(
    state: tauri::State<'_, AppState>,
    request: UpdateAppearanceSettingsRequest,
) -> Result<AppearanceSettings, IpcError> {
    run_blocking(state, move |app| app.update_appearance_settings(request)).await
}
