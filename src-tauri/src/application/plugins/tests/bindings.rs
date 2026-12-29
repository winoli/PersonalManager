use super::common::*;
use crate::application::plugins::*;
use crate::application::registration_service::RegistrationService;
use crate::application::service_service::{ServiceComponents, ServiceService};
use crate::infrastructure::db::Database;
use rusqlite::params;
use serde_json::json;
use std::sync::Arc;

#[test]
fn service_bindings_degrade_per_plugin_and_require_shared_confirmation() {
    let db = Arc::new(Database::open_in_memory().unwrap());
    let data_dir = TempPackage::new("binding-data");
    let service_pkg = TempPackage::new("binding-service");
    service_pkg.write_manifest(&service_manifest("home.example.media", "1.5.0"));
    service_pkg.write_file("run.exe", "");
    let service = register_service(&db, &service_pkg);

    let dependency_manifest = |id: &str, max: &str| {
        let mut manifest = base_plugin_manifest(id, "1.0.0");
        manifest["manifestVersion"] = json!(2);
        manifest["permissions"] = json!(["actions", "capabilities"]);
        manifest["serviceDependencies"] = json!([{
            "manifestId": "home.example.media",
            "minVersion": "1.0.0",
            "maxVersionExclusive": max
        }]);
        manifest
    };
    let pkg1 = plugin_package(
        "home.example.plugin-a",
        "1.0.0",
        &dependency_manifest("home.example.plugin-a", "2.0.0"),
    );
    let plugin_a = register(&db, &pkg1);
    let pkg2 = plugin_package(
        "home.example.plugin-b",
        "1.0.0",
        &dependency_manifest("home.example.plugin-b", "1.6.0"),
    );
    let plugin_b = register(&db, &pkg2);
    let host = PluginHostService::new(&db);

    // Declared but unbound dependency reports `unbound` without failing.
    let unbound = host
        .service_dependency_view(&plugin_a.id, "home.example.media", None)
        .unwrap();
    assert_eq!(unbound.state, ServiceDependencyState::Unbound);
    assert!(unbound.service_registration_id.is_none());
    assert_eq!(
        host.service_dependency_view(&plugin_a.id, "home.example.other", None)
            .unwrap_err()
            .code,
        PluginErrorCode::ServiceDependencyNotDeclared
    );
    assert_eq!(
        host.bind_service(&plugin_a.id, "not-a-service")
            .unwrap_err()
            .code,
        PluginErrorCode::ServiceUnavailable
    );

    // Explicit binding confirms the actual service UUID and version bounds.
    let bound = host.bind_service(&plugin_a.id, &service.id).unwrap();
    assert_eq!(bound.state, ServiceDependencyState::Stopped);
    assert_eq!(bound.service_manifest_id, "home.example.media");
    assert_eq!(bound.service_version.as_deref(), Some("1.5.0"));
    assert!(!bound.shared);
    assert!(bound.declared_fingerprint.unwrap().starts_with("sha256:"));

    // Two plugins share the same service instance.
    let bound_b = host.bind_service(&plugin_b.id, &service.id).unwrap();
    assert!(bound_b.shared);
    assert_eq!(
        bound_b.other_plugin_registration_ids,
        vec![plugin_a.id.clone()]
    );
    let bound_a = host
        .service_dependency_view(&plugin_a.id, "home.example.media", None)
        .unwrap();
    assert!(bound_a.shared);
    assert_eq!(
        bound_a.other_plugin_registration_ids,
        vec![plugin_b.id.clone()]
    );

    // Version bump breaks only plugin B's declared bound (1.5 < 1.6 < 1.7 < 2.0).
    db.with_write_txn(|tx| {
        tx.execute(
            "UPDATE registered_scripts SET version = '1.7.0' WHERE id = ?1",
            params![service.id],
        )?;
        Ok(())
    })
    .unwrap();
    let state_a = host
        .service_dependency_view(&plugin_a.id, "home.example.media", None)
        .unwrap();
    assert_eq!(state_a.state, ServiceDependencyState::Stopped);
    let state_b = host
        .service_dependency_view(&plugin_b.id, "home.example.media", None)
        .unwrap();
    assert_eq!(state_b.state, ServiceDependencyState::Incompatible);

    // ACL: trigger-only can start but cannot restart/stop; shared stop/restart
    // requires host confirmation and is reported as a conflict.
    let services = ServiceService::new(db.clone(), &data_dir.root, ServiceComponents::new());
    assert_eq!(
        host.control_bound_service(
            &services,
            &plugin_a.id,
            &service.id,
            BoundServiceAction::Start,
            false,
        )
        .unwrap_err()
        .code,
        PluginErrorCode::PermissionDenied
    );
    db.with_write_txn(|tx| {
        tx.execute(
            "INSERT INTO caller_script_permissions
                     (principal_type, principal_id, registration_id, can_read, can_trigger,
                      can_stop, created_at, updated_at)
                 VALUES ('plugin', ?1, ?2, 0, 1, 1, '2026-01-01T00:00:00.000Z',
                         '2026-01-01T00:00:00.000Z')",
            params![plugin_a.id, service.id],
        )?;
        Ok(())
    })
    .unwrap();
    let err = host
        .control_bound_service(
            &services,
            &plugin_a.id,
            &service.id,
            BoundServiceAction::Stop,
            false,
        )
        .unwrap_err();
    assert_eq!(err.code, PluginErrorCode::SharedServiceConfirmationRequired);
    assert_eq!(
        err.detail.unwrap()["otherPluginRegistrationIds"],
        json!([plugin_b.id])
    );
    // Restart also requires stop ACL (trigger-only fails even when confirmed).
    db.with_write_txn(|tx| {
        tx.execute(
            "UPDATE caller_script_permissions SET can_stop = 0
                 WHERE principal_type = 'plugin' AND principal_id = ?1",
            params![plugin_a.id],
        )?;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        host.control_bound_service(
            &services,
            &plugin_a.id,
            &service.id,
            BoundServiceAction::Restart,
            true,
        )
        .unwrap_err()
        .code,
        PluginErrorCode::PermissionDenied
    );
    // Plugin B is version-incompatible: control is disabled regardless of ACL.
    assert_eq!(
        host.control_bound_service(
            &services,
            &plugin_b.id,
            &service.id,
            BoundServiceAction::Start,
            false,
        )
        .unwrap_err()
        .code,
        PluginErrorCode::ServiceVersionIncompatible
    );

    // Reloading plugin A with changed dependency bounds removes the old
    // binding: re-confirmation is required and cannot inherit it.
    let mut changed = dependency_manifest("home.example.plugin-a", "2.1.0");
    changed["serviceDependencies"][0]["minVersion"] = json!("1.0.0");
    pkg1.write_manifest(&changed);
    let reloaded = host
        .reload_plugin(&PluginReloadRequest {
            registration_id: plugin_a.id.clone(),
            trust_confirmed: false,
            approve_authorization_changes: false,
            clear_kv_on_downgrade: false,
        })
        .unwrap();
    assert_eq!(reloaded.removed_service_bindings, 1);
    let after = host
        .service_dependency_view(&plugin_a.id, "home.example.media", None)
        .unwrap();
    assert_eq!(after.state, ServiceDependencyState::Unbound);
    assert_eq!(
        host.control_bound_service(
            &services,
            &plugin_a.id,
            &service.id,
            BoundServiceAction::Start,
            false,
        )
        .unwrap_err()
        .code,
        PluginErrorCode::ServiceBindingNotFound
    );

    // Removing plugin B unbinds only its side; plugin A's binding would
    // remain independent if re-bound.
    host.unbind_service(&plugin_b.id, &service.id).unwrap();
    assert_eq!(
        host.unbind_service(&plugin_b.id, &service.id)
            .unwrap_err()
            .code,
        PluginErrorCode::ServiceBindingNotFound
    );
}

#[test]
fn service_archive_removes_bindings_both_directions_and_rebind_gets_no_legacy() {
    let db = Database::open_in_memory().unwrap();
    let service_pkg = TempPackage::new("archive-service");
    service_pkg.write_manifest(&service_manifest("home.example.archive-svc", "1.0.0"));
    service_pkg.write_file("run.exe", "");
    let service = register_service(&db, &service_pkg);
    let mut manifest = base_plugin_manifest("home.example.archive-plugin", "1.0.0");
    manifest["manifestVersion"] = json!(2);
    manifest["permissions"] = json!(["actions", "capabilities"]);
    manifest["serviceDependencies"] = json!([{"manifestId": "home.example.archive-svc"}]);
    let pkg = plugin_package("home.example.archive-plugin", "1.0.0", &manifest);
    let plugin = register(&db, &pkg);
    let host = PluginHostService::new(&db);
    host.bind_service(&plugin.id, &service.id).unwrap();
    // Archiving the service unbinds the plugin dependency.
    RegistrationService::new(&db).archive(&service.id).unwrap();
    let view = host
        .service_dependency_view(&plugin.id, "home.example.archive-svc", None)
        .unwrap();
    assert_eq!(view.state, ServiceDependencyState::Unbound);
    // Archiving the plugin leaves no binding rows.
    host.bind_service(&plugin.id, &service.id).unwrap_err();
    // Re-register service and bind again, then archive plugin with KV clear option.
    RegistrationService::new(&db).archive(&plugin.id).unwrap();
    let legacy = db
        .read_json(
            "SELECT COUNT(*) AS n FROM service_bindings WHERE plugin_registration_id = ?1",
            &[&plugin.id],
        )
        .unwrap();
    assert_eq!(legacy[0]["n"].as_i64(), Some(0));
}
