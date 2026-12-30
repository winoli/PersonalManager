//! Configuration export/import commands.

use crate::application::config_service::{
    ConfigImportApplyRequest, ConfigImportPreview, ConfigImportResult, ConfigService,
};
use serde_json::Value;

use super::error::IpcError;
use super::state::{run_blocking, AppState};

impl AppState {
    pub fn export_config(&self) -> Result<Value, IpcError> {
        let db = self.lifecycle.database();
        ConfigService::new(db.as_ref())
            .export_config()
            .map_err(Into::into)
    }

    pub fn preview_config_import(&self, content: &str) -> Result<ConfigImportPreview, IpcError> {
        let db = self.lifecycle.database();
        ConfigService::new(db.as_ref())
            .preview_import(content)
            .map_err(Into::into)
    }

    pub fn apply_config_import(
        &self,
        request: ConfigImportApplyRequest,
    ) -> Result<ConfigImportResult, IpcError> {
        let db = self.lifecycle.database();
        ConfigService::new(db.as_ref())
            .apply_import(&request)
            .map_err(Into::into)
    }
}
#[tauri::command]
#[specta::specta]
pub async fn export_config(state: tauri::State<'_, AppState>) -> Result<Value, IpcError> {
    run_blocking(state, |app| app.export_config()).await
}
#[tauri::command]
#[specta::specta]
pub async fn preview_config_import(
    state: tauri::State<'_, AppState>,
    content: String,
) -> Result<ConfigImportPreview, IpcError> {
    run_blocking(state, move |app| app.preview_config_import(&content)).await
}
#[tauri::command]
#[specta::specta]
pub async fn apply_config_import(
    state: tauri::State<'_, AppState>,
    request: ConfigImportApplyRequest,
) -> Result<ConfigImportResult, IpcError> {
    run_blocking(state, move |app| app.apply_config_import(request)).await
}
