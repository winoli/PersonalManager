use super::{insert_activity, insert_activity_message, insert_script, models};
use crate::application::read_models::*;
use serde_json::json;

    #[test]
    fn notification_cursor_counts_unread_and_is_monotonic() {
        let models = models();
        let db = models.database();
        let baseline = models.shell_navigation().unwrap();
        assert_eq!(baseline.unread_notification_count, 0);
        assert_eq!(baseline.latest_notification_id, None);

        insert_activity(&db, "notify", "reg-1", "notification", Some(json!({"level": "warning"})));
        insert_activity(&db, "request", "req-1", "request_started", None);
        insert_activity(&db, "notify", "reg-1", "notification", Some(json!({"level": "error"})));

        let nav = models.shell_navigation().unwrap();
        assert_eq!(nav.unread_notification_count, 2);
        assert!(nav.latest_notification_id.is_some());
        let latest = nav.latest_notification_id.unwrap();

        // Marking through the first notification leaves the second unread.
        let partial = models.mark_notifications_read(Some(latest - 1)).unwrap();
        assert_eq!(partial.read_through_id, latest - 1);
        assert_eq!(partial.unread_notification_count, 1);

        // Cursor never moves backwards, and ids past the latest are clamped.
        let clamped = models.mark_notifications_read(Some(1_000_000)).unwrap();
        assert_eq!(clamped.read_through_id, latest);
        assert_eq!(clamped.unread_notification_count, 0);
        let backwards = models.mark_notifications_read(Some(1)).unwrap();
        assert_eq!(backwards.read_through_id, latest);
        assert_eq!(backwards.unread_notification_count, 0);

        // New notifications after the cursor become unread again.
        insert_activity(&db, "notify", "reg-2", "notification", Some(json!({"level": "info"})));
        let nav = models.shell_navigation().unwrap();
        assert_eq!(nav.unread_notification_count, 1);
        assert!(nav.latest_notification_id.unwrap() > latest);

        let all = models.mark_notifications_read(None).unwrap();
        assert_eq!(all.unread_notification_count, 0);
        assert_eq!(all.latest_notification_id, nav.latest_notification_id);
    }

    #[test]
    fn notification_page_paginates_and_persists_per_id_read_state() {
        let empty_models = models();
        let empty = empty_models
            .notification_page(&NotificationQuery::default())
            .unwrap();
        assert!(empty.items.is_empty());
        assert_eq!(empty.next_cursor, None);
        assert_eq!(empty.unread_count, 0);
        assert_eq!(empty.latest_notification_id, None);

        let models = models();
        let db = models.database();
        insert_script(&db, "reg-task", "task", "demo.backup", "Daily Backup", None, false);
        let first = insert_activity_message(
            &db,
            "notify",
            "reg-1",
            "notification",
            "First",
            Some(json!({
                "level": "warning",
                "entityType": "task",
                "entityId": "reg-task"
            })),
        );
        let other = insert_activity_message(
            &db,
            "request",
            "req-1",
            "request_started",
            "Request started",
            None,
        );
        let second = insert_activity_message(
            &db,
            "notify",
            "reg-1",
            "notification",
            "Second",
            Some(json!({
                "level": "error",
                "title": "Backup failed",
                "message": "exit code 1",
                "entityType": "task",
                "entityId": "reg-task"
            })),
        );
        let third = insert_activity_message(
            &db,
            "notification",
            "sys",
            "notification",
            "Third",
            Some(json!({"level": "info"})),
        );

        let page = models.notification_page(&NotificationQuery::default()).unwrap();
        assert_eq!(page.items.len(), 3);
        assert_eq!(page.unread_count, 3);
        assert_eq!(page.latest_notification_id, Some(third));
        assert!(page.items.iter().all(|item| item.id != other));
        assert_eq!(page.items[0].id, third);
        assert!(!page.items[0].read);

        let second_item = page.items.iter().find(|item| item.id == second).unwrap();
        assert_eq!(second_item.title, "Backup failed");
        assert_eq!(second_item.body.as_deref(), Some("exit code 1"));
        assert_eq!(second_item.level, ActivitySeverity::Error);
        assert_eq!(second_item.target_path.as_deref(), Some("/tasks/reg-task"));
        let first_item = page.items.iter().find(|item| item.id == first).unwrap();
        assert_eq!(first_item.title, "First");
        assert_eq!(first_item.body, None);
        assert_eq!(first_item.level, ActivitySeverity::Warning);
        assert_eq!(first_item.target_path.as_deref(), Some("/tasks/reg-task"));

        let page1 = models
            .notification_page(&NotificationQuery {
                limit: Some(2),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(page1.items.len(), 2);
        assert_eq!(page1.items[0].id, third);
        assert_eq!(page1.items[1].id, second);
        assert_eq!(page1.next_cursor, Some(second));
        assert_eq!(page1.unread_count, 3);
        let page2 = models
            .notification_page(&NotificationQuery {
                before_id: Some(second),
                limit: Some(2),
            })
            .unwrap();
        assert_eq!(page2.items.len(), 1);
        assert_eq!(page2.items[0].id, first);
        assert_eq!(page2.next_cursor, None);
        assert_eq!(page2.unread_count, 3);
        // The non-notification activity remains outside the notification page.
        let after_scan = models
            .notification_page(&NotificationQuery {
                before_id: Some(first),
                ..Default::default()
            })
            .unwrap();
        assert!(after_scan.items.is_empty());

        let before_revision = db.current_revision().unwrap();
        let read = models.mark_notification_ids_read(&[second]).unwrap();
        assert_eq!(read.unread_notification_count, 2);
        assert_eq!(read.read_through_id, 0);
        assert_eq!(read.latest_notification_id, Some(third));
        assert!(read.revision > before_revision);
        assert_eq!(models.shell_navigation().unwrap().unread_notification_count, 2);
        assert_eq!(
            models
                .activity_page(&ActivityQuery::default())
                .unwrap()
                .unread_notifications,
            2
        );
        let after = models.notification_page(&NotificationQuery::default()).unwrap();
        assert_eq!(after.unread_count, 2);
        assert!(after.items.iter().find(|item| item.id == second).unwrap().read);
        assert!(!after.items.iter().find(|item| item.id == third).unwrap().read);
        assert!(!after.items.iter().find(|item| item.id == first).unwrap().read);

        let same = models.mark_notification_ids_read(&[second]).unwrap();
        assert_eq!(same.revision, read.revision, "idempotent mark must not write");
        assert_eq!(same.unread_notification_count, 2);

        assert_eq!(
            models
                .mark_notification_ids_read(&[other])
                .unwrap_err()
                .code,
            ReadModelErrorCode::Validation
        );
        assert_eq!(
            models
                .mark_notification_ids_read(&[9_999_999])
                .unwrap_err()
                .code,
            ReadModelErrorCode::NotFound
        );
        assert_eq!(
            models.mark_notification_ids_read(&[-1]).unwrap_err().code,
            ReadModelErrorCode::Validation
        );
        assert_eq!(
            models
                .notification_page(&NotificationQuery {
                    before_id: Some(-1),
                    ..Default::default()
                })
                .unwrap_err()
                .code,
            ReadModelErrorCode::Validation
        );
        // A batch with one invalid id is atomic: the valid id is not marked.
        assert!(models.mark_notification_ids_read(&[first, other]).is_err());
        let after_batch = models.notification_page(&NotificationQuery::default()).unwrap();
        assert!(!after_batch.items.iter().find(|item| item.id == first).unwrap().read);
        assert_eq!(after_batch.unread_count, 2);

        let all = models.mark_notifications_read(None).unwrap();
        assert_eq!(all.unread_notification_count, 0);
        let after_all = models.notification_page(&NotificationQuery::default()).unwrap();
        assert!(after_all.items.iter().all(|item| item.read));

        let fourth = insert_activity_message(
            &db,
            "notify",
            "reg-2",
            "notification",
            "Fourth",
            Some(json!({"level": "info"})),
        );
        assert_eq!(models.shell_navigation().unwrap().unread_notification_count, 1);
        let with_fourth = models.notification_page(&NotificationQuery::default()).unwrap();
        assert!(!with_fourth.items.iter().find(|item| item.id == fourth).unwrap().read);
    }
