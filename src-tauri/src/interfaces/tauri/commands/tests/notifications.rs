use super::*;

    // -- Notification channels / routes / deliveries ----------------------

    #[test]
    fn notification_channel_route_delivery_and_quiet_hours_commands_round_trip() {
        let env = TestEnv::new("notif-commands");

        // Seeded built-in channel and fallback route.
        let channels = env.app.list_notification_channels().unwrap();
        assert_eq!(channels.len(), 1);
        assert_eq!(channels[0].id, "windows_native");
        assert_eq!(channels[0].channel_type, ChannelType::WindowsNative);
        assert!(channels[0].built_in);
        assert!(channels[0].enabled);
        let routes = env.app.list_notification_routes().unwrap();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].id, "default_desktop_route");
        assert_eq!(routes[0].target_channel_ids, vec!["windows_native"]);
        assert_eq!(env.app.get_quiet_hours().unwrap(), QuietHours::default());

        // Channel create with encrypted credentials; views/exports never leak.
        let mut input = NotificationChannelInput::webhook("Ops", "https://hooks.example.test/ops");
        input.credentials = Some(ChannelCredentials {
            token: Some("cmd-secret-token".to_string()),
            secret: None,
            device_key: None,
        });
        let created = env.app.create_notification_channel(input.clone()).unwrap();
        assert_eq!(created.name, "Ops");
        assert!(created.has_credentials);
        assert!(created.credentials_redacted);
        assert!(!serde_json::to_string(&created)
            .unwrap()
            .contains("cmd-secret-token"));
        let export = env.app.export_config().unwrap().to_string();
        assert!(!export.contains("cmd-secret-token"));
        let raw = env
            .app
            .lifecycle()
            .database()
            .read_json(
                "SELECT hex(credential_ciphertext) AS cipher FROM notification_channels WHERE id = ?1",
                &[&created.id],
            )
            .unwrap();
        let cipher_text = raw[0]["cipher"].as_str().unwrap();
        assert!(cipher_text.starts_with("504D454E433A")); // "PMENC:" in hex
        assert!(!cipher_text.contains("636D642D7365637265742D746F6B656E")); // plaintext hex absent

        // Updating without credentials preserves the stored ciphertext.
        let mut update = input.clone();
        update.name = "Ops renamed".to_string();
        update.credentials = None;
        update.follow_quiet_hours = false;
        let updated = env.app.update_notification_channel(&created.id, update).unwrap();
        assert_eq!(updated.name, "Ops renamed");
        assert!(updated.has_credentials);
        assert!(!updated.follow_quiet_hours);

        // Test send success and failure through the injected transport.
        let sent = env.app.test_notification_channel(&created.id).unwrap();
        assert!(sent.ok);
        assert_eq!(sent.status, DeliveryStatus::Delivered);
        assert_eq!(sent.attempts, 1);
        assert_eq!(sent.http_status, Some(200));
        let calls = env.transport.calls();
        assert_eq!(calls.len(), 1);
        assert!(calls[0]
            .headers
            .iter()
            .any(|(name, value)| name == "Authorization" && value == "Bearer cmd-secret-token"));

        env.transport.push(Err(TransportError::Timeout));
        env.transport.push(Err(TransportError::Timeout));
        let failed = env.app.test_notification_channel(&created.id).unwrap();
        assert!(!failed.ok);
        assert_eq!(failed.status, DeliveryStatus::Failed);
        assert_eq!(failed.attempts, 2);
        assert!(failed
            .error_summary
            .as_deref()
            .unwrap()
            .contains("timed out"));
        assert!(!failed.error_summary.unwrap().contains("cmd-secret-token"));

        // Built-in desktop test send is answered locally, never via HTTP.
        let calls_before_native = env.transport.calls().len();
        let native = env.app.test_notification_channel("windows_native").unwrap();
        assert!(native.ok);
        assert_eq!(native.attempts, 0);
        assert_eq!(env.transport.calls().len(), calls_before_native);

        // Route CRUD with target validation.
        let route_input = NotificationRouteInput {
            name: "Ops warnings".to_string(),
            enabled: true,
            sort_order: 5,
            source_scope: RouteSourceScope::All,
            source_registration_ids: Vec::new(),
            min_level: NotificationLevel::Warning,
            target_channel_ids: vec!["windows_native".to_string(), created.id.clone()],
        };
        let route = env.app.create_notification_route(route_input.clone()).unwrap();
        assert_eq!(route.target_channel_ids.len(), 2);
        assert!(!route.built_in);
        let route_updated = env
            .app
            .update_notification_route(
                &route.id,
                NotificationRouteInput {
                    name: "Ops errors".to_string(),
                    min_level: NotificationLevel::Error,
                    ..route_input.clone()
                },
            )
            .unwrap();
        assert_eq!(route_updated.name, "Ops errors");
        assert_eq!(route_updated.min_level, NotificationLevel::Error);
        assert_eq!(env.app.list_notification_routes().unwrap().len(), 2);

        // Deliveries are queryable newest-first with filters.
        let all = env
            .app
            .get_notification_deliveries(DeliveryQuery::default())
            .unwrap();
        assert_eq!(all.len(), 3);
        assert!(all.windows(2).all(|pair| pair[0].id > pair[1].id));
        let failed_only = env
            .app
            .get_notification_deliveries(DeliveryQuery {
                channel_id: Some(created.id.clone()),
                status: Some(DeliveryStatus::Failed),
                limit: Some(10),
            })
            .unwrap();
        assert_eq!(failed_only.len(), 1);
        assert_eq!(failed_only[0].status, DeliveryStatus::Failed);

        // Quiet hours persist and validate.
        let quiet = QuietHours {
            enabled: true,
            start: "22:00".to_string(),
            end: "07:00".to_string(),
            allow_error: true,
        };
        assert_eq!(env.app.update_quiet_hours(quiet.clone()).unwrap(), quiet);
        assert_eq!(env.app.get_quiet_hours().unwrap(), quiet);
        let invalid = env
            .app
            .update_quiet_hours(QuietHours {
                enabled: true,
                start: "25:00".to_string(),
                end: "07:00".to_string(),
                allow_error: false,
            })
            .unwrap_err();
        assert_eq!(invalid.code, IpcErrorCode::Validation);
        assert_eq!(invalid.detail.as_deref(), Some("validation"));

        // Validation / conflict / not found mapping.
        let mut bad = NotificationChannelInput::webhook("Bad", "https://hooks.example.test/x");
        bad.params = json!({"url": "https://hooks.example.test/x", "token": "inline"});
        let error = env.app.create_notification_channel(bad).unwrap_err();
        assert_eq!(error.code, IpcErrorCode::Validation);
        assert_eq!(error.detail.as_deref(), Some("validation"));
        let mut dup_native = NotificationChannelInput::webhook("Native", "https://unused.test");
        dup_native.channel_type = ChannelType::WindowsNative;
        dup_native.params = json!({});
        let conflict = env.app.create_notification_channel(dup_native).unwrap_err();
        assert_eq!(conflict.code, IpcErrorCode::Conflict);
        assert_eq!(conflict.detail.as_deref(), Some("windows_native_exists"));
        let built_in_channel = env
            .app
            .delete_notification_channel("windows_native")
            .unwrap_err();
        assert_eq!(built_in_channel.code, IpcErrorCode::Conflict);
        assert_eq!(built_in_channel.detail.as_deref(), Some("built_in_channel"));
        let built_in_route = env
            .app
            .delete_notification_route("default_desktop_route")
            .unwrap_err();
        assert_eq!(built_in_route.code, IpcErrorCode::Conflict);
        assert_eq!(built_in_route.detail.as_deref(), Some("built_in_route"));
        let missing = env.app.test_notification_channel("missing").unwrap_err();
        assert_eq!(missing.code, IpcErrorCode::NotFound);
        assert_eq!(missing.detail.as_deref(), Some("not_found"));
        let invalid_route = env
            .app
            .create_notification_route(NotificationRouteInput {
                name: "No targets".to_string(),
                enabled: true,
                sort_order: 1,
                source_scope: RouteSourceScope::All,
                source_registration_ids: Vec::new(),
                min_level: NotificationLevel::Info,
                target_channel_ids: vec!["missing".to_string()],
            })
            .unwrap_err();
        assert_eq!(invalid_route.code, IpcErrorCode::Validation);

        // Deleting a channel prunes route references; deleting routes works.
        env.app.delete_notification_channel(&created.id).unwrap();
        let after_delete = env
            .app
            .list_notification_routes()
            .unwrap()
            .into_iter()
            .find(|item| item.id == route.id)
            .unwrap();
        assert_eq!(after_delete.target_channel_ids, vec!["windows_native"]);
        env.app.delete_notification_route(&route.id).unwrap();
        assert_eq!(env.app.list_notification_routes().unwrap().len(), 1);
    }

    #[test]
    fn notification_publish_keeps_activity_when_quiet_or_failed_and_never_blocks() {
        use chrono::Timelike;
        let env = TestEnv::new("notif-publish");

        // A quiet-hours window around the fixed test clock's local time.
        let local = t0().with_timezone(&chrono::Local);
        let hour = local.hour();
        let quiet = QuietHours {
            enabled: true,
            start: format!("{:02}:00", (hour + 23) % 24),
            end: format!("{:02}:00", (hour + 1) % 24),
            allow_error: false,
        };
        env.app.update_quiet_hours(quiet).unwrap();

        let mut input = NotificationChannelInput::webhook("Ops", "https://hooks.example.test/ops");
        input.credentials = Some(ChannelCredentials {
            token: Some("activity-secret-token".to_string()),
            ..Default::default()
        });
        let channel = env.app.create_notification_channel(input).unwrap();
        env.app
            .create_notification_route(NotificationRouteInput {
                name: "Ops all".to_string(),
                enabled: true,
                sort_order: 1,
                source_scope: RouteSourceScope::All,
                source_registration_ids: Vec::new(),
                min_level: NotificationLevel::Info,
                target_channel_ids: vec!["windows_native".to_string(), channel.id.clone()],
            })
            .unwrap();

        let activity_count = || -> i64 {
            env.app
                .lifecycle()
                .database()
                .read_json(
                    "SELECT COUNT(*) AS n FROM activities WHERE entity_type = 'notify'",
                    &[],
                )
                .unwrap()[0]["n"]
                .as_i64()
                .unwrap()
        };

        let event = NotificationEvent {
            source: NotificationSource::Registration("reg-ops".to_string()),
            level: NotificationLevel::Warning,
            title: "Backup failed".to_string(),
            message: "exit code 1".to_string(),
            activation: NotificationActivation::task("exec-1", Some("run-1".to_string())),
        };
        let disposition = env.lifecycle.publish_notification(event).unwrap();
        assert_eq!(
            disposition,
            crate::bootstrap::lifecycle::NotificationDisposition::Delivered
        );
        assert_eq!(activity_count(), 1, "Activity persists despite quiet hours");
        std::thread::sleep(StdDuration::from_millis(60));
        assert_eq!(env.transport.calls().len(), 0, "quiet hours suppress delivery");
        let deliveries = env
            .app
            .get_notification_deliveries(DeliveryQuery::default())
            .unwrap();
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0].status, DeliveryStatus::SuppressedQuietHours);
        assert_eq!(deliveries[0].channel_id, channel.id);

        // Disable quiet hours and make the external endpoint time out. Publish
        // must return immediately; failure is recorded after two attempts and
        // does not create recursive notifications.
        env.app
            .update_quiet_hours(QuietHours {
                enabled: false,
                ..QuietHours::default()
            })
            .unwrap();
        env.transport.push(Err(TransportError::Timeout));
        env.transport.push(Err(TransportError::Timeout));
        let second = NotificationEvent {
            source: NotificationSource::Registration("reg-ops-2".to_string()),
            level: NotificationLevel::Error,
            title: "Service crashed".to_string(),
            message: "exit code 2".to_string(),
            activation: NotificationActivation::service("svc-1", Some("session-1".to_string())),
        };
        let started = Instant::now();
        env.lifecycle.publish_notification(second).unwrap();
        assert!(
            started.elapsed() < StdDuration::from_millis(100),
            "publish must not block on external HTTP"
        );
        let failed = wait_until("failed external delivery record", || {
            env.app
                .get_notification_deliveries(DeliveryQuery {
                    channel_id: Some(channel.id.clone()),
                    status: Some(DeliveryStatus::Failed),
                    limit: Some(10),
                })
                .ok()
                .and_then(|records| records.into_iter().next())
        });
        assert_eq!(failed.attempts, 2);
        assert!(failed
            .error_summary
            .as_deref()
            .unwrap()
            .contains("timed out"));
        assert!(!failed
            .error_summary
            .as_deref()
            .unwrap()
            .contains("activity-secret-token"));
        assert_eq!(env.transport.calls().len(), 2);
        assert_eq!(activity_count(), 2, "only the two published events");
        let all = env
            .app
            .get_notification_deliveries(DeliveryQuery::default())
            .unwrap();
        assert_eq!(all.len(), 2, "failure must not recurse into new deliveries");
    }

    #[test]
    fn notification_router_errors_map_to_stable_ipc_codes() {
        let validation: IpcError = NotificationRouterError::validation("bad").into();
        assert_eq!(validation.code, IpcErrorCode::Validation);
        assert_eq!(validation.detail.as_deref(), Some("validation"));
        let missing: IpcError = NotificationRouterError::not_found("gone").into();
        assert_eq!(missing.code, IpcErrorCode::NotFound);
        assert_eq!(missing.detail.as_deref(), Some("not_found"));
        let conflict: IpcError = NotificationRouterError::conflict("dup").into();
        assert_eq!(conflict.code, IpcErrorCode::Conflict);
        assert!(conflict.retryable);
        let unavailable: IpcError =
            NotificationRouterError::credential_unavailable("dpapi unavailable").into();
        assert_eq!(unavailable.code, IpcErrorCode::Unavailable);
        assert_eq!(unavailable.detail.as_deref(), Some("credential_unavailable"));
        let storage: IpcError = NotificationRouterError::storage("disk").into();
        assert_eq!(storage.code, IpcErrorCode::Storage);
        assert_eq!(storage.detail.as_deref(), Some("storage"));
    }
