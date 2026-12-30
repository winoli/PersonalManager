//! Plugin KV host bridge commands.

use crate::application::plugin_kv::PluginKvStore;
use serde_json::Value;

use super::super::error::IpcError;
use super::super::state::{run_blocking, AppState};

impl AppState {
    pub fn get_plugin_kv(
        &self,
        registration_id: &str,
        key: &str,
    ) -> Result<Option<Value>, IpcError> {
        let db = self.lifecycle.database();
        PluginKvStore::new(&db)
            .get(registration_id, key)
            .map_err(IpcError::from)
    }

    pub fn set_plugin_kv(
        &self,
        registration_id: &str,
        key: &str,
        value: Value,
    ) -> Result<(), IpcError> {
        let db = self.lifecycle.database();
        PluginKvStore::new(&db)
            .set(registration_id, key, &value)
            .map(|_| ())
            .map_err(IpcError::from)
    }

    pub fn delete_plugin_kv(&self, registration_id: &str, key: &str) -> Result<(), IpcError> {
        let db = self.lifecycle.database();
        PluginKvStore::new(&db)
            .delete(registration_id, key)
            .map_err(IpcError::from)
    }

    pub fn list_plugin_kv_keys(&self, registration_id: &str) -> Result<Vec<String>, IpcError> {
        let db = self.lifecycle.database();
        PluginKvStore::new(&db)
            .list_keys(registration_id)
            .map_err(IpcError::from)
    }
}
#[tauri::command]
#[specta::specta]
pub async fn get_plugin_kv(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    key: String,
) -> Result<Option<Value>, IpcError> {
    run_blocking(state, move |app| {
        app.get_plugin_kv(&registration_id, &key)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn set_plugin_kv(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    key: String,
    value: Value,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| {
        app.set_plugin_kv(&registration_id, &key, value)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn delete_plugin_kv(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    key: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| {
        app.delete_plugin_kv(&registration_id, &key)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn list_plugin_kv_keys(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<Vec<String>, IpcError> {
    run_blocking(state, move |app| {
        app.list_plugin_kv_keys(&registration_id)
    })
    .await
}
