use super::insert_plugin_row;
use crate::application::read_models::*;
use crate::infrastructure::db::Database;
use serde_json::json;
use std::sync::Arc;

    #[test]
    fn plugin_sidebar_entries_and_dashboard_widgets_resolve_enabled_slots_and_order() {
        let db = Arc::new(Database::open_in_memory().unwrap());
        let models = ReadModels::new(db.clone());
        insert_plugin_row(
            &db,
            "p-alpha",
            "home.example.alpha",
            "Alpha",
            json!({
                "uiRoot": "ui",
                "sidebarPages": [
                    {"id": "a1", "title": "Alpha One", "icon": "sparkles", "order": 20,
                     "renderer": "declarative", "actionId": "act"},
                    {"id": "a2", "title": "Alpha Two", "order": 10,
                     "renderer": "declarative", "actionId": "act"}
                ],
                "dashboardWidgets": [
                    {"id": "w1", "title": "Widget One", "size": "sm",
                     "renderer": "declarative", "actionId": "act", "refreshSeconds": 60},
                    {"id": "w2", "title": "Widget Two", "size": "md",
                     "renderer": "declarative", "actionId": "act"}
                ]
            }),
            json!({
                "sidebarPages": {"a1": true, "a2": true},
                "dashboardWidgets": {"w1": true, "w2": true},
                "detailTabs": {}, "detailActions": {}, "themes": {}
            }),
            json!(["w2", "w1"]),
        );
        insert_plugin_row(
            &db,
            "p-beta",
            "home.example.beta",
            "Beta",
            json!({
                "sidebarPages": [
                    {"id": "b1", "title": "Beta One", "order": 15,
                     "renderer": "declarative", "actionId": "act"},
                    {"id": "b2", "title": "Beta Disabled", "order": 1,
                     "renderer": "declarative", "actionId": "act"}
                ],
                "dashboardWidgets": [
                    {"id": "bw1", "title": "Beta Widget", "size": "lg",
                     "renderer": "declarative", "actionId": "act"},
                    {"id": "bw2", "title": "Beta Disabled Widget", "size": "sm",
                     "renderer": "declarative", "actionId": "act"}
                ]
            }),
            json!({
                "sidebarPages": {"b1": true, "b2": false},
                "dashboardWidgets": {"bw1": true, "bw2": false},
                "detailTabs": {}, "detailActions": {}, "themes": {}
            }),
            json!(["bw1", "bw2"]),
        );
        insert_plugin_row(
            &db,
            "p-removed",
            "home.example.removed",
            "Removed Plugin",
            json!({"sidebarPages": [{"id": "r1", "title": "Removed", "renderer": "declarative", "actionId": "act"}]}),
            json!({
                "sidebarPages": {"r1": true},
                "dashboardWidgets": {}, "detailTabs": {}, "detailActions": {}, "themes": {}
            }),
            json!([]),
        );
        insert_plugin_row(
            &db,
            "p-unavailable",
            "home.example.unavailable",
            "Unavailable Plugin",
            json!({
                "sidebarPages": [{"id": "u1", "title": "Unavailable Page", "order": 30,
                                  "renderer": "declarative", "actionId": "act"}],
                "dashboardWidgets": [{"id": "uw1", "title": "Unavailable Widget", "size": "sm",
                                      "renderer": "declarative", "actionId": "act"}]
            }),
            json!({
                "sidebarPages": {"u1": true},
                "dashboardWidgets": {"uw1": true},
                "detailTabs": {}, "detailActions": {}, "themes": {}
            }),
            json!(["uw1"]),
        );
        db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE registered_scripts SET removed_at = '2026-01-02T00:00:00.000Z'
                 WHERE id = 'p-removed'",
                [],
            )?;
            tx.execute(
                "UPDATE registered_scripts SET available = 0 WHERE id = 'p-unavailable'",
                [],
            )?;
            Ok(())
        })
        .unwrap();

        let navigation = models.shell_navigation().unwrap();
        let entries = &navigation.plugin_sidebar_entries;
        // Enabled pages from live registrations, sorted by order ascending.
        assert_eq!(
            entries
                .iter()
                .map(|entry| (entry.registration_id.as_str(), entry.view_id.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("p-alpha", "a2"),
                ("p-beta", "b1"),
                ("p-alpha", "a1"),
                ("p-unavailable", "u1"),
            ]
        );
        assert_eq!(entries[0].title, "Alpha Two");
        assert_eq!(entries[0].icon, None);
        assert!(entries[0].available);
        assert_eq!(entries[1].title, "Beta One");
        assert_eq!(entries[2].icon.as_deref(), Some("sparkles"));
        assert!(!entries[3].available);

        let dashboard = models.dashboard().unwrap();
        let widgets = &dashboard.dashboard_widgets;
        assert_eq!(widgets.len(), 3);
        let slots: Vec<(&str, &str)> = widgets
            .iter()
            .map(|widget| {
                (
                    widget["registrationId"].as_str().unwrap(),
                    widget["slotId"].as_str().unwrap(),
                )
            })
            .collect();
        // Widget order follows widgetOrder per plugin; unavailable/disabled excluded.
        assert_eq!(
            slots,
            vec![
                ("p-alpha", "w2"),
                ("p-alpha", "w1"),
                ("p-beta", "bw1"),
            ]
        );
        assert_eq!(widgets[0]["title"], "Widget Two");
        assert_eq!(widgets[0]["size"], "md");
        assert_eq!(widgets[0]["manifestId"], "home.example.alpha");
        assert_eq!(widgets[0]["pluginName"], "Alpha");
        assert_eq!(widgets[0]["available"], json!(true));
        assert_eq!(widgets[1]["refreshSeconds"], 60);
        assert_eq!(widgets[2]["size"], "lg");
    }

    #[test]
    fn registered_plugins_appear_in_navigation_items_and_sidebar_entries() {
        let db = Arc::new(Database::open_in_memory().unwrap());
        let models = ReadModels::new(db.clone());
        insert_plugin_row(
            &db,
            "p-visible",
            "home.example.visible",
            "Visible Plugin",
            json!({
                "sidebarPages": [
                    {"id": "main", "title": "Main Page", "order": 5,
                     "renderer": "declarative", "actionId": "act"}
                ],
                "dashboardWidgets": [
                    {"id": "w1", "title": "Widget", "size": "sm",
                     "renderer": "declarative", "actionId": "act"}
                ]
            }),
            json!({
                "sidebarPages": {"main": true},
                "dashboardWidgets": {"w1": true},
                "detailTabs": {}, "detailActions": {}, "themes": {}
            }),
            json!(["w1"]),
        );
        insert_plugin_row(
            &db,
            "p-disabled",
            "home.example.disabled",
            "Disabled Plugin",
            json!({
                "sidebarPages": [{"id": "page", "renderer": "declarative", "actionId": "act"}]
            }),
            json!({
                "sidebarPages": {"page": true},
                "dashboardWidgets": {}, "detailTabs": {}, "detailActions": {}, "themes": {}
            }),
            json!([]),
        );
        db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE registered_scripts SET available = 0 WHERE id = 'p-disabled'",
                [],
            )?;
            Ok(())
        })
        .unwrap();

        let navigation = models.shell_navigation().unwrap();
        let plugin_items: Vec<&NavigationItem> = navigation
            .items
            .iter()
            .filter(|item| item.kind == "plugin")
            .collect();
        assert_eq!(plugin_items.len(), 2);
        let visible = plugin_items
            .iter()
            .find(|item| item.id == "p-visible")
            .expect("registered plugin must appear in navigation items");
        assert_eq!(visible.manifest_id, "home.example.visible");
        assert_eq!(visible.name, "Visible Plugin");
        assert!(visible.available);
        assert_eq!(visible.summary_kind, SummaryKind::Idle);
        assert_eq!(visible.active_count, 0);
        assert!(!visible.queued);
        assert!(!visible.attention);
        let disabled = plugin_items
            .iter()
            .find(|item| item.id == "p-disabled")
            .unwrap();
        assert!(!disabled.available);
        assert_eq!(disabled.summary_kind, SummaryKind::Unavailable);

        // Sidebar page contributions remain projected for enabled slots, so
        // the sidebar "扩展插件" group and overview plugin widgets (which filter
        // navigation items by kind === 'plugin') both receive registrations.
        assert_eq!(navigation.plugin_sidebar_entries.len(), 2);
        let entry = navigation
            .plugin_sidebar_entries
            .iter()
            .find(|entry| entry.registration_id == "p-visible")
            .expect("enabled sidebar page must remain projected");
        assert_eq!(entry.view_id, "main");
        assert_eq!(entry.title, "Main Page");
        assert!(entry.available);
    }
