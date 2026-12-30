//! Plugin capability facade and plugin service binding commands.

use crate::application::ai_gateway::{GatewayCapability, PrincipalType};
use crate::application::capabilities::{CapabilityCaller, CapabilityTarget, TaskRunReceipt};
use crate::application::plugins::{
    BoundServiceAction, PluginContributionsForTarget, PluginErrorCode, PluginHostService,
    PluginThemeCatalog, ServiceBindingView,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::super::error::{plugin_bridge_invalid_argument, IpcError};
use super::super::services::ServiceActionSnapshot;
use super::super::state::{run_blocking, AppState};

/// `window.pm.capabilities.serviceDependency` DTO (PMSP §6.2 / §29).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PluginServiceDependency {
    pub manifest_id: String,
    pub state: String,
    pub registration_id: Option<String>,
    pub version: Option<String>,
    pub session_id: Option<String>,
    pub url: Option<String>,
}

impl AppState {
    // -- window.pm capabilities facade (PMSP §6.2 / doc/03 §28–§30) --------

    fn plugin_capability_caller(&self, registration_id: &str) -> Result<CapabilityCaller, IpcError> {
        self.lifecycle
            .capabilities()
            .plugin_caller(registration_id)
            .map_err(IpcError::from)
    }

    pub fn list_plugin_capability_targets(
        &self,
        registration_id: &str,
    ) -> Result<Vec<CapabilityTarget>, IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .targets(&caller)
            .map_err(IpcError::from)
    }

    pub fn get_plugin_capability_task_status(
        &self,
        registration_id: &str,
        target_registration_id: &str,
    ) -> Result<CapabilityTarget, IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .task_status(&caller, target_registration_id)
            .map_err(IpcError::from)
    }

    pub fn run_plugin_capability_task(
        &self,
        registration_id: &str,
        target_registration_id: &str,
        inputs: Option<Map<String, Value>>,
        idempotency_key: Option<&str>,
    ) -> Result<TaskRunReceipt, IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .run_task(&caller, target_registration_id, inputs, idempotency_key)
            .map_err(IpcError::from)
    }

    pub fn get_plugin_capability_request(
        &self,
        registration_id: &str,
        request_id: &str,
    ) -> Result<Value, IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .get_request(&caller, request_id)
            .map_err(IpcError::from)
    }

    pub fn cancel_plugin_capability_request(
        &self,
        registration_id: &str,
        request_id: &str,
    ) -> Result<Value, IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .cancel_request(&caller, request_id)
            .map_err(IpcError::from)
    }

    pub fn get_plugin_capability_execution(
        &self,
        registration_id: &str,
        execution_id: &str,
    ) -> Result<Value, IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .get_execution(&caller, execution_id)
            .map_err(IpcError::from)
    }

    pub fn get_plugin_capability_execution_result(
        &self,
        registration_id: &str,
        execution_id: &str,
        cursor: Option<&str>,
    ) -> Result<Value, IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .get_execution_result(&caller, execution_id, cursor)
            .map_err(IpcError::from)
    }

    pub fn get_plugin_capability_artifacts(
        &self,
        registration_id: &str,
        execution_id: &str,
        cursor: Option<&str>,
    ) -> Result<Value, IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .get_artifacts(&caller, execution_id, cursor)
            .map_err(IpcError::from)
    }

    pub fn stop_plugin_capability_execution(
        &self,
        registration_id: &str,
        execution_id: &str,
    ) -> Result<(), IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .stop_execution(&caller, execution_id)
            .map_err(IpcError::from)?;
        Ok(())
    }

    pub fn get_plugin_capability_service_status(
        &self,
        registration_id: &str,
        target_registration_id: &str,
    ) -> Result<Value, IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .service_status(&caller, target_registration_id)
            .map_err(IpcError::from)
    }

    pub fn get_plugin_capability_service_dependency(
        &self,
        registration_id: &str,
        manifest_id: &str,
    ) -> Result<PluginServiceDependency, IpcError> {
        let capabilities = self.lifecycle.capabilities();
        let caller = capabilities
            .plugin_caller(registration_id)
            .map_err(IpcError::from)?;
        if manifest_id.trim().is_empty() {
            return Err(plugin_bridge_invalid_argument(
                "manifestId must be a non-empty string",
            ));
        }
        let db = self.lifecycle.database();
        let services = self.lifecycle.service_service();
        let view = PluginHostService::new(&db)
            .service_dependency_view(registration_id, manifest_id, Some(&services))
            .map_err(|error| {
                if error.code == PluginErrorCode::ServiceDependencyNotDeclared {
                    plugin_bridge_invalid_argument(
                        "service dependency is not declared by this plugin",
                    )
                } else {
                    IpcError::from(error)
                }
            })?;
        let can_read = match &view.service_registration_id {
            Some(service_registration_id) => capabilities
                .ai_gateway()
                .has_script_permission(
                    PrincipalType::Plugin,
                    &caller.caller_id,
                    service_registration_id,
                    GatewayCapability::Read,
                )
                .map_err(IpcError::from)?,
            None => false,
        };
        if !can_read || view.service_registration_id.is_none() {
            return Ok(PluginServiceDependency {
                manifest_id: manifest_id.to_string(),
                state: "unbound".to_string(),
                registration_id: None,
                version: None,
                session_id: None,
                url: None,
            });
        }
        let state = match serde_json::to_value(view.state) {
            Ok(Value::String(state)) => state,
            _ => "unbound".to_string(),
        };
        Ok(PluginServiceDependency {
            manifest_id: view.service_manifest_id,
            state,
            registration_id: view.service_registration_id,
            version: view.service_version,
            session_id: view.session_id,
            url: view.url,
        })
    }

    pub fn start_plugin_capability_service(
        &self,
        registration_id: &str,
        target_registration_id: &str,
    ) -> Result<(), IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .service_start(&caller, target_registration_id)
            .map_err(IpcError::from)?;
        Ok(())
    }

    pub fn restart_plugin_capability_service(
        &self,
        registration_id: &str,
        target_registration_id: &str,
    ) -> Result<(), IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .service_restart(&caller, target_registration_id)
            .map_err(IpcError::from)?;
        Ok(())
    }

    pub fn stop_plugin_capability_service(
        &self,
        registration_id: &str,
        target_registration_id: &str,
    ) -> Result<(), IpcError> {
        let caller = self.plugin_capability_caller(registration_id)?;
        self.lifecycle
            .capabilities()
            .service_stop(&caller, target_registration_id)
            .map_err(IpcError::from)?;
        Ok(())
    }

    pub fn get_plugin_theme_catalog(&self) -> Result<PluginThemeCatalog, IpcError> {
        let db = self.lifecycle.database();
        PluginHostService::new(&db)
            .theme_catalog()
            .map_err(Into::into)
    }

    pub fn get_plugin_contributions(
        &self,
        registration_id: &str,
    ) -> Result<PluginContributionsForTarget, IpcError> {
        let db = self.lifecycle.database();
        PluginHostService::new(&db)
            .contributions_for_target(registration_id)
            .map_err(Into::into)
    }

    pub fn list_plugin_service_dependencies(
        &self,
        registration_id: &str,
    ) -> Result<Vec<ServiceBindingView>, IpcError> {
        let db = self.lifecycle.database();
        let services = self.lifecycle.service_service();
        PluginHostService::new(&db)
            .list_service_dependencies(registration_id, Some(&services))
            .map_err(Into::into)
    }

    pub fn bind_plugin_service(
        &self,
        registration_id: &str,
        service_registration_id: &str,
    ) -> Result<ServiceBindingView, IpcError> {
        let db = self.lifecycle.database();
        PluginHostService::new(&db)
            .bind_service(registration_id, service_registration_id)
            .map_err(Into::into)
    }

    pub fn unbind_plugin_service(
        &self,
        registration_id: &str,
        service_registration_id: &str,
    ) -> Result<(), IpcError> {
        let db = self.lifecycle.database();
        PluginHostService::new(&db)
            .unbind_service(registration_id, service_registration_id)
            .map_err(Into::into)
    }

    pub fn control_plugin_service(
        &self,
        registration_id: &str,
        service_registration_id: &str,
        action: BoundServiceAction,
        confirmed: bool,
    ) -> Result<ServiceActionSnapshot, IpcError> {
        let db = self.lifecycle.database();
        let services = self.lifecycle.service_service();
        let snapshot = PluginHostService::new(&db)
            .control_bound_service(
                &services,
                registration_id,
                service_registration_id,
                action,
                confirmed,
            )
            .map_err(IpcError::from)?;
        let revision = db.current_revision().map_err(IpcError::from)?;
        Ok(ServiceActionSnapshot::from_snapshot(
            service_registration_id,
            snapshot,
            revision,
        ))
    }
}
#[tauri::command]
#[specta::specta]
pub async fn list_plugin_capability_targets(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<Vec<CapabilityTarget>, IpcError> {
    run_blocking(state, move |app| {
        app.list_plugin_capability_targets(&registration_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn get_plugin_capability_task_status(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    target_registration_id: String,
) -> Result<CapabilityTarget, IpcError> {
    run_blocking(state, move |app| {
        app.get_plugin_capability_task_status(&registration_id, &target_registration_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn run_plugin_capability_task(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    target_registration_id: String,
    inputs: Option<Map<String, Value>>,
    idempotency_key: Option<String>,
) -> Result<TaskRunReceipt, IpcError> {
    run_blocking(state, move |app| {
        app.run_plugin_capability_task(
            &registration_id,
            &target_registration_id,
            inputs,
            idempotency_key.as_deref(),
        )
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn get_plugin_capability_request(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    request_id: String,
) -> Result<Value, IpcError> {
    run_blocking(state, move |app| {
        app.get_plugin_capability_request(&registration_id, &request_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn cancel_plugin_capability_request(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    request_id: String,
) -> Result<Value, IpcError> {
    run_blocking(state, move |app| {
        app.cancel_plugin_capability_request(&registration_id, &request_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn get_plugin_capability_execution(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    execution_id: String,
) -> Result<Value, IpcError> {
    run_blocking(state, move |app| {
        app.get_plugin_capability_execution(&registration_id, &execution_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn get_plugin_capability_execution_result(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    execution_id: String,
    cursor: Option<String>,
) -> Result<Value, IpcError> {
    run_blocking(state, move |app| {
        app.get_plugin_capability_execution_result(
            &registration_id,
            &execution_id,
            cursor.as_deref(),
        )
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn get_plugin_capability_artifacts(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    execution_id: String,
    cursor: Option<String>,
) -> Result<Value, IpcError> {
    run_blocking(state, move |app| {
        app.get_plugin_capability_artifacts(&registration_id, &execution_id, cursor.as_deref())
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn stop_plugin_capability_execution(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    execution_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| {
        app.stop_plugin_capability_execution(&registration_id, &execution_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn get_plugin_capability_service_status(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    target_registration_id: String,
) -> Result<Value, IpcError> {
    run_blocking(state, move |app| {
        app.get_plugin_capability_service_status(&registration_id, &target_registration_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn get_plugin_capability_service_dependency(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    manifest_id: String,
) -> Result<PluginServiceDependency, IpcError> {
    run_blocking(state, move |app| {
        app.get_plugin_capability_service_dependency(&registration_id, &manifest_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn start_plugin_capability_service(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    target_registration_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| {
        app.start_plugin_capability_service(&registration_id, &target_registration_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn restart_plugin_capability_service(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    target_registration_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| {
        app.restart_plugin_capability_service(&registration_id, &target_registration_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn stop_plugin_capability_service(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    target_registration_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| {
        app.stop_plugin_capability_service(&registration_id, &target_registration_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn get_plugin_theme_catalog(
    state: tauri::State<'_, AppState>,
) -> Result<PluginThemeCatalog, IpcError> {
    run_blocking(state, move |app| app.get_plugin_theme_catalog()).await
}
#[tauri::command]
#[specta::specta]
pub async fn get_plugin_contributions(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<PluginContributionsForTarget, IpcError> {
    run_blocking(state, move |app| {
        app.get_plugin_contributions(&registration_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn list_plugin_service_dependencies(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<Vec<ServiceBindingView>, IpcError> {
    run_blocking(state, move |app| {
        app.list_plugin_service_dependencies(&registration_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn bind_plugin_service(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    service_registration_id: String,
) -> Result<ServiceBindingView, IpcError> {
    run_blocking(state, move |app| {
        app.bind_plugin_service(&registration_id, &service_registration_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn unbind_plugin_service(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    service_registration_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| {
        app.unbind_plugin_service(&registration_id, &service_registration_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn control_plugin_service(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    service_registration_id: String,
    action: BoundServiceAction,
    confirmed: bool,
) -> Result<ServiceActionSnapshot, IpcError> {
    run_blocking(state, move |app| {
        app.control_plugin_service(
            &registration_id,
            &service_registration_id,
            action,
            confirmed,
        )
    })
    .await
}
