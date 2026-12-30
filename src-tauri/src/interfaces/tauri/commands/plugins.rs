//! Plugin hosting, registration, media and host bridge commands.

use crate::application::plugin_kv::{KvUsage, PluginKvStore};
use crate::application::plugins::{
    AuthorizedTarget, PluginActionRunView, PluginError, PluginHostService, PluginPackageDetail,
    PluginReloadOutcome, PluginReloadRequest, PluginSlotKind, StartPluginActionRequest,
};
use crate::application::registration_service::{
    RegisterRequest, RegistrationPreview, RegistrationRecord, RegistrationService, ServicePolicy,
    TaskPolicy,
};
use crate::interfaces::tauri::media_protocol::MediaResolution;
use crate::protocol::event_parser::ScriptKind;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tauri_plugin_opener::OpenerExt;

use super::error::{plugin_bridge_invalid_argument, IpcError, IpcErrorCode};
use super::state::{run_blocking, AppState};

mod ai;
mod capabilities;
mod kv;

pub use ai::*;
pub use capabilities::*;
pub use kv::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RegistrationConflict {
    pub registration_id: String,
    pub manifest_id: String,
    pub path: String,
}

impl From<crate::application::registration_service::ConflictInfo> for RegistrationConflict {
    fn from(info: crate::application::registration_service::ConflictInfo) -> Self {
        Self {
            registration_id: info.registration_id,
            manifest_id: info.manifest_id,
            path: info.path,
        }
    }
}

/// Preview returned by `precheckRegistration`. Deliberately excludes the raw
/// manifest snapshot (`manifestJson`) — only validated metadata is exposed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PrecheckResult {
    pub canonical_path: String,
    pub manifest_id: String,
    pub name: String,
    pub version: String,
    pub kind: String,
    pub protocol_version: String,
    pub negotiated_core: String,
    pub capabilities: Vec<String>,
    pub missing_optional: Vec<String>,
    pub package_fingerprint: String,
    pub requires_trust_confirmation: bool,
    pub path_conflict: Option<RegistrationConflict>,
    pub manifest_id_conflict: Option<RegistrationConflict>,
}

