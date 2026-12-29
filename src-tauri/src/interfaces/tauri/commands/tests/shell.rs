use super::*;

    // -- Appearance / notifications ----------------------------------------

    #[test]
    fn appearance_and_notification_commands_validate_and_round_trip() {
        let env = TestEnv::new("appearance");

        let defaults = env.app.get_appearance_settings().unwrap();
        assert_eq!(defaults.theme, "system");
        assert_eq!(defaults.preferred_light_theme, "notion-linear");
        assert_eq!(defaults.preferred_dark_theme, "cyberpunk-2077");
        assert_eq!(defaults.density, "comfortable");

        let initial_revision = defaults.revision;
        let updated = env
            .app
            .update_appearance_settings(UpdateAppearanceSettingsRequest {
                theme: Some("cyberpunk-2077".to_string()),
                preferred_light_theme: Some("notion-linear".to_string()),
                preferred_dark_theme: Some("notion-linear".to_string()),
                density: Some("compact".to_string()),
            })
            .unwrap();
        assert_eq!(updated.theme, "cyberpunk-2077");
        assert_eq!(updated.preferred_dark_theme, "notion-linear");
        assert_eq!(updated.density, "compact");
        assert!(updated.revision > initial_revision);

        let error = env
            .app
            .update_appearance_settings(UpdateAppearanceSettingsRequest {
                theme: Some("plugin:evil:theme".to_string()),
                density: Some("ultra".to_string()),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(error.code, IpcErrorCode::Validation);
        assert_eq!(error.detail.as_deref(), Some("validation"));

        let after = env.app.get_appearance_settings().unwrap();
        assert_eq!(after, updated, "invalid batch must not be partially written");

        let read_state = env.app.mark_notifications_read(Some(0)).unwrap();
        assert_eq!(read_state.read_through_id, 0);
        assert_eq!(read_state.unread_notification_count, 0);
        assert_eq!(read_state.latest_notification_id, None);
    }

    // -- Search / notification commands -----------------------------------

    #[test]
    fn search_and_notification_commands_use_real_queries_and_persist_reads() {
        let env = TestEnv::new("search-notify");
        let db = env.app.lifecycle().database();
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO registered_scripts
                    (id, path, manifest_id, name, version, kind, manifest_json,
                     trusted, available, created_at, updated_at)
                 VALUES ('reg-task', 'C:\\Scripts\\reg-task', 'demo.backup', 'Daily Backup',
                         '1.0.0', 'task', NULL, 1, 1,
                         '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')",
                [],
            )?;
            tx.execute(
                "INSERT INTO activities (entity_type, entity_id, kind, message, payload_json, created_at)
                 VALUES ('notify', 'reg-task', 'notification', 'Backup failed', ?1,
                         '2026-01-01T00:00:00.000Z')",
                [json!({
                    "level": "error",
                    "title": "Backup failed",
                    "message": "exit code 1",
                    "entityType": "task",
                    "entityId": "reg-task"
                })
                .to_string()],
            )?;
            Ok(())
        })
        .unwrap();

        let search = env.app.search_shell("backup", Some(10)).unwrap();
        assert_eq!(search.query, "backup");
        assert!(!search.truncated);
        assert!(search
            .results
            .iter()
            .any(|item| item.category == "registration" && item.path == "/tasks/reg-task"));
        let activity = search
            .results
            .iter()
            .find(|item| item.category == "activity")
            .unwrap();
        assert_eq!(activity.path, "/tasks/reg-task");

        let page = env
            .app
            .get_notifications(NotificationQuery {
                limit: Some(1),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.unread_count, 1);
        let notification_id = page.items[0].id;
        assert_eq!(page.items[0].title, "Backup failed");
        assert_eq!(page.items[0].body.as_deref(), Some("exit code 1"));
        assert_eq!(page.items[0].target_path.as_deref(), Some("/tasks/reg-task"));

        let state = env
            .app
            .mark_notification_ids_read(&[notification_id])
            .unwrap();
        assert_eq!(state.unread_notification_count, 0);
        assert_eq!(state.read_through_id, 0);
        let after = env.app.get_notifications(NotificationQuery::default()).unwrap();
        assert_eq!(after.unread_count, 0);
        assert!(after.items[0].read);
        assert_eq!(
            env.app
                .get_shell_navigation()
                .unwrap()
                .unread_notification_count,
            0
        );

        let missing = env
            .app
            .mark_notification_ids_read(&[9_999_999])
            .unwrap_err();
        assert_eq!(missing.code, IpcErrorCode::NotFound);
        assert_eq!(missing.detail.as_deref(), Some("not_found"));
        let invalid = env.app.mark_notification_ids_read(&[-1]).unwrap_err();
        assert_eq!(invalid.code, IpcErrorCode::Validation);
        assert_eq!(invalid.detail.as_deref(), Some("validation"));
        let page_error = env
            .app
            .get_notifications(NotificationQuery {
                before_id: Some(-1),
                ..Default::default()
            })
            .unwrap_err();
        assert_eq!(page_error.code, IpcErrorCode::Validation);
    }

    #[test]
    fn shell_navigation_gateway_nav_reflects_listener_and_circuit_state() {
        use crate::application::read_models::GatewayNavStatus;

        let env = TestEnv::new("nav-gateway");
        let nav = env.app.get_shell_navigation().unwrap();
        assert_eq!(nav.gateway_nav.status, GatewayNavStatus::Idle);
        assert_eq!(nav.gateway_nav.active_alerts, 0);

        let port = free_loopback_port();
        env.app
            .update_gateway_settings(GatewaySettings {
                enabled: true,
                auto_start: false,
                port,
                listen_host: "127.0.0.1".into(),
            })
            .unwrap();
        let nav = env.app.get_shell_navigation().unwrap();
        assert_eq!(nav.gateway_nav.status, GatewayNavStatus::Ready);
        assert_eq!(nav.gateway_nav.active_alerts, 0);

        // Trigger a daily quota circuit breaker through the real proxy path.
        insert_ai_registration(&env, "reg-nav", "task");
        let provider = env
            .app
            .create_ai_provider(AiProviderInput::new(
                "Primary",
                "https://primary.example.test/v1",
            ))
            .unwrap();
        env.app
            .create_ai_model_route(ModelRouteInput {
                alias: "fast".into(),
                enabled: true,
                targets: vec![ModelTarget {
                    provider_id: provider.id.clone(),
                    model: "gpt-4o-mini".into(),
                }],
            })
            .unwrap();
        let mut policy = ScriptAiPolicy::disabled("reg-nav");
        policy.enabled = true;
        policy.default_model = Some("fast".into());
        policy.allowed_models = vec!["fast".into()];
        policy.daily_request_limit = 1;
        env.app.save_script_ai_policy(policy).unwrap();
        let token = env
            .app
            .ai_gateway()
            .issue_run_token("reg-nav", "run-nav")
            .unwrap()
            .token;
        let request = json!({
            "model": "fast",
            "messages": [{"role": "user", "content": "nav circuit"}]
        });
        env.transport.push(Ok(ai_ok_reply("first")));
        assert_eq!(
            env.app
                .ai_gateway()
                .proxy_chat_completion(&token, request.clone())
                .status_code,
            200
        );
        assert_eq!(
            env.app
                .ai_gateway()
                .proxy_chat_completion(&token, request)
                .status_code,
            429
        );
        let nav = env.app.get_shell_navigation().unwrap();
        assert_eq!(nav.gateway_nav.status, GatewayNavStatus::Ready);
        assert_eq!(nav.gateway_nav.active_alerts, 1);

        // Bind failure reports the error status without pretending to listen.
        env.app.stop_gateway().unwrap();
        let occupied = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
        let error = env
            .app
            .update_gateway_settings(GatewaySettings {
                enabled: true,
                auto_start: false,
                port,
                listen_host: "127.0.0.1".into(),
            })
            .unwrap_err();
        assert_eq!(error.detail.as_deref(), Some("gateway_bind_failed"));
        let nav = env.app.get_shell_navigation().unwrap();
        assert_eq!(nav.gateway_nav.status, GatewayNavStatus::Error);
        assert_eq!(nav.gateway_nav.active_alerts, 1);
        drop(occupied);
    }
