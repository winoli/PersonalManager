use super::{insert_activity_message, insert_script, models};
use serde_json::json;

    #[test]
    fn search_matches_registrations_plugin_pages_and_activities_without_removed_rows() {
        let models = models();
        let db = models.database();
        insert_script(&db, "reg-task", "task", "demo.backup", "Daily Backup", None, false);
        insert_script(&db, "reg-service", "service", "demo.media", "Media Server", None, false);
        insert_script(
            &db,
            "reg-plugin",
            "plugin",
            "demo.studio",
            "Studio Plugin",
            Some(json!({
                "contributions": {
                    "sidebarPages": [{
                        "id": "canvas",
                        "title": "Studio Canvas",
                        "icon": "sparkles"
                    }]
                }
            })),
            false,
        );
        insert_script(
            &db,
            "reg-removed",
            "task",
            "demo.removed",
            "Removed Backup",
            None,
            true,
        );
        insert_activity_message(
            &db,
            "notify",
            "reg-task",
            "notification",
            "Backup failed",
            Some(json!({
                "level": "error",
                "entityType": "task",
                "entityId": "reg-task"
            })),
        );
        insert_activity_message(
            &db,
            "gateway",
            "gateway",
            "gateway_error",
            "Gateway stopped",
            None,
        );

        let backup = models.search_shell(" backup ", None).unwrap();
        assert_eq!(backup.query, "backup");
        assert!(!backup.truncated);
        let entries: Vec<(&str, &str, &str)> = backup
            .results
            .iter()
            .map(|item| (item.category.as_str(), item.id.as_str(), item.path.as_str()))
            .collect();
        assert!(entries.contains(&("registration", "reg-task", "/tasks/reg-task")));
        let activity = backup
            .results
            .iter()
            .find(|item| item.category == "activity")
            .unwrap();
        assert_eq!(activity.title, "Backup failed");
        assert_eq!(activity.path, "/tasks/reg-task");
        assert!(!backup
            .results
            .iter()
            .any(|item| item.id == "reg-removed" || item.title.contains("Removed")));

        let canvas = models.search_shell("canvas", None).unwrap();
        assert_eq!(canvas.results.len(), 1);
        let page = &canvas.results[0];
        assert_eq!(page.category, "pluginPage");
        assert_eq!(page.title, "Studio Canvas");
        assert_eq!(page.path, "/plugins/reg-plugin/canvas");
        assert_eq!(page.icon.as_deref(), Some("sparkles"));
        assert_eq!(page.kind.as_deref(), Some("plugin"));

        let studio = models.search_shell("studio plugin", None).unwrap();
        assert!(studio
            .results
            .iter()
            .any(|item| item.category == "registration" && item.id == "reg-plugin"));
        assert!(studio
            .results
            .iter()
            .any(|item| item.category == "pluginPage"
                && item.path == "/plugins/reg-plugin/canvas"));

        let limited = models.search_shell("studio", Some(1)).unwrap();
        assert_eq!(limited.results.len(), 1);
        assert!(limited.truncated);

        let empty = models.search_shell("   ", None).unwrap();
        assert!(empty.results.is_empty());
        assert!(!empty.truncated);

        // LIKE wildcards are matched literally, not as wildcards.
        let wildcard = models.search_shell("%", None).unwrap();
        assert!(wildcard.results.is_empty());
    }
