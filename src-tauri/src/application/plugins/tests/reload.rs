use super::common::*;
use crate::application::plugin_kv::{PluginKvErrorCode, PluginKvStore};
use crate::application::plugins::*;
use crate::infrastructure::db::Database;
use serde_json::json;

#[test]
fn hot_reload_switches_metadata_and_kv_atomically_and_requires_confirmation() {
    let db = Database::open_in_memory().unwrap();
    let mut manifest = base_plugin_manifest("home.example.hot", "1.0.0");
    manifest["manifestVersion"] = json!(2);
    manifest["permissions"] = json!(["actions", "storage"]);
    manifest["storageVersion"] = json!(1);
    let pkg = plugin_package("home.example.hot", "1.0.0", &manifest);
    let plugin = register(&db, &pkg);
    let host = PluginHostService::new(&db);
    let kv = PluginKvStore::new(&db);
    kv.set(&plugin.id, "lastQuery", &json!({"q": "hello"}))
        .unwrap();
    let old_generation = host.package_detail(&plugin.id).unwrap().package_generation;
    let old_auth = host
        .package_detail(&plugin.id)
        .unwrap()
        .authorization_revision;
    host.set_slot_enabled(&plugin.id, PluginSlotKind::SidebarPages, "second", false)
        .unwrap();

    // Candidate: version 2, KV migration rename, one sidebar page disabled
    // state must be preserved, new page added, command args unchanged.
    let mut v2 = manifest.clone();
    v2["version"] = json!("2.0.0");
    v2["storageVersion"] = json!(2);
    v2["storageMigrations"] = json!([{"from": 1, "rename": {"lastQuery": "search.lastQuery"}}]);
    v2["contributions"]["sidebarPages"][1]["title"] = json!("Second Renamed");
    v2["contributions"]["sidebarPages"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "id": "third", "title": "Third", "renderer": "declarative", "actionId": "act"
        }));
    pkg.write_manifest(&v2);
    let outcome = host
        .reload_plugin(&PluginReloadRequest {
            registration_id: plugin.id.clone(),
            trust_confirmed: false,
            approve_authorization_changes: false,
            clear_kv_on_downgrade: false,
        })
        .unwrap();
    assert!(outcome.reloaded);
    assert_eq!(outcome.package_generation, old_generation + 1);
    assert_eq!(outcome.kv_version, 2);
    assert_eq!(outcome.authorization_diff.added_slots.len(), 1);
    assert!(!outcome.authorization_diff.requires_confirmation());
    assert_eq!(outcome.permissions, vec!["actions", "storage"]);
    assert!(!outcome
        .enabled_slots
        .is_enabled(PluginSlotKind::SidebarPages, "second"));
    assert!(outcome
        .enabled_slots
        .is_enabled(PluginSlotKind::SidebarPages, "third"));
    assert_eq!(kv.get(&plugin.id, "lastQuery").unwrap(), None);
    assert_eq!(
        kv.get(&plugin.id, "search.lastQuery").unwrap(),
        Some(json!({"q": "hello"}))
    );
    let row_version: i64 = db
        .read_json(
            "SELECT kv_version FROM registered_scripts WHERE id = ?1",
            &[&plugin.id],
        )
        .unwrap()[0]["kv_version"]
        .as_i64()
        .unwrap();
    assert_eq!(row_version, 2);
    assert_eq!(activity_count(&db, "plugin_reloaded"), 1);
    let after_success = host.package_detail(&plugin.id).unwrap();
    assert_eq!(after_success.version.as_deref(), Some("2.0.0"));
    assert_eq!(after_success.authorization_revision, old_auth);
    assert_eq!(after_success.contributions.sidebar_pages.len(), 3);

    // Migration conflict fails the whole switch: metadata and KV stay on v2.
    kv.set(&plugin.id, "occupied", &json!(true)).unwrap();
    let mut v3 = v2.clone();
    v3["version"] = json!("3.0.0");
    v3["storageVersion"] = json!(3);
    v3["storageMigrations"] = json!([
        {"from": 1, "rename": {"lastQuery": "search.lastQuery"}},
        {"from": 2, "rename": {"search.lastQuery": "occupied"}}
    ]);
    pkg.write_manifest(&v3);
    let revision_before = db.current_revision().unwrap();
    let err = host
        .reload_plugin(&PluginReloadRequest {
            registration_id: plugin.id.clone(),
            trust_confirmed: false,
            approve_authorization_changes: false,
            clear_kv_on_downgrade: false,
        })
        .unwrap_err();
    assert_eq!(
        err.code,
        PluginErrorCode::Kv(PluginKvErrorCode::MigrationConflict)
    );
    let after_failure = host.package_detail(&plugin.id).unwrap();
    assert_eq!(after_failure.version.as_deref(), Some("2.0.0"));
    assert_eq!(after_failure.kv_version, 2);
    assert_eq!(after_failure.package_generation, old_generation + 1);
    assert_eq!(db.current_revision().unwrap(), revision_before);
    assert_eq!(
        kv.get(&plugin.id, "search.lastQuery").unwrap(),
        Some(json!({"q": "hello"}))
    );

    // Same-version permission expansion requires explicit approval and
    // does not partially commit without it.
    let mut expand = v2.clone();
    expand["version"] = json!("2.1.0");
    expand["permissions"] = json!(["actions", "storage", "notify"]);
    pkg.write_manifest(&expand);
    let err = host
        .reload_plugin(&PluginReloadRequest {
            registration_id: plugin.id.clone(),
            trust_confirmed: false,
            approve_authorization_changes: false,
            clear_kv_on_downgrade: false,
        })
        .unwrap_err();
    assert_eq!(err.code, PluginErrorCode::AuthorizationConfirmationRequired);
    assert_eq!(
        host.package_detail(&plugin.id).unwrap().version.as_deref(),
        Some("2.0.0")
    );
    assert_eq!(db.current_revision().unwrap(), revision_before);
    let approved = host
        .reload_plugin(&PluginReloadRequest {
            registration_id: plugin.id.clone(),
            trust_confirmed: false,
            approve_authorization_changes: true,
            clear_kv_on_downgrade: false,
        })
        .unwrap();
    assert_eq!(approved.permissions, vec!["actions", "storage", "notify"]);
    assert!(approved.authorization_revision > old_auth);
    assert!(approved
        .authorization_diff
        .added_permissions
        .contains(&"notify".to_string()));

    // Command change still requires code-trust re-confirmation.
    let mut command = expand.clone();
    command["version"] = json!("2.2.0");
    command["actions"][0]["args"] = json!(["--changed"]);
    pkg.write_manifest(&command);
    let err = host
        .reload_plugin(&PluginReloadRequest {
            registration_id: plugin.id.clone(),
            trust_confirmed: false,
            approve_authorization_changes: false,
            clear_kv_on_downgrade: false,
        })
        .unwrap_err();
    assert_eq!(err.code, PluginErrorCode::TrustRequired);
    assert_eq!(
        host.package_detail(&plugin.id).unwrap().version.as_deref(),
        Some("2.1.0")
    );

    // Downgrade requires explicit clear confirmation, never silently wipes KV.
    let mut downgrade = expand.clone();
    downgrade["version"] = json!("1.9.0");
    downgrade["storageVersion"] = json!(1);
    downgrade
        .as_object_mut()
        .unwrap()
        .remove("storageMigrations");
    pkg.write_manifest(&downgrade);
    let err = host
        .reload_plugin(&PluginReloadRequest {
            registration_id: plugin.id.clone(),
            trust_confirmed: true,
            approve_authorization_changes: false,
            clear_kv_on_downgrade: false,
        })
        .unwrap_err();
    assert_eq!(
        err.code,
        PluginErrorCode::Kv(PluginKvErrorCode::DowngradeRequiresClear)
    );
    assert!(kv.get(&plugin.id, "search.lastQuery").unwrap().is_some());
    let cleared = host
        .reload_plugin(&PluginReloadRequest {
            registration_id: plugin.id.clone(),
            trust_confirmed: true,
            approve_authorization_changes: false,
            clear_kv_on_downgrade: true,
        })
        .unwrap();
    assert_eq!(cleared.kv_version, 1);
    assert_eq!(kv.get(&plugin.id, "search.lastQuery").unwrap(), None);
}
