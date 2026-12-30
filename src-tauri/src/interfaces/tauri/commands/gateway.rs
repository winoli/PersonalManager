//! AI gateway configuration, governance and usage commands.

use crate::application::ai_gateway::{
    AiProviderInput, AiProviderView, CallerScriptPermission, CallerScriptPermissionInput,
    CreatedExternalCaller, ExternalCallerInput, ExternalCallerView, GatewayAuditQuery,
    GatewayAuditRecord, GatewaySettings, GatewayStatus, GatewayUsageSummary, ModelRouteInput,
    ModelRouteView, PrincipalType, ProviderTestResult, ScriptAiPolicy,
};

use super::error::{IpcError, IpcErrorCode};
use super::state::{run_blocking, AppState};

impl AppState {
    // -- AI gateway configuration / governance ----------------------------

    pub fn ai_gateway(&self) -> crate::application::ai_gateway::AiGateway {
        self.lifecycle.ai_gateway()
    }

    pub fn get_gateway_settings(&self) -> Result<GatewaySettings, IpcError> {
        self.ai_gateway().get_gateway_settings().map_err(Into::into)
    }

    pub fn update_gateway_settings(
        &self,
        settings: GatewaySettings,
    ) -> Result<GatewaySettings, IpcError> {
        let saved = self
            .ai_gateway()
            .update_gateway_settings(settings)
            .map_err(IpcError::from)?;
        self.sync_gateway_listener(&saved)?;
        Ok(saved)
    }

    pub fn start_gateway(&self) -> Result<GatewayStatus, IpcError> {
        let mut settings = self.ai_gateway().get_gateway_settings()?;
        self.lifecycle
            .gateway_http()
            .start(settings.port)
            .map_err(|message| {
                IpcError::new(IpcErrorCode::Unavailable, message)
                    .with_detail("gateway_bind_failed")
                    .retryable(true)
            })?;
        if !settings.enabled {
            settings.enabled = true;
            self.ai_gateway()
                .update_gateway_settings(settings)
                .map_err(IpcError::from)?;
        }
        self.get_gateway_status()
    }

    pub fn stop_gateway(&self) -> Result<GatewayStatus, IpcError> {
        self.lifecycle.gateway_http().stop();
        let settings = self.ai_gateway().get_gateway_settings()?;
        if settings.enabled {
            self.ai_gateway()
                .update_gateway_settings(GatewaySettings {
                    enabled: false,
                    ..settings
                })
                .map_err(IpcError::from)?;
        }
        self.get_gateway_status()
    }

    fn sync_gateway_listener(&self, settings: &GatewaySettings) -> Result<(), IpcError> {
        if settings.enabled {
            self.lifecycle
                .gateway_http()
                .start(settings.port)
                .map_err(|message| {
                    IpcError::new(IpcErrorCode::Unavailable, message)
                        .with_detail("gateway_bind_failed")
                        .retryable(true)
                })?;
        } else {
            self.lifecycle.gateway_http().stop();
        }
        Ok(())
    }

    pub fn get_gateway_status(&self) -> Result<GatewayStatus, IpcError> {
        let mut status = self.ai_gateway().get_gateway_status()?;
        let server = self.lifecycle.gateway_http();
        status.listening = server.is_listening();
        status.bind_error = server.last_bind_error();
        if let Some(addr) = server.local_addr() {
            status.listen_address = addr.to_string();
        }
        Ok(status)
    }

    pub fn get_gateway_usage_summary(&self) -> Result<GatewayUsageSummary, IpcError> {
        self.ai_gateway().usage_summary().map_err(Into::into)
    }

    pub fn list_ai_providers(&self) -> Result<Vec<AiProviderView>, IpcError> {
        self.ai_gateway().list_ai_providers().map_err(Into::into)
    }

    pub fn get_ai_provider(&self, provider_id: &str) -> Result<AiProviderView, IpcError> {
        self.ai_gateway()
            .get_ai_provider(provider_id)
            .map_err(Into::into)
    }

    pub fn create_ai_provider(&self, input: AiProviderInput) -> Result<AiProviderView, IpcError> {
        self.ai_gateway().create_ai_provider(input).map_err(Into::into)
    }

    pub fn update_ai_provider(
        &self,
        provider_id: &str,
        input: AiProviderInput,
    ) -> Result<AiProviderView, IpcError> {
        self.ai_gateway()
            .update_ai_provider(provider_id, input)
            .map_err(Into::into)
    }

    pub fn delete_ai_provider(&self, provider_id: &str) -> Result<(), IpcError> {
        self.ai_gateway()
            .delete_ai_provider(provider_id)
            .map_err(Into::into)
    }

