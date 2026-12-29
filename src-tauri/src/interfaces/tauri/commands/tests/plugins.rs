use super::*;

    // -- Registration precheck / trust -------------------------------------

    #[test]
    fn precheck_and_register_require_trust_and_preserve_conflict_details() {
        let env = TestEnv::new("registration");
        let pkg = TempPackage::task("precheck");

        let precheck = env
            .app
            .precheck_registration(&pkg.root.to_string_lossy())
            .unwrap();
        assert_eq!(precheck.kind, "task");
        assert_eq!(precheck.name, "Commands Task");
        assert_eq!(precheck.version, "1.0.0");
        assert!(precheck.requires_trust_confirmation);
        assert!(precheck.path_conflict.is_none());
        assert!(precheck.manifest_id_conflict.is_none());
        // Raw manifest snapshot / executable details are not exposed.
        let json = serde_json::to_value(&precheck).unwrap();
        assert!(json.get("manifestJson").is_none());

        let request: RegisterPackageRequest = serde_json::from_value(json!({
            "directory": pkg.root.to_string_lossy(),
            "displayName": "Custom Task Name",
            "trustConfirmed": false,
            "taskPolicy": { "maxRetries": 2 }
        }))
        .unwrap();
        assert_eq!(request.task_policy.as_ref().unwrap().max_retries, 2);
        assert_eq!(
            request.task_policy.as_ref().unwrap().retry_interval_seconds,
            30,
            "partial taskPolicy must fall back to documented defaults"
        );

        let denied = env.app.register_package(request).unwrap_err();
        assert_eq!(denied.code, IpcErrorCode::Validation);
        assert_eq!(denied.detail.as_deref(), Some("trust_required"));

        let registered = env
            .app
            .register_package(RegisterPackageRequest {
                directory: pkg.root.to_string_lossy().into_owned(),
                display_name: Some("Custom Task Name".to_string()),
                trust_confirmed: true,
                task_policy: Some(TaskPolicy {
                    max_retries: 2,
                    overlap_policy: OverlapPolicy::QueueOne,
                    ..TaskPolicy::default()
                }),
                service_policy: None,
            })
            .unwrap();
        assert_eq!(registered.name, "Custom Task Name");
        assert_eq!(registered.kind, "task");
        assert!(registered.trusted && registered.available);
        assert!(registered.task_definition_id.is_some());
        assert!(registered.service_definition_id.is_none());

        let duplicate = env
            .app
            .register_package(RegisterPackageRequest {
                directory: pkg.root.to_string_lossy().into_owned(),
                display_name: None,
                trust_confirmed: true,
                task_policy: None,
                service_policy: None,
            })
            .unwrap_err();
        assert_eq!(duplicate.code, IpcErrorCode::Conflict);
        assert_eq!(duplicate.detail.as_deref(), Some("path_conflict"));
        assert_eq!(
            duplicate.entity_id.as_deref(),
            Some(registered.registration_id.as_str())
        );
        assert!(!duplicate.retryable);
    }

    #[test]
    fn plugin_commands_round_trip_and_map_errors() {
        let env = TestEnv::new("plugin-commands");
        let plugin_pkg = TempPackage::with_manifest(
            "plugin",
            json!({
                "manifestVersion": 2,
                "protocolVersion": "1.2",
                "id": "pm.test.commands.plugin",
                "name": "Commands Plugin",
                "version": "1.0.0",
                "kind": "plugin",
                "permissions": ["actions", "storage", "notify"],
                "storageVersion": 1,
                "actions": [{
                    "id": "act",
                    "label": "Act",
                    "executable": "./run.exe",
                    "args": ["--fixture"],
                    "workingDirectory": "."
                }],
                "contributions": {
                    "sidebarPages": [{
                        "id": "main",
                        "title": "Main",
                        "renderer": "declarative",
                        "actionId": "act"
                    }],
                    "dashboardWidgets": [{
                        "id": "stats",
                        "title": "Stats",
                        "size": "sm",
                        "renderer": "declarative",
                        "actionId": "act"
                    }],
                    "detailTabs": [{
                        "id": "tab",
                        "title": "Tab",
                        "renderer": "declarative",
                        "actionId": "act",
                        "target": {"kinds": ["task"]}
                    }]
                }
            }),
        );
        let registered = env
            .app
            .register_package(RegisterPackageRequest {
                directory: plugin_pkg.root.to_string_lossy().into_owned(),
                display_name: Some("Commands Plugin".to_string()),
                trust_confirmed: true,
                task_policy: None,
                service_policy: None,
            })
            .unwrap();
        assert_eq!(registered.kind, "plugin");
        assert_eq!(registered.kv_version, 1);
        let registration_id = registered.registration_id.clone();

        let detail = env
            .app
            .get_plugin_package_detail(&registration_id)
            .unwrap();
        assert_eq!(detail.declared_permissions, vec!["actions", "storage", "notify"]);
        assert_eq!(detail.permissions, vec!["actions", "storage", "notify"]);
        assert_eq!(detail.contributions.sidebar_pages.len(), 1);
        assert_eq!(detail.themes.len(), 0);
        assert_eq!(detail.effective_action_concurrency_limit, 4);
        assert_eq!(detail.authorized_targets.len(), 1);

        let toggled = env
            .app
            .set_plugin_slot_enabled(&registration_id, PluginSlotKind::SidebarPages, "main", false)
            .unwrap();
        assert!(!toggled.enabled_slots.is_enabled(PluginSlotKind::SidebarPages, "main"));
        let invalid_slot = env
            .app
            .set_plugin_slot_enabled(&registration_id, PluginSlotKind::SidebarPages, "missing", true)
            .unwrap_err();
        assert_eq!(invalid_slot.code, IpcErrorCode::Validation);
        assert_eq!(invalid_slot.detail.as_deref(), Some("invalid_slot"));

        let reordered = env
            .app
            .set_plugin_widget_order(&registration_id, vec!["stats".to_string()])
            .unwrap();
        assert_eq!(reordered.widget_order, vec!["stats"]);
        assert_eq!(
            env.app
                .set_plugin_widget_order(&registration_id, vec!["missing".to_string()])
                .unwrap_err()
                .detail
                .as_deref(),
            Some("invalid_widget_order")
        );

        let denied_permission = env
            .app
            .set_plugin_permissions(&registration_id, vec!["unknown".to_string()], false)
            .unwrap_err();
        assert_eq!(denied_permission.code, IpcErrorCode::Validation);
        assert_eq!(denied_permission.detail.as_deref(), Some("invalid_argument"));
        // Revoking declared permissions is immediate.
        env.app
            .set_plugin_permissions(&registration_id, vec!["actions".to_string(), "storage".to_string()], false)
            .unwrap();
        let reconfirm = env
            .app
            .set_plugin_permissions(
                &registration_id,
                vec!["actions".to_string(), "storage".to_string(), "notify".to_string()],
                false,
            )
            .unwrap_err();
        assert_eq!(reconfirm.code, IpcErrorCode::Conflict);
        assert_eq!(
            reconfirm.detail.as_deref(),
            Some("authorization_confirmation_required")
        );
        assert_eq!(
            reconfirm.data.as_deref().unwrap()["addedPermissions"],
            json!(["notify"])
        );

        let dev_bad = env
            .app
            .set_plugin_dev_ui_url(&registration_id, Some("http://127.0.0.1:17890".to_string()))
            .unwrap_err();
        assert_eq!(dev_bad.code, IpcErrorCode::Validation);
        assert_eq!(dev_bad.detail.as_deref(), Some("invalid_dev_ui_url"));
        let dev_ok = env
            .app
            .set_plugin_dev_ui_url(&registration_id, Some("http://127.0.0.1:5173".to_string()))
            .unwrap();
        assert_eq!(dev_ok.dev_ui_url.as_deref(), Some("http://127.0.0.1:5173"));

        let concurrency_bad = env
            .app
            .set_plugin_action_concurrency(&registration_id, Some(0))
            .unwrap_err();
        assert_eq!(concurrency_bad.code, IpcErrorCode::Validation);
        let concurrency = env
            .app
            .set_plugin_action_concurrency(&registration_id, Some(2))
            .unwrap();
        assert_eq!(concurrency.effective_action_concurrency_limit, 2);

        let catalog = env.app.get_plugin_theme_catalog().unwrap();
        assert!(catalog.themes.iter().any(|t| t.id == "cyberpunk-2077"));
        assert!(catalog.themes.iter().any(|t| t.id == "notion-linear"));

        // Detail contributions only appear for matching authorized targets.
        let task_pkg = TempPackage::task("plugin-target");
        let (task_id, _) = env.register_task(&task_pkg, OverlapPolicy::Skip);
        let contributions = env.app.get_plugin_contributions(&task_id).unwrap();
        assert_eq!(contributions.tabs.len(), 1);
        assert_eq!(contributions.tabs[0].plugin_registration_id, registration_id);
        let emptied = env
            .app
            .set_plugin_authorized_targets(&registration_id, Vec::new())
            .unwrap();
        assert!(emptied.authorized_targets.is_empty());
        assert!(env.app.get_plugin_contributions(&task_id).unwrap().tabs.is_empty());

        // KV usage/clear commands work without the bridge.
        let db = env.lifecycle.database();
        PluginKvStore::new(&db)
            .set(&registration_id, "count", &json!(1))
            .unwrap();
        assert_eq!(
            env.app.get_plugin_kv_usage(&registration_id).unwrap().entries,
            1
        );
        assert_eq!(env.app.clear_plugin_kv(&registration_id).unwrap(), 1);
        assert_eq!(
            env.app.get_plugin_kv_usage(&registration_id).unwrap().entries,
            0
        );

        // Active action run blocks both archive and hot reload with stable codes.
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO plugin_action_runs
                     (id, registration_id, action_id, slot, package_generation, state,
                      timed_out, cancelled, started_at)
                 VALUES ('run-active', ?1, 'act', 'sidebarPage:main', 1, 'running', 0, 0,
                         '2026-01-01T00:00:00.000Z')",
                params![registration_id],
            )?;
            Ok(())
        })
        .unwrap();
        let archive_err = env
            .app
            .archive_registration(&registration_id, true)
            .unwrap_err();
        assert_eq!(archive_err.code, IpcErrorCode::Conflict);
        assert_eq!(archive_err.detail.as_deref(), Some("active_runs"));
        let reload_err = env
            .app
            .reload_plugin(PluginReloadRequest {
                registration_id: registration_id.clone(),
                trust_confirmed: true,
                approve_authorization_changes: true,
                clear_kv_on_downgrade: false,
            })
            .unwrap_err();
        assert_eq!(reload_err.code, IpcErrorCode::Conflict);
        assert_eq!(reload_err.detail.as_deref(), Some("active_runs"));

        db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE plugin_action_runs SET state = 'succeeded' WHERE id = 'run-active'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        let reloaded = env
            .app
            .reload_plugin(PluginReloadRequest {
                registration_id: registration_id.clone(),
                trust_confirmed: true,
                approve_authorization_changes: true,
                clear_kv_on_downgrade: false,
            })
            .unwrap();
        // Nothing changed on disk, so the reload is a clean no-op.
        assert!(!reloaded.reloaded);
        let archived = env
            .app
            .archive_registration(&registration_id, true)
            .unwrap();
        assert!(archived.clear_kv);
        assert_eq!(
            env.app
                .get_plugin_package_detail(&registration_id)
                .unwrap_err()
                .detail
                .as_deref(),
            Some("registration_archived")
        );
        let runs = env
            .app
            .list_plugin_action_runs(&registration_id, None)
            .unwrap_err();
        assert_eq!(runs.detail.as_deref(), Some("registration_archived"));
    }

    struct MediaPluginFixture {
        env: TestEnv,
        _plugin_pkg: TempPackage,
        _media_root: TempRoot,
        registration_id: String,
        media_root: String,
        file: PathBuf,
    }

    fn media_plugin_fixture(label: &str) -> MediaPluginFixture {
        let env = TestEnv::new(label);
        let media_root = TempRoot::new(label);
        let root_dir = media_root.path.join("media");
        fs::create_dir_all(&root_dir).unwrap();
        let file = root_dir.join("pic.png");
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13];
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(b"media");
        fs::write(&file, png).unwrap();
        let plugin_pkg = TempPackage::with_manifest(
            label,
            json!({
                "manifestVersion": 2,
                "protocolVersion": "1.2",
                "id": format!("pm.test.commands.{label}"),
                "name": "Media Plugin",
                "version": "1.0.0",
                "kind": "plugin",
                "permissions": ["actions", "storage", "notify", "media.read"],
                "storageVersion": 1,
                "actions": [{
                    "id": "act",
                    "label": "Act",
                    "executable": "./run.exe",
                    "args": ["--fixture"],
                    "workingDirectory": "."
                }],
                "contributions": {
                    "sidebarPages": [{
                        "id": "main",
                        "title": "Main",
                        "renderer": "declarative",
                        "actionId": "act"
                    }]
                }
            }),
        );
        let registered = env
            .app
            .register_package(RegisterPackageRequest {
                directory: plugin_pkg.root.to_string_lossy().into_owned(),
                display_name: Some("Media Plugin".to_string()),
                trust_confirmed: true,
                task_policy: None,
                service_policy: None,
            })
            .unwrap();
        let media_root_path = root_dir.to_string_lossy().into_owned();
        env.app
            .set_plugin_media_roots(&registered.registration_id, vec![media_root_path.clone()])
            .unwrap();
        MediaPluginFixture {
            env,
            _plugin_pkg: plugin_pkg,
            _media_root: media_root,
            registration_id: registered.registration_id,
            media_root: media_root_path,
            file,
        }
    }

    impl MediaPluginFixture {
        fn issue_token(&self) -> String {
            let resolution = self
                .env
                .app
                .resolve_plugin_media(
                    &self.registration_id,
                    &self.file.to_string_lossy(),
                )
                .unwrap();
            resolution.url.rsplit('/').next().unwrap().to_string()
        }

        fn media_status(&self, token: &str) -> tauri::http::StatusCode {
            let request = tauri::http::Request::builder()
                .method("GET")
                .uri(format!(
                    "http://{}/{token}",
                    crate::interfaces::tauri::media_protocol::PM_MEDIA_HOST
                ))
                .body(Vec::new())
                .unwrap();
            self.env.app.media_protocol().handle_media(&request).status()
        }

        fn token_alive(&self, token: &str) -> bool {
            self.env
                .app
                .media_protocol()
                .tokens()
                .lookup(token, &self.registration_id)
                .is_ok()
        }
    }

    #[test]
    fn plugin_media_tokens_revoked_on_roots_permissions_reload_and_archive() {
        let fx = media_plugin_fixture("plugin-media-revoke");

        // Control: the token resolves and serves while nothing changed.
        let token = fx.issue_token();
        assert_eq!(fx.media_status(&token), tauri::http::StatusCode::OK);

        // Re-setting media roots must revoke previously issued tokens even
        // when the resulting root set is identical.
        fx.env
            .app
            .set_plugin_media_roots(&fx.registration_id, vec![fx.media_root.clone()])
            .unwrap();
        assert!(!fx.token_alive(&token));
        assert_eq!(fx.media_status(&token), tauri::http::StatusCode::FORBIDDEN);

        // Revoking an unrelated declared permission must revoke tokens while
        // media.read itself remains granted.
        let token = fx.issue_token();
        assert_eq!(fx.media_status(&token), tauri::http::StatusCode::OK);
        fx.env
            .app
            .set_plugin_permissions(
                &fx.registration_id,
                vec![
                    "actions".to_string(),
                    "storage".to_string(),
                    "media.read".to_string(),
                ],
                false,
            )
            .unwrap();
        assert!(!fx.token_alive(&token));
        assert_eq!(fx.media_status(&token), tauri::http::StatusCode::FORBIDDEN);

        // Hot reload invalidates tokens issued for the previous generation.
        let token = fx.issue_token();
        assert_eq!(fx.media_status(&token), tauri::http::StatusCode::OK);
        fx.env
            .app
            .reload_plugin(PluginReloadRequest {
                registration_id: fx.registration_id.clone(),
                trust_confirmed: true,
                approve_authorization_changes: true,
                clear_kv_on_downgrade: false,
            })
            .unwrap();
        assert!(!fx.token_alive(&token));
        assert_eq!(fx.media_status(&token), tauri::http::StatusCode::FORBIDDEN);

        // Archiving removes issued tokens from the in-memory store.
        let token = fx.issue_token();
        assert_eq!(fx.media_status(&token), tauri::http::StatusCode::OK);
        fx.env
            .app
            .archive_registration(&fx.registration_id, false)
            .unwrap();
        assert!(!fx.token_alive(&token));
        assert_eq!(fx.media_status(&token), tauri::http::StatusCode::FORBIDDEN);
    }

    #[test]
    fn lifecycle_shutdown_revokes_all_media_tokens() {
        let fx = media_plugin_fixture("plugin-media-shutdown");
        let token = fx.issue_token();
        assert_eq!(fx.media_status(&token), tauri::http::StatusCode::OK);
        fx.env.lifecycle.shutdown().unwrap();
        assert!(!fx.token_alive(&token));
        assert_eq!(fx.media_status(&token), tauri::http::StatusCode::FORBIDDEN);
    }

    #[test]
    fn plugin_kv_commands_enforce_permissions_quota_and_round_trip() {
        let env = TestEnv::new("plugin-kv-commands");
        let (_pkg, registration_id) = bridge_plugin_fixture(&env, "kv", &["storage"]);

        assert_eq!(env.app.get_plugin_kv(&registration_id, "missing").unwrap(), None);
        assert!(env.app.list_plugin_kv_keys(&registration_id).unwrap().is_empty());

        env.app
            .set_plugin_kv(&registration_id, "lastQuery", json!({"q": "灯塔"}))
            .unwrap();
        assert_eq!(
            env.app.get_plugin_kv(&registration_id, "lastQuery").unwrap(),
            Some(json!({"q": "灯塔"}))
        );
        env.app.set_plugin_kv(&registration_id, "count", json!(3)).unwrap();
        assert_eq!(
            env.app.list_plugin_kv_keys(&registration_id).unwrap(),
            vec!["count".to_string(), "lastQuery".to_string()]
        );
        env.app.set_plugin_kv(&registration_id, "count", json!(4)).unwrap();
        assert_eq!(
            env.app.get_plugin_kv(&registration_id, "count").unwrap(),
            Some(json!(4))
        );
        // Deleting a missing key is idempotent.
        env.app.delete_plugin_kv(&registration_id, "count").unwrap();
        env.app.delete_plugin_kv(&registration_id, "count").unwrap();
        assert_eq!(env.app.get_plugin_kv(&registration_id, "count").unwrap(), None);

        // Invalid keys map to validation/invalid_argument.
        let empty_key = env.app.get_plugin_kv(&registration_id, "").unwrap_err();
        assert_eq!(empty_key.code, IpcErrorCode::Validation);
        assert_eq!(empty_key.detail.as_deref(), Some("invalid_argument"));
        let long_key = "k".repeat(129);
        assert_eq!(
            env.app
                .set_plugin_kv(&registration_id, &long_key, json!(1))
                .unwrap_err()
                .code,
            IpcErrorCode::Validation
        );

        // Quota is enforced through PluginKvStore without loosening the 10 MiB cap.
        let huge = "x".repeat(crate::application::plugin_kv::MAX_KV_TOTAL_BYTES as usize);
        let quota = env
            .app
            .set_plugin_kv(&registration_id, "huge", json!(huge))
            .unwrap_err();
        assert_eq!(quota.code, IpcErrorCode::QuotaExceeded);
        assert_eq!(quota.detail.as_deref(), Some("quota_exceeded"));
        assert_eq!(env.app.get_plugin_kv(&registration_id, "huge").unwrap(), None);

        // Revoking storage blocks every KV command immediately and keeps rows.
        env.app
            .set_plugin_permissions(&registration_id, Vec::new(), false)
            .unwrap();
        let denied_get = env.app.get_plugin_kv(&registration_id, "lastQuery").unwrap_err();
        assert_eq!(denied_get.code, IpcErrorCode::Forbidden);
        assert_eq!(denied_get.detail.as_deref(), Some("forbidden"));
        let denied_set = env
            .app
            .set_plugin_kv(&registration_id, "x", json!(1))
            .unwrap_err();
        assert_eq!(denied_set.code, IpcErrorCode::Forbidden);
        let denied_delete = env.app.delete_plugin_kv(&registration_id, "lastQuery").unwrap_err();
        assert_eq!(denied_delete.code, IpcErrorCode::Forbidden);
        let denied_list = env.app.list_plugin_kv_keys(&registration_id).unwrap_err();
        assert_eq!(denied_list.code, IpcErrorCode::Forbidden);
        // Re-granting exposes the retained value again.
        env.app
            .set_plugin_permissions(&registration_id, vec!["storage".to_string()], true)
            .unwrap();
        assert_eq!(
            env.app.get_plugin_kv(&registration_id, "lastQuery").unwrap(),
            Some(json!({"q": "灯塔"}))
        );

        // Missing and archived registrations map to stable codes.
        let missing = env.app.get_plugin_kv("missing-reg", "k").unwrap_err();
        assert_eq!(missing.code, IpcErrorCode::NotFound);
        assert_eq!(missing.detail.as_deref(), Some("registration_not_found"));
        env.app
            .archive_registration(&registration_id, false)
            .unwrap();
        let archived = env.app.get_plugin_kv(&registration_id, "lastQuery").unwrap_err();
        assert_eq!(archived.code, IpcErrorCode::Conflict);
        assert_eq!(archived.detail.as_deref(), Some("registration_archived"));
    }

    #[test]
    fn send_plugin_notification_enforces_permission_validation_routing_and_rate_limit() {
        use chrono::Timelike;

        let env = TestEnv::new("plugin-notify");
        let (_pkg, registration_id) = bridge_plugin_fixture(&env, "notify", &["notify"]);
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
        let payload = |level: &str, title: &str, message: &str| PluginNotificationPayload {
            level: level.to_string(),
            title: title.to_string(),
            message: message.to_string(),
        };

        // Payload validation (level, title 1..=120, message 1..=1000).
        for bad in [
            payload("debug", "标题", "正文"),
            payload("info", "   ", "正文"),
            payload("info", &"标".repeat(121), "正文"),
            payload("warning", "标题", "  "),
            payload("error", "标题", &"文".repeat(1001)),
        ] {
            let error = env
                .app
                .send_plugin_notification(&registration_id, bad)
                .unwrap_err();
            assert_eq!(error.code, IpcErrorCode::Validation);
            assert_eq!(error.detail.as_deref(), Some("invalid_argument"));
        }
        assert_eq!(activity_count(), 0);

        // Explicit `notify` permission is required (PMSP §27.3 / doc/03 §27.3).
        env.app
            .set_plugin_permissions(&registration_id, Vec::new(), false)
            .unwrap();
        let denied = env
            .app
            .send_plugin_notification(
                &registration_id,
                payload("info", "标题", "正文"),
            )
            .unwrap_err();
        assert_eq!(denied.code, IpcErrorCode::Forbidden);
        assert_eq!(denied.detail.as_deref(), Some("forbidden"));
        assert_eq!(activity_count(), 0);
        env.app
            .set_plugin_permissions(&registration_id, vec!["notify".to_string()], true)
            .unwrap();

        // Success registers the plugin registration as the notification source.
        env.app
            .send_plugin_notification(
                &registration_id,
                payload("warning", "备份完成", "1250 个文件已备份"),
            )
            .unwrap();
        assert_eq!(activity_count(), 1);
        let activity_rows = env
            .app
            .lifecycle()
            .database()
            .read_json(
                "SELECT entity_id, message, payload_json FROM activities
                 WHERE entity_type = 'notify' ORDER BY id",
                &[],
            )
            .unwrap();
        assert_eq!(activity_rows[0]["entity_id"], json!(registration_id));
        assert_eq!(activity_rows[0]["message"], json!("备份完成"));
        let stored: Value =
            serde_json::from_str(activity_rows[0]["payload_json"].as_str().unwrap()).unwrap();
        assert_eq!(stored["source"], json!(format!("registration:{registration_id}")));
        assert_eq!(stored["level"], json!("warning"));
        assert_eq!(stored["title"], json!("备份完成"));
        assert_eq!(stored["message"], json!("1250 个文件已备份"));
        assert_eq!(stored["entityType"], json!("activity"));
        assert_eq!(stored["route"], json!("/activity"));
        assert_eq!(stored["activation"]["entityType"], json!("activity"));
        assert_eq!(stored["activation"]["entityId"], json!(registration_id));

        // Route matching + quiet hours suppress external delivery but keep Activity.
        let channel = env
            .app
            .create_notification_channel(NotificationChannelInput::webhook(
                "Plugin webhook",
                "https://hooks.example.test/plugin",
            ))
            .unwrap();
        env.app
            .create_notification_route(NotificationRouteInput {
                name: "Plugin source".to_string(),
                enabled: true,
                sort_order: 1,
                source_scope: RouteSourceScope::Registrations,
                source_registration_ids: vec![registration_id.clone()],
                min_level: NotificationLevel::Info,
                target_channel_ids: vec![channel.id.clone()],
            })
            .unwrap();
        let local = t0().with_timezone(&chrono::Local);
        let hour = local.hour();
        env.app
            .update_quiet_hours(QuietHours {
                enabled: true,
                start: format!("{:02}:00", (hour + 23) % 24),
                end: format!("{:02}:00", (hour + 1) % 24),
                allow_error: false,
            })
            .unwrap();
        env.app
            .send_plugin_notification(
                &registration_id,
                payload("info", "静音通知", "免打扰期间仍写 Activity"),
            )
            .unwrap();
        assert_eq!(activity_count(), 2);
        std::thread::sleep(StdDuration::from_millis(60));
        assert_eq!(env.transport.calls().len(), 0, "quiet hours suppress delivery");
        let deliveries = env
            .app
            .get_notification_deliveries(DeliveryQuery {
                channel_id: Some(channel.id.clone()),
                ..DeliveryQuery::default()
            })
            .unwrap();
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0].status, DeliveryStatus::SuppressedQuietHours);

        // Source-level limit is 5 per 60 seconds per registration: the two
        // earlier sends already consumed two slots, so only three of the next
        // five reach the route, while every event stays in Activity.
        env.app
            .update_quiet_hours(QuietHours {
                enabled: false,
                ..QuietHours::default()
            })
            .unwrap();
        for index in 0..5 {
            env.app
                .send_plugin_notification(
                    &registration_id,
                    payload("info", &format!("note-{index}"), "rate limit"),
                )
                .unwrap();
        }
        assert_eq!(activity_count(), 7);
        wait_until("three routed notifications", || {
            (env.transport.calls().len() >= 3).then_some(())
        });
        std::thread::sleep(StdDuration::from_millis(80));
        assert_eq!(
            env.transport.calls().len(),
            3,
            "source-level bucket suppresses the 6th and 7th sends"
        );

        // Unknown registration never publishes.
        let missing = env
            .app
            .send_plugin_notification("missing-reg", payload("info", "标题", "正文"))
            .unwrap_err();
        assert_eq!(missing.code, IpcErrorCode::NotFound);
        assert_eq!(missing.detail.as_deref(), Some("registration_not_found"));
    }

    #[test]
    fn plugin_host_bridge_validates_urls_and_reveal_paths() {
        let env = TestEnv::new("plugin-host");
        let (plugin_pkg, registration_id) = bridge_plugin_fixture(&env, "host", &["host.open"]);

        // -- host.openExternalUrl: only http:// and https:// --
        assert_eq!(
            env.app
                .validate_plugin_open_url(&registration_id, "https://example.com/docs?q=1")
                .unwrap(),
            "https://example.com/docs?q=1"
        );
        assert_eq!(
            env.app
                .validate_plugin_open_url(&registration_id, "http://example.com")
                .unwrap(),
            "http://example.com/"
        );
        let too_long = format!("https://example.com/{}", "a".repeat(2048));
        for bad in [
            "javascript:alert(1)",
            "file:///C:/secret.txt",
            "ftp://example.com/x",
            "",
            "https://",
            "example.com/path",
            "https://example.com/a b",
            " https://example.com",
            "https://example.com/\n",
            too_long.as_str(),
        ] {
            let error = env
                .app
                .validate_plugin_open_url(&registration_id, bad)
                .unwrap_err();
            assert_eq!(error.code, IpcErrorCode::Validation, "url={bad}");
            assert_eq!(error.detail.as_deref(), Some("invalid_argument"));
        }
        env.app
            .set_plugin_permissions(&registration_id, Vec::new(), false)
            .unwrap();
        let denied = env
            .app
            .validate_plugin_open_url(&registration_id, "https://example.com")
            .unwrap_err();
        assert_eq!(denied.code, IpcErrorCode::Forbidden);
        assert_eq!(denied.detail.as_deref(), Some("forbidden"));
        env.app
            .set_plugin_permissions(&registration_id, vec!["host.open".to_string()], true)
            .unwrap();

        // -- host.revealPath: package root, allowedMediaRoots, own artifact only --
        let allowed_root = TempRoot::new("host-reveal-allowed");
        let allowed_dir = allowed_root.path.join("media");
        fs::create_dir_all(&allowed_dir).unwrap();
        let allowed_file = allowed_dir.join("pic.png");
        fs::write(&allowed_file, b"png").unwrap();
        let outside_root = TempRoot::new("host-reveal-outside");
        let outside_file = outside_root.path.join("secret.txt");
        fs::write(&outside_file, b"secret").unwrap();
        env.app
            .set_plugin_media_roots(
                &registration_id,
                vec![allowed_dir.to_string_lossy().into_owned()],
            )
            .unwrap();

        let package_file = plugin_pkg.root.join("run.exe");
        assert_eq!(
            env.app
                .validate_plugin_reveal_path(&registration_id, &package_file.to_string_lossy())
                .unwrap(),
            fs::canonicalize(&package_file).unwrap()
        );
        assert_eq!(
            env.app
                .validate_plugin_reveal_path(&registration_id, &allowed_file.to_string_lossy())
                .unwrap(),
            fs::canonicalize(&allowed_file).unwrap()
        );
        let outside_err = env
            .app
            .validate_plugin_reveal_path(&registration_id, &outside_file.to_string_lossy())
            .unwrap_err();
        assert_eq!(outside_err.code, IpcErrorCode::Forbidden);
        assert_eq!(outside_err.detail.as_deref(), Some("forbidden"));

        let missing_inside = allowed_dir.join("missing.png");
        let missing = env
            .app
            .validate_plugin_reveal_path(&registration_id, &missing_inside.to_string_lossy())
            .unwrap_err();
        assert_eq!(missing.code, IpcErrorCode::NotFound);
        assert_eq!(missing.detail.as_deref(), Some("not_found"));
        let missing_outside = outside_root.path.join("missing.txt");
        let missing_outside_err = env
            .app
            .validate_plugin_reveal_path(&registration_id, &missing_outside.to_string_lossy())
            .unwrap_err();
        assert_eq!(missing_outside_err.code, IpcErrorCode::Forbidden);

        for bad in [
            "relative\\path.txt".to_string(),
            "\\\\server\\share\\a.txt".to_string(),
            "\\\\?\\C:\\Windows\\win.ini".to_string(),
            "".to_string(),
        ] {
            let error = env
                .app
                .validate_plugin_reveal_path(&registration_id, &bad)
                .unwrap_err();
            assert_eq!(error.code, IpcErrorCode::Validation, "path={bad}");
            assert_eq!(error.detail.as_deref(), Some("invalid_argument"));
        }

        // Own-run artifact outside allowed roots is revealable; another
        // registration's artifact path is not.
        let task_pkg = TempPackage::task("host-reveal-target");
        let (task_registration_id, task_definition_id) =
            env.register_task(&task_pkg, OverlapPolicy::Skip);
        let other_root = TempRoot::new("host-reveal-other");
        let other_artifact_file = other_root.path.join("other.txt");
        fs::write(&other_artifact_file, b"other").unwrap();
        let ts = "2026-01-01T00:00:00.000Z";
        let db = env.lifecycle.database();
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO task_requests
                     (id, registration_id, trigger_type, principal_type, principal_id,
                      package_generation, inputs_digest, outcome, status, created_at, updated_at)
                 VALUES ('req-host-art', ?1, 'plugin', 'plugin', ?2, 0, '{}', 'started',
                         'started', ?3, ?3)",
                params![task_registration_id, registration_id, ts],
            )?;
            tx.execute(
                "INSERT INTO executions
                     (id, task_id, request_id, state, attempt_count, started_at, finished_at,
                      created_at, updated_at)
                 VALUES ('exec-host-art', ?1, 'req-host-art', 'succeeded', 1, ?2, ?2, ?2, ?2)",
                params![task_definition_id, ts],
            )?;
            tx.execute(
                "INSERT INTO artifacts
                     (id, execution_id, run_id, kind, path, label, available, truncated, created_at)
                 VALUES ('art-own', 'exec-host-art', NULL, 'file', ?1, 'Output', 1, 0, ?2)",
                params![outside_file.to_string_lossy(), ts],
            )?;
            tx.execute(
                "INSERT INTO task_requests
                     (id, registration_id, trigger_type, principal_type, principal_id,
                      package_generation, inputs_digest, outcome, status, created_at, updated_at)
                 VALUES ('req-host-other', ?1, 'plugin', 'plugin', 'other-plugin', 0, '{}',
                         'started', 'started', ?2, ?2)",
                params![task_registration_id, ts],
            )?;
            tx.execute(
                "INSERT INTO executions
                     (id, task_id, request_id, state, attempt_count, started_at, finished_at,
                      created_at, updated_at)
                 VALUES ('exec-host-other', ?1, 'req-host-other', 'succeeded', 1, ?2, ?2, ?2, ?2)",
                params![task_definition_id, ts],
            )?;
            tx.execute(
                "INSERT INTO artifacts
                     (id, execution_id, run_id, kind, path, label, available, truncated, created_at)
                 VALUES ('art-other', 'exec-host-other', NULL, 'file', ?1, 'Output', 1, 0, ?2)",
                params![other_artifact_file.to_string_lossy(), ts],
            )?;
            Ok(())
        })
        .unwrap();
        assert_eq!(
            env.app
                .validate_plugin_reveal_path(&registration_id, &outside_file.to_string_lossy())
                .unwrap(),
            fs::canonicalize(&outside_file).unwrap()
        );
        let foreign = env
            .app
            .validate_plugin_reveal_path(
                &registration_id,
                &other_artifact_file.to_string_lossy(),
            )
            .unwrap_err();
        assert_eq!(foreign.code, IpcErrorCode::Forbidden);
        assert_eq!(foreign.detail.as_deref(), Some("forbidden"));
    }
