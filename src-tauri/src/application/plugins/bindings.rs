use super::rows::{load_row_conn, require_live_row, row_flag, row_opt_text, row_text};
use super::service_dependency_fingerprint;
use super::*;
use crate::application::registration_service::{insert_activity, now_rfc3339, RegistrationService};
use crate::application::service_service::{ServiceError, ServiceErrorCode};
use crate::domain::service_state::ServiceState;
use crate::infrastructure::db::{Database, DbError};
use crate::runtime::service_supervisor::{ServiceSnapshot, ServiceTrigger};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Service bindings + degraded dependency states
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum ServiceDependencyState {
    Unbound,
    Incompatible,
    Unavailable,
    Stopped,
    Starting,
    RunningNotReady,
    Ready,
    WaitingRestart,
    Stopping,
    StartFailed,
    Crashed,
    RestartFailed,
}

fn service_state_wire(state: ServiceState) -> ServiceDependencyState {
    match state {
        ServiceState::Stopped => ServiceDependencyState::Stopped,
        ServiceState::Starting => ServiceDependencyState::Starting,
        ServiceState::Ready => ServiceDependencyState::Ready,
        ServiceState::RunningNotReady => ServiceDependencyState::RunningNotReady,
        ServiceState::StartFailed => ServiceDependencyState::StartFailed,
        ServiceState::Crashed => ServiceDependencyState::Crashed,
        ServiceState::WaitingRestart => ServiceDependencyState::WaitingRestart,
        ServiceState::Stopping => ServiceDependencyState::Stopping,
        ServiceState::RestartFailed => ServiceDependencyState::RestartFailed,
    }
}