    pub fn test_ai_provider(&self, provider_id: &str) -> Result<ProviderTestResult, IpcError> {
        self.ai_gateway()
            .test_ai_provider(provider_id)
            .map_err(Into::into)
    }

    pub fn list_ai_model_routes(&self) -> Result<Vec<ModelRouteView>, IpcError> {
        self.ai_gateway().list_ai_model_routes().map_err(Into::into)
    }

    pub fn get_ai_model_route(&self, route_id: &str) -> Result<ModelRouteView, IpcError> {
        self.ai_gateway()
            .get_ai_model_route(route_id)
            .map_err(Into::into)
    }

    pub fn create_ai_model_route(
        &self,
        input: ModelRouteInput,
    ) -> Result<ModelRouteView, IpcError> {
        self.ai_gateway()
            .create_ai_model_route(input)
            .map_err(Into::into)
    }

    pub fn update_ai_model_route(
        &self,
        route_id: &str,
        input: ModelRouteInput,
    ) -> Result<ModelRouteView, IpcError> {
        self.ai_gateway()
            .update_ai_model_route(route_id, input)
            .map_err(Into::into)
    }

    pub fn delete_ai_model_route(&self, route_id: &str) -> Result<(), IpcError> {
        self.ai_gateway()
            .delete_ai_model_route(route_id)
            .map_err(Into::into)
    }

    pub fn get_script_ai_policy(
        &self,
        registration_id: &str,
    ) -> Result<Option<ScriptAiPolicy>, IpcError> {
        self.ai_gateway()
            .get_script_ai_policy(registration_id)
            .map_err(Into::into)
    }

    pub fn save_script_ai_policy(
        &self,
        policy: ScriptAiPolicy,
    ) -> Result<ScriptAiPolicy, IpcError> {
        self.ai_gateway()
            .save_script_ai_policy(policy)
            .map_err(Into::into)
    }

    pub fn delete_script_ai_policy(&self, registration_id: &str) -> Result<(), IpcError> {
        self.ai_gateway()
            .delete_script_ai_policy(registration_id)
            .map_err(Into::into)
    }

    pub fn list_external_callers(&self) -> Result<Vec<ExternalCallerView>, IpcError> {
        self.ai_gateway().list_external_callers().map_err(Into::into)
    }

    pub fn get_external_caller(&self, caller_id: &str) -> Result<ExternalCallerView, IpcError> {
        self.ai_gateway()
            .get_external_caller(caller_id)
            .map_err(Into::into)
    }

    pub fn create_external_caller(
        &self,
        input: ExternalCallerInput,
    ) -> Result<CreatedExternalCaller, IpcError> {
        self.ai_gateway()
            .create_external_caller(input)
            .map_err(Into::into)
    }

    pub fn update_external_caller(
        &self,
        caller_id: &str,
        input: ExternalCallerInput,
    ) -> Result<ExternalCallerView, IpcError> {
        self.ai_gateway()
            .update_external_caller(caller_id, input)
            .map_err(Into::into)
    }

    pub fn delete_external_caller(&self, caller_id: &str) -> Result<(), IpcError> {
        self.ai_gateway()
            .delete_external_caller(caller_id)
            .map_err(Into::into)
    }

    pub fn set_external_caller_enabled(
        &self,
        caller_id: &str,
        enabled: bool,
    ) -> Result<ExternalCallerView, IpcError> {
        self.ai_gateway()
            .set_external_caller_enabled(caller_id, enabled)
            .map_err(Into::into)
    }

    pub fn rotate_external_caller_token(
        &self,
        caller_id: &str,
    ) -> Result<CreatedExternalCaller, IpcError> {
        self.ai_gateway()
            .rotate_external_caller_token(caller_id)
            .map_err(Into::into)
    }

    pub fn revoke_external_caller_token(
        &self,
        caller_id: &str,
    ) -> Result<ExternalCallerView, IpcError> {
        self.ai_gateway()
            .revoke_external_caller_token(caller_id)
            .map_err(Into::into)
    }

    pub fn list_caller_script_permissions(
        &self,
        principal_type: PrincipalType,
        principal_id: &str,
    ) -> Result<Vec<CallerScriptPermission>, IpcError> {
        self.ai_gateway()
            .list_caller_script_permissions(principal_type, principal_id)
            .map_err(Into::into)
    }

    pub fn set_caller_script_permission(
        &self,
        input: CallerScriptPermissionInput,
    ) -> Result<CallerScriptPermission, IpcError> {
        self.ai_gateway()
            .set_caller_script_permission(input)
            .map_err(Into::into)
    }

