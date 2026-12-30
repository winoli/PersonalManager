//! Shared application state and blocking command dispatch helper.

use crate::application::history_service::HistoryService;
use crate::application::plugins::PluginActionManager;
use crate::application::read_models::{AllowedAction, ReadModels};
use crate::bootstrap::lifecycle::Lifecycle;
use crate::interfaces::tauri::media_protocol::MediaProtocol;
use std::path::PathBuf;

use super::error::IpcError;

// ---------------------------------------------------------------------------
// Shared application state
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct AppState {
    pub(super) lifecycle: Lifecycle,
    pub(super) read_models: ReadModels,
    pub(super) history: HistoryService,
    pub(super) plugin_actions: std::sync::Arc<PluginActionManager>,
    pub(super) media_protocol: std::sync::Arc<MediaProtocol>,
}

impl AppState {
    pub fn new(lifecycle: Lifecycle, data_dir: PathBuf) -> Self {
        let read_models = ReadModels::new(lifecycle.database());
        let history = HistoryService::new(lifecycle.database(), data_dir);
        let plugin_actions = lifecycle.plugin_actions();
        let media_protocol = lifecycle.media_protocol();
        Self {
            lifecycle,
            read_models,
            history,
            plugin_actions,
            media_protocol,
        }
    }

    pub fn lifecycle(&self) -> &Lifecycle {
        &self.lifecycle
    }

    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn media_protocol(&self) -> std::sync::Arc<MediaProtocol> {
        self.media_protocol.clone()
    }
}

pub(super) fn deny_allowed_action(actions: &mut [AllowedAction], action: &str, reason: &str) {
    if let Some(entry) = actions
        .iter_mut()
        .find(|entry| entry.action == action && entry.allowed)
    {
        entry.allowed = false;
        entry.reason = Some(reason.to_string());
    }
}

pub(super) async fn run_blocking<T, F>(
    state: tauri::State<'_, AppState>,
    task: F,
) -> Result<T, IpcError>
where
    T: Send + 'static,
    F: FnOnce(&AppState) -> Result<T, IpcError> + Send + 'static,
{
    let app = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || task(&app))
        .await
        .map_err(IpcError::from)?
}