impl From<RegistrationPreview> for PrecheckResult {
    fn from(preview: RegistrationPreview) -> Self {
        Self {
            canonical_path: preview.canonical_path,
            manifest_id: preview.manifest_id,
            name: preview.name,
            version: preview.version,
            kind: script_kind_str(preview.kind).to_string(),
            protocol_version: preview.protocol_version,
            negotiated_core: preview.negotiated_core,
            capabilities: preview.capabilities,
            missing_optional: preview.missing_optional,
            package_fingerprint: preview.package_fingerprint,
            requires_trust_confirmation: preview.requires_trust_confirmation,
            path_conflict: preview.path_conflict.map(Into::into),
            manifest_id_conflict: preview.manifest_id_conflict.map(Into::into),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RegisterPackageRequest {
    pub directory: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub trust_confirmed: bool,
    #[serde(default)]
    pub task_policy: Option<TaskPolicy>,
    #[serde(default)]
    pub service_policy: Option<ServicePolicy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RegisterPackageResult {
    pub registration_id: String,
    pub manifest_id: String,
    pub name: String,
    pub version: Option<String>,
    pub kind: String,
    pub path: String,
    pub protocol_version: Option<i64>,
    pub trusted: bool,
    pub auto_start: bool,
    pub available: bool,
    pub package_generation: i64,
    pub package_fingerprint: Option<String>,
    pub negotiation_summary: Option<String>,
    pub authorization_revision: i64,
    pub kv_version: i64,
    pub task_definition_id: Option<String>,
    pub service_definition_id: Option<String>,
    pub revision: i64,
}

impl RegisterPackageResult {
    fn from_record(record: RegistrationRecord, revision: i64) -> Self {
        Self {
            registration_id: record.id,
            manifest_id: record.manifest_id,
            name: record.name,
            version: record.version,
            kind: script_kind_str(record.kind).to_string(),
            path: record.path,
            protocol_version: record.protocol_version,
            trusted: record.trusted,
            auto_start: record.auto_start,
            available: record.available,
            package_generation: record.package_generation,
            package_fingerprint: record.package_fingerprint,
            negotiation_summary: record.negotiation_summary,
            authorization_revision: record.authorization_revision,
            kv_version: record.kv_version,
            task_definition_id: record.task_definition_id,
            service_definition_id: record.service_definition_id,
            revision,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveRegistrationResult {
    pub registration_id: String,
    pub clear_kv: bool,
    pub revision: i64,
}

fn script_kind_str(kind: ScriptKind) -> &'static str {
    match kind {
        ScriptKind::Task => "task",
        ScriptKind::Service => "service",
        ScriptKind::Plugin => "plugin",
    }
}

const MAX_EXTERNAL_URL_CHARS: usize = 2048;

fn validate_external_open_url(raw: &str) -> Result<String, IpcError> {
    if raw.is_empty()
        || raw.chars().count() > MAX_EXTERNAL_URL_CHARS
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(plugin_bridge_invalid_argument(
            "external URL must be a single http/https URL up to 2048 characters",
        ));
    }
    let parsed = url::Url::parse(raw)
        .map_err(|_| plugin_bridge_invalid_argument("external URL is not a valid absolute URL"))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(plugin_bridge_invalid_argument(
            "openExternalUrl only allows http:// and https:// URLs",
        ));
    }
    Ok(parsed.to_string())
}

impl AppState {
    pub fn precheck_registration(&self, directory: &str) -> Result<PrecheckResult, IpcError> {
        let db = self.lifecycle.database();
        let preview = RegistrationService::new(&db)
            .precheck(Path::new(directory))
            .map_err(IpcError::from)?;
        Ok(preview.into())
    }

    pub fn register_package(
        &self,
        request: RegisterPackageRequest,
    ) -> Result<RegisterPackageResult, IpcError> {
        let db = self.lifecycle.database();
        let register = RegisterRequest {
            directory: PathBuf::from(&request.directory),
            display_name: request.display_name,
            trust_confirmed: request.trust_confirmed,
            task_policy: request.task_policy,
            service_policy: request.service_policy,
        };
        let record = RegistrationService::new(&db)
            .register(register)
            .map_err(IpcError::from)?;
        let revision = db.current_revision().map_err(IpcError::from)?;
        Ok(RegisterPackageResult::from_record(record, revision))
    }

    // -- Plugin hosting -----------------------------------------------------

    pub fn get_plugin_package_detail(
        &self,
        registration_id: &str,
    ) -> Result<PluginPackageDetail, IpcError> {
        let db = self.lifecycle.database();
        PluginHostService::new(&db)
            .package_detail(registration_id)
            .map_err(Into::into)
    }

    pub fn resolve_plugin_media(
        &self,
        registration_id: &str,
        local_path: &str,
    ) -> Result<MediaResolution, IpcError> {
        self.media_protocol
            .resolve_media(registration_id, local_path)
            .map_err(Into::into)
    }

    pub fn resolve_plugin_media_artifact(
        &self,
        registration_id: &str,
        execution_id: &str,
        artifact_id: &str,
    ) -> Result<MediaResolution, IpcError> {
        self.media_protocol
            .resolve_artifact(registration_id, execution_id, artifact_id)
            .map_err(Into::into)
    }

    pub fn set_plugin_slot_enabled(
        &self,
        registration_id: &str,
        slot: PluginSlotKind,
        slot_id: &str,
        enabled: bool,
    ) -> Result<PluginPackageDetail, IpcError> {
        let db = self.lifecycle.database();
        PluginHostService::new(&db)
            .set_slot_enabled(registration_id, slot, slot_id, enabled)
            .map_err(Into::into)
    }

    pub fn set_plugin_widget_order(
        &self,
        registration_id: &str,
        order: Vec<String>,
    ) -> Result<PluginPackageDetail, IpcError> {
        let db = self.lifecycle.database();
        PluginHostService::new(&db)
            .set_widget_order(registration_id, &order)
            .map_err(Into::into)
    }

    pub fn set_plugin_permissions(
        &self,
        registration_id: &str,
        permissions: Vec<String>,
        confirmed: bool,
    ) -> Result<PluginPackageDetail, IpcError> {
        let db = self.lifecycle.database();
        let detail = PluginHostService::new(&db)
            .set_permissions(registration_id, &permissions, confirmed)
            .map_err(IpcError::from)?;
        if !detail.permissions.iter().any(|permission| permission == "actions") {
            self.plugin_actions.cancel_all_for_registration(registration_id);
        }
        // Permission changes revoke every in-memory media token issued for
        // this registration (doc/02 §4, doc/03 §27).
        self.media_protocol.revoke_registration(registration_id);
        Ok(detail)
    }

    pub fn set_plugin_authorized_targets(
        &self,
        registration_id: &str,
        targets: Vec<AuthorizedTarget>,
    ) -> Result<PluginPackageDetail, IpcError> {
        let db = self.lifecycle.database();
        PluginHostService::new(&db)
            .set_authorized_targets(registration_id, &targets)
            .map_err(Into::into)
    }

    pub fn set_plugin_media_roots(
        &self,
        registration_id: &str,
        roots: Vec<String>,
    ) -> Result<PluginPackageDetail, IpcError> {
        let db = self.lifecycle.database();
        let detail = PluginHostService::new(&db)
            .set_allowed_media_roots(registration_id, &roots)
            .map_err(IpcError::from)?;
        self.media_protocol.revoke_registration(registration_id);
        Ok(detail)
    }

    pub fn set_plugin_dev_ui_url(
        &self,
        registration_id: &str,
        dev_ui_url: Option<String>,
    ) -> Result<PluginPackageDetail, IpcError> {
        let db = self.lifecycle.database();
        let gateway_port = self
            .ai_gateway()
            .get_gateway_settings()
            .map(|settings| settings.port)
            .unwrap_or(crate::application::plugins::DEFAULT_HOST_GATEWAY_PORT);
        PluginHostService::new(&db)
            .set_dev_ui_url(registration_id, dev_ui_url.as_deref(), gateway_port)
            .map_err(Into::into)
    }

    pub fn set_plugin_action_concurrency(
        &self,
        registration_id: &str,
        limit: Option<u8>,
    ) -> Result<PluginPackageDetail, IpcError> {
        let db = self.lifecycle.database();
        PluginHostService::new(&db)
            .set_action_concurrency_limit(registration_id, limit)
            .map_err(Into::into)
    }

    pub fn reload_plugin(
        &self,
        request: PluginReloadRequest,
    ) -> Result<PluginReloadOutcome, IpcError> {
        let db = self.lifecycle.database();
        let outcome = PluginHostService::new(&db)
            .reload_plugin(&request)
            .map_err(IpcError::from)?;
        self.media_protocol
            .revoke_registration(&request.registration_id);
        Ok(outcome)
    }

    pub fn list_plugin_action_runs(
        &self,
        registration_id: &str,
        limit: Option<u32>,
    ) -> Result<Vec<PluginActionRunView>, IpcError> {
        self.plugin_actions
            .list_runs(registration_id, limit)
            .map_err(Into::into)
    }

    pub fn start_plugin_action(
        &self,
        request: StartPluginActionRequest,
    ) -> Result<PluginActionRunView, IpcError> {
        if self.lifecycle.is_shutting_down() {
            return Err(IpcError::shutting_down());
        }
        self.plugin_actions.start(request).map_err(Into::into)
    }

    pub fn cancel_plugin_action(&self, run_id: &str) -> Result<PluginActionRunView, IpcError> {
        self.plugin_actions.cancel(run_id).map_err(Into::into)
    }

    pub fn get_plugin_kv_usage(&self, registration_id: &str) -> Result<KvUsage, IpcError> {
        let db = self.lifecycle.database();
        Ok(PluginHostService::new(&db)
            .package_detail(registration_id)
            .map_err(IpcError::from)?
            .kv_usage)
    }

    pub fn clear_plugin_kv(&self, registration_id: &str) -> Result<usize, IpcError> {
        let db = self.lifecycle.database();
        let removed = PluginKvStore::new(&db)
            .clear(registration_id)
            .map_err(PluginError::from)
            .map_err(IpcError::from)?;
        Ok(removed)
    }


    pub fn validate_plugin_open_url(
        &self,
        registration_id: &str,
        url: &str,
    ) -> Result<String, IpcError> {
        let db = self.lifecycle.database();
        let detail = PluginHostService::new(&db)
            .package_detail(registration_id)
            .map_err(IpcError::from)?;
        if detail.kind != "plugin" || !detail.trusted || !detail.available {
            return Err(IpcError::new(
                IpcErrorCode::Forbidden,
                "registration is not an available plugin",
            )
            .with_detail("forbidden"));
        }
        if !detail
            .permissions
            .iter()
            .any(|permission| permission == "host.open")
        {
            return Err(IpcError::new(
                IpcErrorCode::Forbidden,
                "host.open permission is required",
            )
            .with_detail("forbidden"));
        }
        validate_external_open_url(url)
    }

    pub fn validate_plugin_reveal_path(
        &self,
        registration_id: &str,
        local_path: &str,
    ) -> Result<PathBuf, IpcError> {
        self.media_protocol
            .validate_reveal_path(registration_id, local_path)
            .map_err(Into::into)
    }

    pub fn archive_registration(
        &self,
        registration_id: &str,
        clear_kv: bool,
    ) -> Result<ArchiveRegistrationResult, IpcError> {
        let db = self.lifecycle.database();
        RegistrationService::new(&db)
            .archive_with_options(registration_id, clear_kv)
            .map_err(IpcError::from)?;
        self.media_protocol.revoke_registration(registration_id);
        let revision = db.current_revision().map_err(IpcError::from)?;
        Ok(ArchiveRegistrationResult {
            registration_id: registration_id.to_string(),
            clear_kv,
            revision,
        })
    }
}
#[tauri::command]
#[specta::specta]
pub async fn precheck_registration(
    state: tauri::State<'_, AppState>,
    directory: String,
) -> Result<PrecheckResult, IpcError> {
    run_blocking(state, move |app| app.precheck_registration(&directory)).await
}
#[tauri::command]
#[specta::specta]
pub async fn register_package(
    state: tauri::State<'_, AppState>,
    request: RegisterPackageRequest,
) -> Result<RegisterPackageResult, IpcError> {
    run_blocking(state, move |app| app.register_package(request)).await
}
#[tauri::command]
#[specta::specta]
pub async fn get_plugin_package_detail(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<PluginPackageDetail, IpcError> {
    run_blocking(state, move |app| {
        app.get_plugin_package_detail(&registration_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn resolve_plugin_media(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    local_path: String,
) -> Result<MediaResolution, IpcError> {
    run_blocking(state, move |app| {
        app.resolve_plugin_media(&registration_id, &local_path)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn resolve_plugin_media_artifact(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    execution_id: String,
    artifact_id: String,
) -> Result<MediaResolution, IpcError> {
    run_blocking(state, move |app| {
        app.resolve_plugin_media_artifact(&registration_id, &execution_id, &artifact_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn set_plugin_slot_enabled(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    slot: PluginSlotKind,
    slot_id: String,
    enabled: bool,
) -> Result<PluginPackageDetail, IpcError> {
    run_blocking(state, move |app| {
        app.set_plugin_slot_enabled(&registration_id, slot, &slot_id, enabled)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn set_plugin_widget_order(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    order: Vec<String>,
) -> Result<PluginPackageDetail, IpcError> {
    run_blocking(state, move |app| {
        app.set_plugin_widget_order(&registration_id, order)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn set_plugin_permissions(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    permissions: Vec<String>,
    confirmed: bool,
) -> Result<PluginPackageDetail, IpcError> {
    run_blocking(state, move |app| {
        app.set_plugin_permissions(&registration_id, permissions, confirmed)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn set_plugin_authorized_targets(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    targets: Vec<AuthorizedTarget>,
) -> Result<PluginPackageDetail, IpcError> {
    run_blocking(state, move |app| {
        app.set_plugin_authorized_targets(&registration_id, targets)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn set_plugin_media_roots(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    roots: Vec<String>,
) -> Result<PluginPackageDetail, IpcError> {
    run_blocking(state, move |app| {
        app.set_plugin_media_roots(&registration_id, roots)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn set_plugin_dev_ui_url(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    dev_ui_url: Option<String>,
) -> Result<PluginPackageDetail, IpcError> {
    run_blocking(state, move |app| {
        app.set_plugin_dev_ui_url(&registration_id, dev_ui_url)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn set_plugin_action_concurrency(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    limit: Option<u8>,
) -> Result<PluginPackageDetail, IpcError> {
    run_blocking(state, move |app| {
        app.set_plugin_action_concurrency(&registration_id, limit)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn reload_plugin(
    state: tauri::State<'_, AppState>,
    request: PluginReloadRequest,
) -> Result<PluginReloadOutcome, IpcError> {
    run_blocking(state, move |app| app.reload_plugin(request)).await
}
#[tauri::command]
#[specta::specta]
pub async fn list_plugin_action_runs(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    limit: Option<u32>,
) -> Result<Vec<PluginActionRunView>, IpcError> {
    run_blocking(state, move |app| {
        app.list_plugin_action_runs(&registration_id, limit)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn start_plugin_action(
    state: tauri::State<'_, AppState>,
    request: StartPluginActionRequest,
) -> Result<PluginActionRunView, IpcError> {
    run_blocking(state, move |app| app.start_plugin_action(request)).await
}
#[tauri::command]
#[specta::specta]
pub async fn cancel_plugin_action(
    state: tauri::State<'_, AppState>,
    run_id: String,
) -> Result<PluginActionRunView, IpcError> {
    run_blocking(state, move |app| app.cancel_plugin_action(&run_id)).await
}
#[tauri::command]
#[specta::specta]
pub async fn get_plugin_kv_usage(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<KvUsage, IpcError> {
    run_blocking(state, move |app| {
        app.get_plugin_kv_usage(&registration_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn clear_plugin_kv(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<usize, IpcError> {
    run_blocking(state, move |app| app.clear_plugin_kv(&registration_id)).await
}
#[tauri::command]
#[specta::specta]
pub async fn open_plugin_external_url(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    registration_id: String,
    url: String,
) -> Result<(), IpcError> {
    let validated = run_blocking(state, move |state| {
        state.validate_plugin_open_url(&registration_id, &url)
    })
    .await?;
    app.opener()
        .open_url(validated, None::<&str>)
        .map_err(|error| {
            IpcError::new(IpcErrorCode::Internal, error.to_string()).with_detail("open_failed")
        })
}
#[tauri::command]
#[specta::specta]
pub async fn reveal_plugin_path(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    registration_id: String,
    local_path: String,
) -> Result<(), IpcError> {
    let validated = run_blocking(state, move |state| {
        state.validate_plugin_reveal_path(&registration_id, &local_path)
    })
    .await?;
    app.opener()
        .reveal_item_in_dir(&validated)
        .map_err(|error| {
            IpcError::new(IpcErrorCode::Internal, error.to_string()).with_detail("reveal_failed")
        })
}
#[tauri::command]
#[specta::specta]
pub async fn archive_registration(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    clear_kv: Option<bool>,
) -> Result<ArchiveRegistrationResult, IpcError> {
    run_blocking(state, move |app| {
        app.archive_registration(&registration_id, clear_kv.unwrap_or(false))
    })
    .await
}