    pub fn delete_caller_script_permission(
        &self,
        principal_type: PrincipalType,
        principal_id: &str,
        registration_id: &str,
    ) -> Result<(), IpcError> {
        self.ai_gateway()
            .delete_caller_script_permission(principal_type, principal_id, registration_id)
            .map_err(Into::into)
    }

    pub fn get_gateway_audit(
        &self,
        query: GatewayAuditQuery,
    ) -> Result<Vec<GatewayAuditRecord>, IpcError> {
        self.ai_gateway()
            .list_gateway_audit(query)
            .map_err(Into::into)
    }
}

// -- AI gateway configuration / governance --------------------------------
#[tauri::command]
#[specta::specta]
pub async fn get_gateway_settings(
    state: tauri::State<'_, AppState>,
) -> Result<GatewaySettings, IpcError> {
    run_blocking(state, |app| app.get_gateway_settings()).await
}
#[tauri::command]
#[specta::specta]
pub async fn update_gateway_settings(
    state: tauri::State<'_, AppState>,
    settings: GatewaySettings,
) -> Result<GatewaySettings, IpcError> {
    run_blocking(state, move |app| app.update_gateway_settings(settings)).await
}
#[tauri::command]
#[specta::specta]
pub async fn get_gateway_status(state: tauri::State<'_, AppState>) -> Result<GatewayStatus, IpcError> {
    run_blocking(state, |app| app.get_gateway_status()).await
}
#[tauri::command]
#[specta::specta]
pub async fn get_gateway_usage_summary(
    state: tauri::State<'_, AppState>,
) -> Result<GatewayUsageSummary, IpcError> {
    run_blocking(state, |app| app.get_gateway_usage_summary()).await
}
#[tauri::command]
#[specta::specta]
pub async fn start_gateway(state: tauri::State<'_, AppState>) -> Result<GatewayStatus, IpcError> {
    run_blocking(state, |app| app.start_gateway()).await
}
#[tauri::command]
#[specta::specta]
pub async fn stop_gateway(state: tauri::State<'_, AppState>) -> Result<GatewayStatus, IpcError> {
    run_blocking(state, |app| app.stop_gateway()).await
}
#[tauri::command]
#[specta::specta]
pub async fn list_ai_providers(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<AiProviderView>, IpcError> {
    run_blocking(state, |app| app.list_ai_providers()).await
}
#[tauri::command]
#[specta::specta]
pub async fn get_ai_provider(
    state: tauri::State<'_, AppState>,
    provider_id: String,
) -> Result<AiProviderView, IpcError> {
    run_blocking(state, move |app| app.get_ai_provider(&provider_id)).await
}
#[tauri::command]
#[specta::specta]
pub async fn create_ai_provider(
    state: tauri::State<'_, AppState>,
    input: AiProviderInput,
) -> Result<AiProviderView, IpcError> {
    run_blocking(state, move |app| app.create_ai_provider(input)).await
}
#[tauri::command]
#[specta::specta]
pub async fn update_ai_provider(
    state: tauri::State<'_, AppState>,
    provider_id: String,
    input: AiProviderInput,
) -> Result<AiProviderView, IpcError> {
    run_blocking(state, move |app| app.update_ai_provider(&provider_id, input)).await
}
#[tauri::command]
#[specta::specta]
pub async fn delete_ai_provider(
    state: tauri::State<'_, AppState>,
    provider_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| app.delete_ai_provider(&provider_id)).await
}
#[tauri::command]
#[specta::specta]
pub async fn test_ai_provider(
    state: tauri::State<'_, AppState>,
    provider_id: String,
) -> Result<ProviderTestResult, IpcError> {
    run_blocking(state, move |app| app.test_ai_provider(&provider_id)).await
}
#[tauri::command]
#[specta::specta]
pub async fn list_ai_model_routes(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<ModelRouteView>, IpcError> {
    run_blocking(state, |app| app.list_ai_model_routes()).await
}
#[tauri::command]
#[specta::specta]
pub async fn get_ai_model_route(
    state: tauri::State<'_, AppState>,
    route_id: String,
) -> Result<ModelRouteView, IpcError> {
    run_blocking(state, move |app| app.get_ai_model_route(&route_id)).await
}
#[tauri::command]
#[specta::specta]
pub async fn create_ai_model_route(
    state: tauri::State<'_, AppState>,
    input: ModelRouteInput,
) -> Result<ModelRouteView, IpcError> {
    run_blocking(state, move |app| app.create_ai_model_route(input)).await
}
#[tauri::command]
#[specta::specta]
pub async fn update_ai_model_route(
    state: tauri::State<'_, AppState>,
    route_id: String,
    input: ModelRouteInput,
) -> Result<ModelRouteView, IpcError> {
    run_blocking(state, move |app| app.update_ai_model_route(&route_id, input)).await
}
#[tauri::command]
#[specta::specta]
pub async fn delete_ai_model_route(
    state: tauri::State<'_, AppState>,
    route_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| app.delete_ai_model_route(&route_id)).await
}
#[tauri::command]
#[specta::specta]
pub async fn get_script_ai_policy(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<Option<ScriptAiPolicy>, IpcError> {
    run_blocking(state, move |app| app.get_script_ai_policy(&registration_id)).await
}
#[tauri::command]
#[specta::specta]
pub async fn save_script_ai_policy(
    state: tauri::State<'_, AppState>,
    policy: ScriptAiPolicy,
) -> Result<ScriptAiPolicy, IpcError> {
    run_blocking(state, move |app| app.save_script_ai_policy(policy)).await
}
#[tauri::command]
#[specta::specta]
pub async fn delete_script_ai_policy(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| app.delete_script_ai_policy(&registration_id)).await
}
#[tauri::command]
#[specta::specta]
pub async fn list_external_callers(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<ExternalCallerView>, IpcError> {
    run_blocking(state, |app| app.list_external_callers()).await
}
#[tauri::command]
#[specta::specta]
pub async fn get_external_caller(
    state: tauri::State<'_, AppState>,
    caller_id: String,
) -> Result<ExternalCallerView, IpcError> {
    run_blocking(state, move |app| app.get_external_caller(&caller_id)).await
}
#[tauri::command]
#[specta::specta]
pub async fn create_external_caller(
    state: tauri::State<'_, AppState>,
    input: ExternalCallerInput,
) -> Result<CreatedExternalCaller, IpcError> {
    run_blocking(state, move |app| app.create_external_caller(input)).await
}
#[tauri::command]
#[specta::specta]
pub async fn update_external_caller(
    state: tauri::State<'_, AppState>,
    caller_id: String,
    input: ExternalCallerInput,
) -> Result<ExternalCallerView, IpcError> {
    run_blocking(state, move |app| app.update_external_caller(&caller_id, input)).await
}
#[tauri::command]
#[specta::specta]
pub async fn delete_external_caller(
    state: tauri::State<'_, AppState>,
    caller_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| app.delete_external_caller(&caller_id)).await
}
#[tauri::command]
#[specta::specta]
pub async fn set_external_caller_enabled(
    state: tauri::State<'_, AppState>,
    caller_id: String,
    enabled: bool,
) -> Result<ExternalCallerView, IpcError> {
    run_blocking(state, move |app| {
        app.set_external_caller_enabled(&caller_id, enabled)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn rotate_external_caller_token(
    state: tauri::State<'_, AppState>,
    caller_id: String,
) -> Result<CreatedExternalCaller, IpcError> {
    run_blocking(state, move |app| app.rotate_external_caller_token(&caller_id)).await
}
#[tauri::command]
#[specta::specta]
pub async fn revoke_external_caller_token(
    state: tauri::State<'_, AppState>,
    caller_id: String,
) -> Result<ExternalCallerView, IpcError> {
    run_blocking(state, move |app| app.revoke_external_caller_token(&caller_id)).await
}
#[tauri::command]
#[specta::specta]
pub async fn list_caller_script_permissions(
    state: tauri::State<'_, AppState>,
    principal_type: PrincipalType,
    principal_id: String,
) -> Result<Vec<CallerScriptPermission>, IpcError> {
    run_blocking(state, move |app| {
        app.list_caller_script_permissions(principal_type, &principal_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn set_caller_script_permission(
    state: tauri::State<'_, AppState>,
    input: CallerScriptPermissionInput,
) -> Result<CallerScriptPermission, IpcError> {
    run_blocking(state, move |app| app.set_caller_script_permission(input)).await
}
#[tauri::command]
#[specta::specta]
pub async fn delete_caller_script_permission(
    state: tauri::State<'_, AppState>,
    principal_type: PrincipalType,
    principal_id: String,
    registration_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| {
        app.delete_caller_script_permission(principal_type, &principal_id, &registration_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn get_gateway_audit(
    state: tauri::State<'_, AppState>,
    query: Option<GatewayAuditQuery>,
) -> Result<Vec<GatewayAuditRecord>, IpcError> {
    run_blocking(state, move |app| {
        app.get_gateway_audit(query.unwrap_or_default())
    })
    .await
}