fn service_state_from_wire(raw: &str) -> ServiceDependencyState {
    match raw {
        "starting" => ServiceDependencyState::Starting,
        "ready" => ServiceDependencyState::Ready,
        "running_not_ready" => ServiceDependencyState::RunningNotReady,
        "start_failed" => ServiceDependencyState::StartFailed,
        "crashed" => ServiceDependencyState::Crashed,
        "waiting_restart" => ServiceDependencyState::WaitingRestart,
        "stopping" => ServiceDependencyState::Stopping,
        "restart_failed" => ServiceDependencyState::RestartFailed,
        _ => ServiceDependencyState::Stopped,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ServiceBindingView {
    pub id: Option<String>,
    pub plugin_registration_id: String,
    pub service_registration_id: Option<String>,
    pub service_manifest_id: String,
    pub declared_fingerprint: Option<String>,
    pub min_version: Option<String>,
    pub max_version_exclusive: Option<String>,
    pub state: ServiceDependencyState,
    pub service_version: Option<String>,
    pub session_id: Option<String>,
    pub url: Option<String>,
    pub shared: bool,
    pub other_plugin_registration_ids: Vec<String>,
    pub created_at: Option<String>,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum BoundServiceAction {
    Start,
    Stop,
    Restart,
}

fn parse_strict_version(raw: &str) -> Option<(u64, u64, u64)> {
    let mut parts = raw.split('.');
    let mut out = [0u64; 3];
    for slot in &mut out {
        let part = parts.next()?;
        if part.is_empty()
            || !part.bytes().all(|b| b.is_ascii_digit())
            || (part.len() > 1 && part.starts_with('0'))
        {
            return None;
        }
        *slot = part.parse().ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some((out[0], out[1], out[2]))
}

fn version_matches_bounds(
    version: &str,
    min_version: Option<&str>,
    max_version_exclusive: Option<&str>,
) -> bool {
    if min_version.is_none() && max_version_exclusive.is_none() {
        return true;
    }
    let Some(parsed) = parse_strict_version(version) else {
        return false;
    };
    if let Some(min) = min_version {
        let Some(min) = parse_strict_version(min) else {
            return false;
        };
        if parsed < min {
            return false;
        }
    }
    if let Some(max) = max_version_exclusive {
        let Some(max) = parse_strict_version(max) else {
            return false;
        };
        if parsed >= max {
            return false;
        }
    }
    true
}

#[derive(Debug, Clone)]
struct ServiceTargetRow {
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    id: String,
    manifest_id: String,
    version: Option<String>,
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    path: String,
    kind: String,
    removed_at: Option<String>,
}

fn load_service_target(
    db: &Database,
    service_id: &str,
) -> Result<Option<ServiceTargetRow>, PluginError> {
    let rows = db
        .read_json(
            "SELECT id, manifest_id, version, path, kind, removed_at
             FROM registered_scripts WHERE id = ?1",
            &[&service_id],
        )
        .map_err(PluginError::storage)?;
    Ok(rows.first().map(|row| ServiceTargetRow {
        id: row_text(row, "id"),
        manifest_id: row_text(row, "manifest_id"),
        version: row_opt_text(row, "version"),
        path: row_text(row, "path"),
        kind: row_text(row, "kind"),
        removed_at: row_opt_text(row, "removed_at"),
    }))
}

#[derive(Debug, Clone)]
struct BindingRecord {
    id: String,
    service_registration_id: String,
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    service_manifest_id: String,
    declared_fingerprint: Option<String>,
    min_version: Option<String>,
    max_version_exclusive: Option<String>,
    created_at: Option<String>,
    updated_at: Option<String>,
}

fn load_binding_for_manifest(
    db: &Database,
    plugin_registration_id: &str,
    service_manifest_id: &str,
) -> Result<Option<BindingRecord>, PluginError> {
    let rows = db
        .read_json(
            "SELECT id, service_registration_id, service_manifest_id, declared_fingerprint,
                    min_version, max_version_exclusive, created_at, updated_at
             FROM service_bindings
             WHERE plugin_registration_id = ?1 AND service_manifest_id = ?2
             ORDER BY updated_at DESC, id DESC LIMIT 1",
            &[&plugin_registration_id, &service_manifest_id],
        )
        .map_err(PluginError::storage)?;
    Ok(rows.first().map(|row| BindingRecord {
        id: row_text(row, "id"),
        service_registration_id: row_text(row, "service_registration_id"),
        service_manifest_id: row_text(row, "service_manifest_id"),
        declared_fingerprint: row_opt_text(row, "declared_fingerprint"),
        min_version: row_opt_text(row, "min_version"),
        max_version_exclusive: row_opt_text(row, "max_version_exclusive"),
        created_at: row_opt_text(row, "created_at"),
        updated_at: row_opt_text(row, "updated_at"),
    }))
}

fn binding_shared_info(
    db: &Database,
    service_registration_id: &str,
    plugin_registration_id: &str,
) -> Result<(bool, Vec<String>), PluginError> {
    let rows = db
        .read_json(
            "SELECT plugin_registration_id FROM service_bindings
             WHERE service_registration_id = ?1
             ORDER BY plugin_registration_id",
            &[&service_registration_id],
        )
        .map_err(PluginError::storage)?;
    let mut all: Vec<String> = rows
        .iter()
        .map(|row| row_text(row, "plugin_registration_id"))
        .collect();
    all.sort();
    all.dedup();
    let shared =
        all.len() > 1 || all.iter().any(|id| id != plugin_registration_id) && all.len() > 1;
    let others: Vec<String> = all
        .into_iter()
        .filter(|id| id != plugin_registration_id)
        .collect();
    let shared = shared || !others.is_empty();
    Ok((shared, others))
}

impl<'a> PluginHostService<'a> {
    pub fn list_service_dependencies(
        &self,
        plugin_registration_id: &str,
        services: Option<&crate::application::service_service::ServiceService>,
    ) -> Result<Vec<ServiceBindingView>, PluginError> {
        let row = require_live_row(self.db, plugin_registration_id)?;
        let manifest = row.manifest()?;
        let mut views = Vec::new();
        for dep in &manifest.service_dependencies {
            views.push(self.service_dependency_view(
                plugin_registration_id,
                &dep.manifest_id,
                services,
            )?);
        }
        Ok(views)
    }

    pub fn service_dependency_view(
        &self,
        plugin_registration_id: &str,
        service_manifest_id: &str,
        services: Option<&crate::application::service_service::ServiceService>,
    ) -> Result<ServiceBindingView, PluginError> {
        let row = require_live_row(self.db, plugin_registration_id)?;
        let manifest = row.manifest()?;
        let Some(dep) = manifest
            .service_dependencies
            .iter()
            .find(|dep| dep.manifest_id == service_manifest_id)
        else {
            return Err(PluginError::new(
                PluginErrorCode::ServiceDependencyNotDeclared,
                format!(
                    "service dependency `{service_manifest_id}` is not declared by this plugin"
                ),
            ));
        };
        let Some(binding) =
            load_binding_for_manifest(self.db, plugin_registration_id, service_manifest_id)?
        else {
            return Ok(ServiceBindingView {
                id: None,
                plugin_registration_id: plugin_registration_id.to_string(),
                service_registration_id: None,
                service_manifest_id: service_manifest_id.to_string(),
                declared_fingerprint: Some(service_dependency_fingerprint(
                    service_manifest_id,
                    dep.min_version.as_deref(),
                    dep.max_version_exclusive.as_deref(),
                )),
                min_version: dep.min_version.clone(),
                max_version_exclusive: dep.max_version_exclusive.clone(),
                state: ServiceDependencyState::Unbound,
                service_version: None,
                session_id: None,
                url: None,
                shared: false,
                other_plugin_registration_ids: Vec::new(),
                created_at: None,
                updated_at: None,
            });
        };
        let (shared, others) = binding_shared_info(
            self.db,
            &binding.service_registration_id,
            plugin_registration_id,
        )?;
        let mut view = ServiceBindingView {
            id: Some(binding.id.clone()),
            plugin_registration_id: plugin_registration_id.to_string(),
            service_registration_id: Some(binding.service_registration_id.clone()),
            service_manifest_id: service_manifest_id.to_string(),
            declared_fingerprint: binding.declared_fingerprint.clone(),
            min_version: binding.min_version.clone(),
            max_version_exclusive: binding.max_version_exclusive.clone(),
            state: ServiceDependencyState::Unbound,
            service_version: None,
            session_id: None,
            url: None,
            shared,
            other_plugin_registration_ids: others,
            created_at: binding.created_at.clone(),
            updated_at: binding.updated_at.clone(),
        };
        let target = match load_service_target(self.db, &binding.service_registration_id)? {
            Some(target) if target.removed_at.is_none() && target.kind == "service" => target,
            _ => {
                view.state = ServiceDependencyState::Unavailable;
                return Ok(view);
            }
        };
        view.service_version = target.version.clone();
        let compatible = target.version.as_deref().is_some_and(|version| {
            version_matches_bounds(
                version,
                dep.min_version.as_deref(),
                dep.max_version_exclusive.as_deref(),
            )
        });
        if !compatible {
            view.state = ServiceDependencyState::Incompatible;
            return Ok(view);
        }
        let snapshot: Option<ServiceSnapshot> = services.and_then(|services| {
            services
                .snapshot(&binding.service_registration_id)
                .ok()
                .flatten()
        });
        if let Some(snapshot) = snapshot {
            view.state = service_state_wire(snapshot.state);
            view.session_id = snapshot.session_id.clone();
            if snapshot.state == ServiceState::Ready {
                if let Some(ready) = &snapshot.ready {
                    view.url = Some(ready.url.clone());
                }
            }
            return Ok(view);
        }
        // No live supervisor in this process: project the latest persisted
        // session state (a never-started service is simply stopped).
        let rows = self
            .db
            .read_json(
                "SELECT s.id AS session_id, s.state AS state
                 FROM service_sessions s
                 JOIN service_definitions d ON d.id = s.service_id
                 WHERE d.registration_id = ?1
                 ORDER BY s.started_at DESC, s.created_at DESC, s.id DESC LIMIT 1",
                &[&binding.service_registration_id],
            )
            .map_err(PluginError::storage)?;
        if let Some(row) = rows.first() {
            view.state = service_state_from_wire(&row_text(row, "state"));
            view.session_id = Some(row_text(row, "session_id"));
        } else {
            view.state = ServiceDependencyState::Stopped;
        }
        Ok(view)
    }

    pub fn bind_service(
        &self,
        plugin_registration_id: &str,
        service_registration_id: &str,
    ) -> Result<ServiceBindingView, PluginError> {
        let row = require_live_row(self.db, plugin_registration_id)?;
        let manifest = row.manifest()?;
        if !row
            .permissions(&manifest)
            .iter()
            .any(|p| p == "capabilities")
        {
            return Err(PluginError::new(
                PluginErrorCode::PermissionRequired,
                "binding a service requires the `capabilities` permission",
            ));
        }
        let target = load_service_target(self.db, service_registration_id)?.ok_or_else(|| {
            PluginError::new(
                PluginErrorCode::ServiceUnavailable,
                format!("service registration `{service_registration_id}` was not found"),
            )
        })?;
        if target.removed_at.is_some() || target.kind != "service" {
            return Err(PluginError::new(
                PluginErrorCode::ServiceUnavailable,
                "target registration is not a live service",
            ));
        }
        let Some(dep) = manifest
            .service_dependencies
            .iter()
            .find(|dep| dep.manifest_id == target.manifest_id)
        else {
            return Err(PluginError::new(
                PluginErrorCode::ServiceDependencyNotDeclared,
                format!(
                    "service `{}` is not declared in serviceDependencies",
                    target.manifest_id
                ),
            ));
        };
        let compatible = target.version.as_deref().is_some_and(|version| {
            version_matches_bounds(
                version,
                dep.min_version.as_deref(),
                dep.max_version_exclusive.as_deref(),
            )
        });
        if !compatible {
            return Err(PluginError::new(
                PluginErrorCode::ServiceVersionIncompatible,
                format!(
                    "service version `{}` does not satisfy the declared dependency bounds",
                    target.version.as_deref().unwrap_or("<none>")
                ),
            ));
        }
        let fingerprint = service_dependency_fingerprint(
            &dep.manifest_id,
            dep.min_version.as_deref(),
            dep.max_version_exclusive.as_deref(),
        );
        let plugin = RegistrationService::new(self.db);
        let mut captured: Option<PluginError> = None;
        let result = plugin.write_txn(|tx| {
            let current = match load_row_conn(tx, plugin_registration_id) {
                Ok(Some(row)) if row.removed_at.is_none() => row,
                _ => {
                    let error = PluginError::new(
                        PluginErrorCode::RegistrationNotFound,
                        format!("plugin registration `{plugin_registration_id}` was not found"),
                    );
                    captured = Some(error.clone());
                    return Err(RegistrationError::new(
                        RegistrationErrorCode::RegistrationNotFound,
                        error.message,
                    ));
                }
            };
            let ts = now_rfc3339();
            tx.execute(
                "DELETE FROM service_bindings
                 WHERE plugin_registration_id = ?1 AND service_manifest_id = ?2",
                params![plugin_registration_id, target.manifest_id],
            )
            .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
            tx.execute(
                "INSERT INTO service_bindings
                     (id, plugin_registration_id, service_registration_id, service_manifest_id,
                      declared_fingerprint, min_version, max_version_exclusive,
                      created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
                params![
                    Uuid::now_v7().to_string(),
                    plugin_registration_id,
                    service_registration_id,
                    target.manifest_id,
                    fingerprint,
                    dep.min_version,
                    dep.max_version_exclusive,
                    ts
                ],
            )
            .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
            insert_activity(
                tx,
                "plugin",
                plugin_registration_id,
                "plugin_service_bound",
                &format!("Plugin bound to service `{}`", target.manifest_id),
                Some(&json!({
                    "serviceRegistrationId": service_registration_id,
                    "serviceManifestId": target.manifest_id,
                    "previousBinding": current.authorization_revision,
                })),
                &ts,
            )
            .map_err(RegistrationError::storage)?;
            Ok(())
        });
        match result {
            Ok(()) => {}
            Err(error) => {
                return Err(match captured {
                    Some(error) => error,
                    None => PluginError::from_registration(error),
                })
            }
        }
        self.service_dependency_view(plugin_registration_id, &target.manifest_id, None)
    }

    pub fn unbind_service(
        &self,
        plugin_registration_id: &str,
        service_registration_id: &str,
    ) -> Result<(), PluginError> {
        let _ = require_live_row(self.db, plugin_registration_id)?;
        let plugin = RegistrationService::new(self.db);
        let mut captured: Option<PluginError> = None;
        let result = plugin.write_txn(|tx| {
            let deleted = tx
                .execute(
                    "DELETE FROM service_bindings
                     WHERE plugin_registration_id = ?1 AND service_registration_id = ?2",
                    params![plugin_registration_id, service_registration_id],
                )
                .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
            if deleted == 0 {
                let error = PluginError::new(
                    PluginErrorCode::ServiceBindingNotFound,
                    "service binding was not found",
                );
                captured = Some(error.clone());
                return Err(RegistrationError::new(
                    RegistrationErrorCode::RegistrationNotFound,
                    error.message,
                ));
            }
            let ts = now_rfc3339();
            insert_activity(
                tx,
                "plugin",
                plugin_registration_id,
                "plugin_service_unbound",
                "Plugin service binding removed",
                Some(&json!({"serviceRegistrationId": service_registration_id})),
                &ts,
            )
            .map_err(RegistrationError::storage)?;
            Ok(())
        });
        match result {
            Ok(()) => Ok(()),
            Err(error) => Err(match captured {
                Some(error) => error,
                None => PluginError::from_registration(error),
            }),
        }
    }

    pub fn control_bound_service(
        &self,
        services: &crate::application::service_service::ServiceService,
        plugin_registration_id: &str,
        service_registration_id: &str,
        action: BoundServiceAction,
        confirmed: bool,
    ) -> Result<ServiceSnapshot, PluginError> {
        let row = require_live_row(self.db, plugin_registration_id)?;
        let manifest = row.manifest()?;
        let target = load_service_target(self.db, service_registration_id)?.ok_or_else(|| {
            PluginError::new(
                PluginErrorCode::ServiceUnavailable,
                "service registration was not found",
            )
        })?;
        if target.removed_at.is_some() || target.kind != "service" {
            return Err(PluginError::new(
                PluginErrorCode::ServiceUnavailable,
                "target registration is not a live service",
            ));
        }
        let Some(dep) = manifest
            .service_dependencies
            .iter()
            .find(|dep| dep.manifest_id == target.manifest_id)
        else {
            return Err(PluginError::new(
                PluginErrorCode::ServiceDependencyNotDeclared,
                "service is not declared by this plugin",
            ));
        };
        let Some(binding) =
            load_binding_for_manifest(self.db, plugin_registration_id, &target.manifest_id)?
        else {
            return Err(PluginError::new(
                PluginErrorCode::ServiceBindingNotFound,
                "plugin is not bound to this service",
            ));
        };
        if binding.service_registration_id != service_registration_id {
            return Err(PluginError::new(
                PluginErrorCode::ServiceBindingNotFound,
                "plugin is bound to a different service registration UUID",
            ));
        }
        let compatible = target.version.as_deref().is_some_and(|version| {
            version_matches_bounds(
                version,
                dep.min_version.as_deref(),
                dep.max_version_exclusive.as_deref(),
            )
        });
        if !compatible {
            return Err(PluginError::new(
                PluginErrorCode::ServiceVersionIncompatible,
                "bound service version is incompatible; control is disabled",
            ));
        }
        let acl_rows = self
            .db
            .read_json(
                "SELECT can_read, can_trigger, can_stop FROM caller_script_permissions
                 WHERE principal_type = 'plugin' AND principal_id = ?1
                   AND registration_id = ?2",
                &[&plugin_registration_id, &service_registration_id],
            )
            .map_err(PluginError::storage)?;
        let (can_trigger, can_stop) = acl_rows.first().map_or((false, false), |row| {
            (row_flag(row, "can_trigger"), row_flag(row, "can_stop"))
        });
        let permitted = match action {
            BoundServiceAction::Start => can_trigger,
            BoundServiceAction::Stop => can_stop,
            BoundServiceAction::Restart => can_trigger && can_stop,
        };
        if !permitted {
            return Err(PluginError::new(
                PluginErrorCode::PermissionDenied,
                "plugin lacks the required ACL grant for this service control action",
            ));
        }
        if matches!(
            action,
            BoundServiceAction::Stop | BoundServiceAction::Restart
        ) {
            let (shared, others) =
                binding_shared_info(self.db, service_registration_id, plugin_registration_id)?;
            if shared && !confirmed {
                return Err(PluginError::new(
                    PluginErrorCode::SharedServiceConfirmationRequired,
                    "stopping/restarting a shared service requires host confirmation",
                )
                .with_detail(json!({"otherPluginRegistrationIds": others})));
            }
        }
        let trigger = ServiceTrigger::Plugin {
            plugin_id: plugin_registration_id.to_string(),
            plugin_name: row.name.clone(),
        };
        let result = match action {
            BoundServiceAction::Start => services.start(service_registration_id, trigger),
            BoundServiceAction::Stop => services.stop(service_registration_id),
            BoundServiceAction::Restart => services.restart(service_registration_id),
        };
        result.map_err(plugin_error_from_service_error)
    }
}

fn plugin_error_from_service_error(error: ServiceError) -> PluginError {
    let code = match error.code {
        ServiceErrorCode::InvalidArgument => PluginErrorCode::InvalidArgument,
        ServiceErrorCode::TargetNotFound => PluginErrorCode::ServiceUnavailable,
        ServiceErrorCode::TargetUnavailable => PluginErrorCode::ServiceUnavailable,
        ServiceErrorCode::Conflict | ServiceErrorCode::RestartAcceptedPendingConfirmation => {
            PluginErrorCode::Conflict
        }
        ServiceErrorCode::Storage => PluginErrorCode::Storage,
        ServiceErrorCode::Internal => PluginErrorCode::Unavailable,
    };
    PluginError::new(code, error.message)
}
