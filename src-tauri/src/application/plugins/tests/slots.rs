use super::common::*;
use crate::application::plugins::*;
use crate::infrastructure::db::Database;
use serde_json::json;

#[test]
fn slot_controls_permissions_targets_and_detail_resolution() {
    let db = Database::open_in_memory().unwrap();
    let target_task = TempPackage::new("target-task");
    target_task.write_manifest(&task_manifest("home.example.task", "1.0.0"));
    target_task.write_file("run.exe", "");
    let task = register(&db, &target_task);

    let mut slots_manifest = base_plugin_manifest("home.example.slots", "1.0.0");
    slots_manifest["permissions"] = json!(["actions", "notify"]);
    let pkg = plugin_package("home.example.slots", "1.0.0", &slots_manifest);
    let plugin = register(&db, &pkg);
    let host = PluginHostService::new(&db);

    let detail = host.package_detail(&plugin.id).unwrap();
    assert_eq!(detail.contributions.sidebar_pages.len(), 2);
    assert_eq!(detail.contributions.dashboard_widgets.len(), 2);
    assert_eq!(detail.kv_usage.entries, 0);
    assert_eq!(detail.effective_action_concurrency_limit, 4);
    assert!(detail
        .enabled_slots
        .is_enabled(PluginSlotKind::SidebarPages, "main"));
    assert_eq!(
        detail.widget_order,
        vec!["stats".to_string(), "recent".to_string()]
    );
    assert_eq!(detail.authorized_targets.len(), 2);

    // Slot toggles update enabledSlots; unknown slots are rejected.
    let toggled = host
        .set_slot_enabled(&plugin.id, PluginSlotKind::SidebarPages, "second", false)
        .unwrap();
    assert!(!toggled
        .enabled_slots
        .is_enabled(PluginSlotKind::SidebarPages, "second"));
    assert!(toggled
        .enabled_slots
        .is_enabled(PluginSlotKind::SidebarPages, "main"));
    assert_eq!(
        host.set_slot_enabled(&plugin.id, PluginSlotKind::SidebarPages, "missing", true)
            .unwrap_err()
            .code,
        PluginErrorCode::InvalidSlot
    );

    // Widget order must be an exact permutation.
    let ordered = host
        .set_widget_order(&plugin.id, &["recent".to_string(), "stats".to_string()])
        .unwrap();
    assert_eq!(
        ordered.widget_order,
        vec!["recent".to_string(), "stats".to_string()]
    );
    assert_eq!(
        host.set_widget_order(&plugin.id, &["recent".to_string()])
            .unwrap_err()
            .code,
        PluginErrorCode::InvalidWidgetOrder
    );

    // Detail contributions resolve only for the authorised target.
    let contributions = host.contributions_for_target(&task.id).unwrap();
    assert_eq!(contributions.tabs.len(), 1);
    assert_eq!(contributions.tabs[0].slot_id, "ext-tab");
    assert_eq!(contributions.tabs[0].plugin_registration_id, plugin.id);
    assert_eq!(contributions.actions.len(), 1);
    assert_eq!(contributions.actions[0].slot_id, "ext-action");

    // Narrowing the target authorization hides the tab immediately.
    let narrowed = host.set_authorized_targets(
        &plugin.id,
        &[AuthorizedTarget {
            slot_id: "ext-tab".to_string(),
            manifest_ids: Vec::new(),
            kinds: vec!["service".to_string()],
        }],
    );
    assert_eq!(narrowed.unwrap_err().code, PluginErrorCode::InvalidArgument);
    let narrowed = host
        .set_authorized_targets(
            &plugin.id,
            &[AuthorizedTarget {
                slot_id: "ext-tab".to_string(),
                manifest_ids: vec!["home.example.task".to_string()],
                kinds: Vec::new(),
            }],
        )
        .unwrap();
    assert_eq!(narrowed.authorized_targets.len(), 1);
    let contributions = host.contributions_for_target(&task.id).unwrap();
    assert_eq!(contributions.tabs.len(), 1);
    assert_eq!(contributions.actions.len(), 0, "action target was removed");
    let cleared = host.set_authorized_targets(&plugin.id, &[]).unwrap();
    assert!(cleared.authorized_targets.is_empty());
    let contributions = host.contributions_for_target(&task.id).unwrap();
    assert!(contributions.tabs.is_empty());

    // Permission changes: revocations are immediate, re-granting requires
    // explicit confirmation.
    let revoked = host
        .set_permissions(&plugin.id, &["actions".to_string()], false)
        .unwrap();
    assert_eq!(revoked.permissions, vec!["actions"]);
    let base_revision = revoked.authorization_revision;
    let err = host
        .set_permissions(
            &plugin.id,
            &["actions".to_string(), "notify".to_string()],
            false,
        )
        .unwrap_err();
    assert_eq!(err.code, PluginErrorCode::AuthorizationConfirmationRequired);
    assert!(err.detail.unwrap()["addedPermissions"]
        .as_array()
        .unwrap()
        .contains(&json!("notify")));
    assert_eq!(
        host.package_detail(&plugin.id).unwrap().permissions,
        vec!["actions"]
    );
    let confirmed = host
        .set_permissions(
            &plugin.id,
            &["actions".to_string(), "notify".to_string()],
            true,
        )
        .unwrap();
    assert_eq!(confirmed.permissions, vec!["actions", "notify"]);
    assert!(confirmed.authorization_revision > base_revision);
    let revoked = host
        .set_permissions(&plugin.id, &["notify".to_string()], false)
        .unwrap();
    assert_eq!(revoked.permissions, vec!["notify"]);
    assert_eq!(
        host.set_permissions(&plugin.id, &["unknown".to_string()], true)
            .unwrap_err()
            .code,
        PluginErrorCode::InvalidArgument
    );

    // Dev UI URL restrictions (loopback + never the gateway port).
    assert_eq!(
        validate_dev_ui_url("http://127.0.0.1:5173/", 17890).unwrap(),
        "http://127.0.0.1:5173"
    );
    assert_eq!(
        validate_dev_ui_url("http://localhost:5174", 17890).unwrap(),
        "http://localhost:5174"
    );
    assert_eq!(
        validate_dev_ui_url("http://127.0.0.1:17890", 17890)
            .unwrap_err()
            .code,
        PluginErrorCode::InvalidDevUiUrl
    );
    assert_eq!(
        validate_dev_ui_url("https://127.0.0.1:5173", 17890)
            .unwrap_err()
            .code,
        PluginErrorCode::InvalidDevUiUrl
    );
    assert_eq!(
        validate_dev_ui_url("http://192.168.1.5:5173", 17890)
            .unwrap_err()
            .code,
        PluginErrorCode::InvalidDevUiUrl
    );
    let saved = host
        .set_dev_ui_url(&plugin.id, Some("http://127.0.0.1:5175"), 17890)
        .unwrap();
    assert_eq!(saved.dev_ui_url.as_deref(), Some("http://127.0.0.1:5175"));
    let cleared = host.set_dev_ui_url(&plugin.id, None, 17890).unwrap();
    assert!(cleared.dev_ui_url.is_none());

    // Media roots require existing local directories.
    let media_root = TempPackage::new("media-root");
    let saved_roots = host
        .set_allowed_media_roots(
            &plugin.id,
            &[media_root.root.to_string_lossy().into_owned()],
        )
        .unwrap();
    assert_eq!(saved_roots.allowed_media_roots.len(), 1);
    assert_eq!(
        host.set_allowed_media_roots(&plugin.id, &["relative/path".to_string()])
            .unwrap_err()
            .code,
        PluginErrorCode::InvalidMediaRoot
    );

    // Action concurrency is bounded 1..=8 and persisted.
    assert_eq!(
        host.set_action_concurrency_limit(&plugin.id, Some(9))
            .unwrap_err()
            .code,
        PluginErrorCode::InvalidArgument
    );
    let limited = host
        .set_action_concurrency_limit(&plugin.id, Some(2))
        .unwrap();
    assert_eq!(limited.action_concurrency_limit, Some(2));
    assert_eq!(limited.effective_action_concurrency_limit, 2);
}
