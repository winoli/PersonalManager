use super::*;

    // -- Config export / import -------------------------------------------

    #[test]
    fn config_commands_export_preview_apply_and_map_errors() {
        let env = TestEnv::new("config-commands");
        let exported = env.app.export_config().unwrap();
        assert_eq!(exported["formatVersion"], 3);
        assert!(exported["settings"].is_object());
        assert!(exported["registrations"].is_array());
        assert!(exported["settings"]["quietHours"].is_object());
        assert!(exported["settings"]["gateway"].is_object());
        assert!(exported["settings"]["notificationChannels"].is_array());
        assert!(exported["settings"]["notificationRoutes"].is_array());
        assert!(exported["settings"]["aiProviders"].is_array());
        assert!(exported["settings"]["modelRoutes"].is_array());
        assert!(exported["settings"]["externalCallers"].is_array());

        let pkg = TempPackage::task("cfg");
        let content = json!({
            "formatVersion": 3,
            "exportedAt": "2026-12-24T08:00:00Z",
            "settings": {
                "theme": "notion-linear",
                "density": "compact",
                "quietHours": {
                    "enabled": true,
                    "start": "22:00",
                    "end": "07:00",
                    "allowError": true
                },
                "gateway": {
                    "port": 17891,
                    "autoStart": false,
                    "listenHost": "127.0.0.1"
                }
            },
            "registrations": [{
                "manifestId": "pm.test.commands.cfg",
                "directory": pkg.root.to_string_lossy(),
                "displayName": "Imported Commands Task",
                "kind": "task",
                "taskPolicy": { "maxRetries": 2 }
            }]
        })
        .to_string();
        let preview = env.app.preview_config_import(&content).unwrap();
        assert_eq!(preview.format_version, 3);
        assert!(preview.can_apply);
        assert!(preview.unsupported_modules.is_empty());
        assert!(preview
            .settings_diff
            .iter()
            .any(|change| change.field == "quietHours"));
        assert!(preview
            .settings_diff
            .iter()
            .any(|change| change.field == "gateway"));
        let result = env
            .app
            .apply_config_import(ConfigImportApplyRequest {
                content: content.clone(),
                preview_token: preview.preview_token.clone(),
                apply_settings: true,
                decisions: vec![ConfigImportDecision {
                    index: 0,
                    action: ConfigImportAction::Add,
                    directory: None,
                    trust_confirmed: true,
                    auto_start_confirmed: false,
                }],
            })
            .unwrap();
        assert!(result.applied_settings);
        assert_eq!(result.registrations[0].action, ConfigImportAction::Add);
        assert!(result.registrations[0].registration_id.is_some());
        let settings = env.app.get_appearance_settings().unwrap();
        assert_eq!(settings.theme, "notion-linear");
        assert_eq!(settings.density, "compact");
        let quiet = env.app.get_quiet_hours().unwrap();
        assert!(quiet.enabled);
        assert_eq!(quiet.start, "22:00");
        assert_eq!(quiet.end, "07:00");
        let gateway = env.app.get_gateway_settings().unwrap();
        assert_eq!(gateway.port, 17891);
        assert!(!gateway.auto_start);

        let invalid = env.app.preview_config_import("{not json").unwrap_err();
        assert_eq!(invalid.code, IpcErrorCode::Validation);
        assert_eq!(invalid.detail.as_deref(), Some("invalid_json"));
        assert!(!invalid.retryable);

        // Package changed after preview -> conflict mapping with retryable.
        let second = TempPackage::task("cfg2");
        let content2 = json!({
            "formatVersion": 3,
            "exportedAt": "2026-12-24T08:00:00Z",
            "settings": {},
            "registrations": [{
                "manifestId": "pm.test.commands.cfg2",
                "directory": second.root.to_string_lossy(),
                "displayName": "Second",
                "kind": "task"
            }]
        })
        .to_string();
        let preview2 = env.app.preview_config_import(&content2).unwrap();
        fs::write(
            second.root.join("manifest.json"),
            json!({
                "manifestVersion": 1,
                "protocolVersion": "1.0",
                "id": "pm.test.commands.cfg2",
                "name": "Changed After Preview",
                "version": "1.0.0",
                "kind": "task",
                "entry": { "executable": "./run.exe", "args": ["--fixture"], "workingDirectory": "." }
            })
            .to_string(),
        )
        .unwrap();
        let stale = env
            .app
            .apply_config_import(ConfigImportApplyRequest {
                content: content2,
                preview_token: preview2.preview_token,
                apply_settings: false,
                decisions: vec![ConfigImportDecision {
                    index: 0,
                    action: ConfigImportAction::Add,
                    directory: None,
                    trust_confirmed: true,
                    auto_start_confirmed: false,
                }],
            })
            .unwrap_err();
        assert_eq!(stale.code, IpcErrorCode::Conflict);
        assert_eq!(stale.detail.as_deref(), Some("preview_stale"));
        assert!(stale.retryable);
    }
