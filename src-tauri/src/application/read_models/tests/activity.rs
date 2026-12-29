use super::{insert_activity, insert_activity_message, insert_script, models};
use crate::application::read_models::*;
use serde_json::json;

    #[test]
    fn activity_page_maps_categories_severity_routes_and_filters() {
        let models = models();
        let db = models.database();
        insert_activity(&db, "notify", "reg-1", "notification", Some(json!({"level": "warning"})));
        insert_activity(&db, "gateway", "gateway", "gateway_error", None);
        insert_activity(&db, "protocol", "proto", "protocol_warning", None);
        insert_activity(&db, "custom_stream", "x", "something_happened", None);

        let page = models.activity_page(&ActivityQuery::default()).unwrap();
        assert_eq!(page.items.len(), 4);
        // Newest first.
        assert!(page.items[0].id > page.items[3].id);
        let by_kind = |kind: &str| page.items.iter().find(|item| item.kind == kind).unwrap();

        let notify = by_kind("notification");
        assert_eq!(notify.category, ActivityCategory::Notify);
        assert_eq!(notify.severity, ActivitySeverity::Warning);
        // Unresolvable registration -> no fabricated route.
        assert_eq!(notify.navigate_to, None);

        let gateway = by_kind("gateway_error");
        assert_eq!(gateway.category, ActivityCategory::Gateway);
        assert_eq!(gateway.severity, ActivitySeverity::Error);
        assert_eq!(gateway.navigate_to.as_deref(), Some("/gateway"));

        assert_eq!(by_kind("protocol_warning").category, ActivityCategory::Protocol);
        let system = by_kind("something_happened");
        assert_eq!(system.category, ActivityCategory::System);
        assert_eq!(system.navigate_to.as_deref(), Some("/activity"));

        // Category + severity filters, and id-cursor pagination.
        let only_notify = models
            .activity_page(&ActivityQuery {
                category: Some(ActivityCategory::Notify),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(only_notify.items.len(), 1);
        assert_eq!(only_notify.items[0].id, notify.id);

        let errors = models
            .activity_page(&ActivityQuery {
                severity: Some(ActivitySeverity::Error),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(errors.items.len(), 1);
        assert_eq!(errors.items[0].id, gateway.id);

        let newest = page.items[0].id;
        let older = models
            .activity_page(&ActivityQuery {
                before_id: Some(newest),
                limit: Some(2),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(older.items.len(), 2);
        assert!(older.items.iter().all(|item| item.id < newest));
        assert_eq!(older.next_cursor, Some(older.items[1].id));
    }

    #[test]
    fn archived_registration_detail_returns_snapshot_and_paginated_activities() {
        let models = models();
        let db = models.database();
        insert_script(
            &db,
            "reg-arch",
            "task",
            "demo.backup",
            "Daily Backup",
            Some(json!({ "icon": "bolt", "description": "Nightly backup" })),
            true,
        );
        insert_script(&db, "reg-other", "task", "demo.other", "Other", None, true);
        insert_script(&db, "reg-live", "task", "demo.live", "Live", None, false);
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO task_requests
                    (id, registration_id, trigger_type, principal_type, principal_id,
                     package_generation, outcome, status, created_at, updated_at)
                 VALUES ('req-arch', 'reg-arch', 'manual', 'user', 'local', 0,
                         'started', 'started', '2026-01-01T00:00:00.000Z',
                         '2026-01-01T00:00:00.000Z')",
                [],
            )?;
            Ok(())
        })
        .unwrap();

        insert_activity_message(
            &db,
            "task",
            "reg-arch",
            "registration_created",
            "Registered",
            Some(json!({ "manifestId": "demo.backup", "version": "1.0.0" })),
        );
        insert_activity_message(
            &db,
            "request",
            "req-arch",
            "request_admitted",
            "Admitted",
            Some(json!({ "registrationId": "reg-arch" })),
        );
        insert_activity_message(
            &db,
            "task",
            "reg-arch",
            "registration_archived",
            "Archived",
            Some(json!({ "kind": "task", "manifestId": "demo.backup" })),
        );
        insert_activity_message(
            &db,
            "task",
            "reg-other",
            "registration_archived",
            "Other archived",
            None,
        );

        let detail = models
            .archived_registration_detail("reg-arch", None, Some(2))
            .unwrap();
        assert_eq!(detail.registration_id, "reg-arch");
        assert_eq!(detail.name, "Daily Backup");
        assert_eq!(detail.kind, "task");
        assert_eq!(detail.manifest_id, "demo.backup");
        assert_eq!(detail.version.as_deref(), Some("1.0.0"));
        assert_eq!(detail.path, "C:\\Scripts\\reg-arch");
        assert_eq!(detail.removed_at, "2026-01-02T00:00:00.000Z");
        assert_eq!(detail.created_at, "2026-01-01T00:00:00.000Z");
        assert_eq!(detail.updated_at, "2026-01-01T00:00:00.000Z");
        assert_eq!(detail.icon.as_deref(), Some("bolt"));
        assert_eq!(detail.description.as_deref(), Some("Nightly backup"));

        // Only activities tied to this registration, newest first.
        assert_eq!(detail.activities.len(), 2);
        assert_eq!(detail.activities[0].kind, "registration_archived");
        assert_eq!(detail.activities[1].kind, "request_admitted");
        assert_eq!(
            detail.activities[1].registration_id.as_deref(),
            Some("reg-arch")
        );
        assert!(detail
            .activities
            .iter()
            .all(|item| item.kind != "Other archived" && item.entity_id != "reg-other"));

        // Cursor pagination continues with `id < cursor`.
        let cursor = detail.next_cursor.expect("next cursor");
        assert_eq!(cursor, detail.activities.last().unwrap().id);
        let second = models
            .archived_registration_detail("reg-arch", Some(cursor), Some(2))
            .unwrap();
        assert_eq!(second.activities.len(), 1);
        assert_eq!(second.activities[0].kind, "registration_created");
        assert_eq!(second.next_cursor, None);

        // Live and missing registrations are rejected as not_found.
        let live = models
            .archived_registration_detail("reg-live", None, None)
            .unwrap_err();
        assert_eq!(live.code, ReadModelErrorCode::NotFound);
        let missing = models
            .archived_registration_detail("missing", None, None)
            .unwrap_err();
        assert_eq!(missing.code, ReadModelErrorCode::NotFound);
        let negative = models
            .archived_registration_detail("reg-arch", Some(-1), None)
            .unwrap_err();
        assert_eq!(negative.code, ReadModelErrorCode::Validation);
    }
