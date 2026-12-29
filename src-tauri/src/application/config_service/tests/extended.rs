use super::*;
use super::fixtures::*;
#[test]
fn import_previews_applies_and_redacts_extended_modules_atomically() {
    let root = TempRoot::new("import-extended");
    let db = db();
    let service = ConfigService::new(&db);
    let task_dir = input_task_package(&root, "task", "home.example.cfg", "Config Task");
    let plugin_dir = config_plugin_package(&root, "plugin", "work.example.cfg", "Config Plugin");
    let doc = json!({
        "formatVersion": 3,
        "exportedAt": "2026-12-24T08:00:00Z",
        "settings": {
            "quietHours": {
                "enabled": true,
                "start": "21:00",
                "end": "06:00",
                "allowError": true
            },
            "gateway": {
                "enabled": true,
                "autoStart": true,
                "port": 18081,
                "listenHost": "127.0.0.1"
            },
            "notificationChannels": [
                {
                    "name": "Windows desktop notifications",
                    "type": "windows_native",
                    "enabled": true,
                    "params": {},
                    "timeoutSeconds": 10,
                    "rateLimitPerMinute": 20,
                    "followQuietHours": true,
                    "credentialsRedacted": true
                },
                {
                    "name": "Ops Webhook",
                    "type": "webhook",
                    "enabled": true,
                    "params": { "url": "https://hooks.example.test/ops" },
                    "timeoutSeconds": 15,
                    "rateLimitPerMinute": 7,
                    "followQuietHours": false,
                    "credentialsRedacted": true
                }
            ],
            "notificationRoutes": [
                {
                    "name": "Default desktop notifications",
                    "enabled": true,
                    "sortOrder": 0,
                    "sourceScope": "all",
                    "minLevel": "info",
                    "channelNames": ["Windows desktop notifications"]
                },
                {
                    "name": "Ops errors",
                    "enabled": true,
                    "sortOrder": 5,
                    "sourceScope": "tasks",
                    "minLevel": "error",
                    "channelNames": ["Ops Webhook", "Windows desktop notifications"]
                }
            ],
            "aiProviders": [{
                "name": "Local Ollama",
                "baseUrl": "http://127.0.0.1:11434/v1",
                "enabled": true,
                "timeoutSeconds": 30,
                "models": ["qwen2.5:7b"],
                "credentialsRedacted": true
            }],
            "modelRoutes": [{
                "alias": "fast",
                "enabled": true,
                "targets": [{ "providerName": "Local Ollama", "model": "qwen2.5:7b" }]
            }],
            "externalCallers": [{
                "name": "QQ Bot",
                "enabled": true,
                "controlRpmLimit": 90,
                "tokenPrefix": "pmx_imported",
                "defaultModel": "fast",
                "allowedModels": ["fast"],
                "maxConcurrentStreams": 2,
                "rpmLimit": 10,
                "dailyRequestLimit": 100,
                "dailyTokenLimit": 500,
                "maxTokensPerRequest": 1024,
                "credentialsRedacted": true
            }]
        },
        "registrations": [
            {
                "manifestId": "home.example.cfg",
                "directory": task_dir.to_string_lossy(),
                "displayName": "Cfg Task",
                "kind": "task",
                "enabledSchedule": true,
                "schedule": { "type": "daily", "time": "04:00", "timeZone": "Asia/Shanghai" },
                "scheduledInputs": { "query": "backup", "count": 3 },
                "taskPolicy": { "maxRetries": 2 },
                "aiPolicy": {
                    "enabled": true,
                    "defaultModel": "fast",
                    "allowedModels": ["fast"],
                    "maxConcurrentStreams": 2,
                    "rpmLimit": 30,
                    "dailyRequestLimit": 200,
                    "dailyTokenLimit": 1000,
                    "maxTokensPerRequest": 2048
                },
                "grants": [
                    {
                        "principalType": "external_caller",
                        "externalCallerName": "QQ Bot",
                        "grants": { "read": true, "trigger": true, "stop": false }
                    },
                    {
                        "principalType": "plugin",
                        "principalManifestId": "work.example.cfg",
                        "grants": { "read": true, "trigger": false, "stop": true }
                    }
                ]
            },
            {
                "manifestId": "work.example.cfg",
                "directory": plugin_dir.to_string_lossy(),
                "displayName": "Cfg Plugin",
                "kind": "plugin",
                "widgetOrder": ["w1"],
                "enabledSlots": ["sidebarPage:main"],
                "grantedPermissions": ["actions", "notify"],
                "authorizedTargets": [{
                    "slotType": "detailTab",
                    "slotId": "tab1",
                    "target": { "manifestIds": ["home.example.cfg"] }
                }],
                "allowedMediaRoots": ["D:\\Outputs"],
                "grants": []
            }
        ]
    })
    .to_string();
    let preview = service.preview_import(&doc).unwrap();
    assert!(preview.unsupported_modules.is_empty(), "{preview:?}");
    assert!(preview.can_apply);
    let diff_fields: Vec<&str> = preview
        .settings_diff
        .iter()
        .map(|change| change.field.as_str())
        .collect();
    for expected in [
        "quietHours",
        "gateway",
        "notificationChannels",
        "notificationRoutes",
        "aiProviders",
        "modelRoutes",
        "externalCallers",
    ] {
        assert!(diff_fields.contains(&expected), "missing {expected} in {diff_fields:?}");
    }
    let preview_webhook = preview.settings_diff
        .iter()
        .find(|change| change.field == "notificationChannels")
        .and_then(|change| change.incoming.as_array())
        .and_then(|items| items.iter().find(|item| item["name"] == "Ops Webhook"))
        .unwrap();
    assert_eq!(preview_webhook["enabled"], false);
    let preview_provider = preview.settings_diff
        .iter()
        .find(|change| change.field == "aiProviders")
        .and_then(|change| change.incoming.as_array())
        .and_then(|items| items.iter().find(|item| item["name"] == "Local Ollama"))
        .unwrap();
    assert_eq!(preview_provider["enabled"], false);
    let preview_caller = preview.settings_diff
        .iter()
        .find(|change| change.field == "externalCallers")
        .and_then(|change| change.incoming.as_array())
        .and_then(|items| items.iter().find(|item| item["name"] == "QQ Bot"))
        .unwrap();
    assert_eq!(preview_caller["enabled"], false);
    assert_eq!(
        preview.registrations[0].scheduled_inputs,
        Some(json!({ "query": "backup", "count": 3 }))
    );
    assert!(preview.registrations[0].ai_policy.is_some());
    assert_eq!(
        preview.registrations[1].enabled_slots,
        Some(vec!["sidebarPage:main".to_string()])
    );

    // Local module state participates in the preview fingerprint.
    db.with_write_txn(|tx| {
        tx.execute(
            "INSERT INTO settings (key, value_json) VALUES ('quiet_hours', ?1)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
            rusqlite::params![json!({
                "enabled": true,
                "start": "23:30",
                "end": "05:15",
                "allowError": false
            })
            .to_string()],
        )?;
        Ok(())
    })
    .unwrap();
    let stale = service
        .apply_import(&ConfigImportApplyRequest {
            content: doc.clone(),
            preview_token: preview.preview_token.clone(),
            apply_settings: true,
            decisions: vec![
                decision(0, ConfigImportAction::Add, None, true, false),
                decision(1, ConfigImportAction::Add, None, true, false),
            ],
        })
        .unwrap_err();
    assert_eq!(stale.code, ConfigErrorCode::Conflict);
    assert_eq!(stale.detail.as_deref(), Some("preview_stale"));

    let fresh = service.preview_import(&doc).unwrap();
    let applied = service
        .apply_import(&ConfigImportApplyRequest {
            content: doc.clone(),
            preview_token: fresh.preview_token,
            apply_settings: true,
            decisions: vec![
                decision(0, ConfigImportAction::Add, None, true, false),
                decision(1, ConfigImportAction::Add, None, true, false),
            ],
        })
        .unwrap();
    assert!(applied.applied_settings);
    assert_eq!(applied.registrations.len(), 2);

    let settings_rows = |key: &str| -> Value {
        let rows = db
            .read_json("SELECT value_json FROM settings WHERE key = ?1", &[&key])
            .unwrap();
        serde_json::from_str(rows[0]["value_json"].as_str().unwrap()).unwrap()
    };
    assert_eq!(
        settings_rows("quiet_hours"),
        json!({ "enabled": true, "start": "21:00", "end": "06:00", "allowError": true })
    );
    assert_eq!(
        settings_rows("gateway"),
        json!({ "enabled": false, "autoStart": true, "port": 18081, "listenHost": "127.0.0.1" })
    );

    let channels = db
        .read_json(
            "SELECT id, name, channel_type, enabled, params_json,
                    credential_ciphertext IS NULL AS no_credential,
                    timeout_seconds, rate_limit_per_minute, follow_quiet_hours, built_in
             FROM notification_channels ORDER BY name",
            &[],
        )
        .unwrap();
    let ops = channels.iter().find(|row| row["name"] == "Ops Webhook").unwrap();
    assert_eq!(ops["channel_type"], "webhook");
    assert_eq!(ops["enabled"], 0, "redacted channel is forced disabled");
    assert_eq!(ops["no_credential"], 1);
    assert_eq!(ops["timeout_seconds"], 15);
    assert_eq!(ops["rate_limit_per_minute"], 7);
    assert_eq!(ops["follow_quiet_hours"], 0);
    let native = channels
        .iter()
        .find(|row| row["channel_type"] == "windows_native")
        .unwrap();
    assert_eq!(native["id"], "windows_native");
    assert_eq!(native["enabled"], 1);

    let routes = db
        .read_json(
            "SELECT id, name, enabled, sort_order, source_scope, min_level,
                    target_channel_ids_json, built_in
             FROM notification_routes ORDER BY sort_order, id",
            &[],
        )
        .unwrap();
    let ops_route = routes.iter().find(|row| row["name"] == "Ops errors").unwrap();
    assert_eq!(ops_route["enabled"], 1);
    assert_eq!(ops_route["sort_order"], 5);
    assert_eq!(ops_route["source_scope"], "tasks");
    assert_eq!(ops_route["min_level"], "error");
    let route_targets: Value =
        serde_json::from_str(ops_route["target_channel_ids_json"].as_str().unwrap()).unwrap();
    let route_targets = route_targets.as_array().unwrap();
    assert_eq!(route_targets.len(), 2);
    assert!(route_targets.contains(&json!(ops["id"].as_str().unwrap())));
    assert!(route_targets.contains(&json!("windows_native")));

    let providers = db
        .read_json(
            "SELECT id, name, enabled, api_key_ciphertext IS NULL AS no_key,
                    timeout_seconds, models_json, base_url
             FROM ai_providers",
            &[],
        )
        .unwrap();
    assert_eq!(providers.len(), 1);
    let provider = &providers[0];
    assert_eq!(provider["name"], "Local Ollama");
    assert_eq!(provider["enabled"], 0, "redacted provider is forced disabled");
    assert_eq!(provider["no_key"], 1);
    assert_eq!(provider["timeout_seconds"], 30);
    assert_eq!(provider["base_url"], "http://127.0.0.1:11434/v1");

    let model_routes = db
        .read_json("SELECT alias, enabled, targets_json FROM ai_model_routes", &[])
        .unwrap();
    assert_eq!(model_routes.len(), 1);
    assert_eq!(model_routes[0]["alias"], "fast");
    assert_eq!(model_routes[0]["enabled"], 1);
    let targets: Value =
        serde_json::from_str(model_routes[0]["targets_json"].as_str().unwrap()).unwrap();
    assert_eq!(targets[0]["providerId"], provider["id"]);
    assert_eq!(targets[0]["model"], "qwen2.5:7b");

    let callers = db
        .read_json(
            "SELECT id, name, enabled, token_hash IS NULL AS no_hash, token_prefix,
                    control_rpm_limit, default_model, allowed_models_json,
                    max_concurrent_streams, rpm_limit, daily_request_limit,
                    daily_token_limit, max_tokens_per_request
             FROM external_callers",
            &[],
        )
        .unwrap();
    assert_eq!(callers.len(), 1);
    let caller = &callers[0];
    assert_eq!(caller["name"], "QQ Bot");
    assert_eq!(caller["enabled"], 0, "redacted caller is forced disabled");
    assert_eq!(caller["no_hash"], 1);
    assert_eq!(caller["token_prefix"], "pmx_imported");
    assert_eq!(caller["control_rpm_limit"], 90);
    assert_eq!(caller["default_model"], "fast");
    assert_eq!(caller["max_concurrent_streams"], 2);
    assert_eq!(caller["rpm_limit"], 10);
    assert_eq!(caller["daily_request_limit"], 100);
    assert_eq!(caller["daily_token_limit"], 500);
    assert_eq!(caller["max_tokens_per_request"], 1024);

    let task_row = db
        .read_json(
            "SELECT id, kind, trusted, permissions_json, enabled_slots_json
             FROM registered_scripts WHERE manifest_id = 'home.example.cfg'",
            &[],
        )
        .unwrap();
    assert_eq!(task_row[0]["kind"], "task");
    assert_eq!(task_row[0]["trusted"], 1);
    let task_id = task_row[0]["id"].as_str().unwrap();
    let schedule_rows = db
        .read_json(
            "SELECT scheduled_inputs_json, enabled FROM schedules
             WHERE task_id = (SELECT id FROM task_definitions WHERE registration_id = ?1)",
            &[&task_id],
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(
            schedule_rows[0]["scheduled_inputs_json"].as_str().unwrap()
        )
        .unwrap(),
        json!({ "query": "backup", "count": 3 })
    );
    let policies = db
        .read_json(
            "SELECT enabled, default_model, allowed_models_json, max_concurrent_streams,
                    rpm_limit, daily_request_limit, daily_token_limit, max_tokens_per_request
             FROM script_ai_policies WHERE registration_id = ?1",
            &[&task_id],
        )
        .unwrap();
    assert_eq!(policies.len(), 1);
    assert_eq!(policies[0]["enabled"], 1);
    assert_eq!(policies[0]["default_model"], "fast");
    assert_eq!(policies[0]["max_tokens_per_request"], 2048);

    let plugin_row = db
        .read_json(
            "SELECT id, permissions_json, enabled_slots_json, widget_order_json,
                    authorized_targets_json, allowed_media_roots_json
             FROM registered_scripts WHERE manifest_id = 'work.example.cfg'",
            &[],
        )
        .unwrap();
    let plugin_id = plugin_row[0]["id"].as_str().unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(plugin_row[0]["permissions_json"].as_str().unwrap())
            .unwrap(),
        json!(["actions", "notify"])
    );
    let enabled_slots: Value = serde_json::from_str(
        plugin_row[0]["enabled_slots_json"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(enabled_slots["sidebarPages"]["main"], true);
    assert_eq!(enabled_slots["dashboardWidgets"]["w1"], false);
    assert_eq!(
        serde_json::from_str::<Value>(plugin_row[0]["widget_order_json"].as_str().unwrap())
            .unwrap(),
        json!(["w1"])
    );
    assert_eq!(
        serde_json::from_str::<Value>(
            plugin_row[0]["authorized_targets_json"].as_str().unwrap()
        )
        .unwrap(),
        json!([{
            "slotId": "tab1",
            "manifestIds": ["home.example.cfg"],
            "kinds": []
        }])
    );
    assert_eq!(
        serde_json::from_str::<Value>(
            plugin_row[0]["allowed_media_roots_json"].as_str().unwrap()
        )
        .unwrap(),
        json!(["D:\\Outputs"])
    );

    let grants = db
        .read_json(
            "SELECT principal_type, principal_id, can_read, can_trigger, can_stop
             FROM caller_script_permissions WHERE registration_id = ?1
             ORDER BY principal_type",
            &[&task_id],
        )
        .unwrap();
    assert_eq!(grants.len(), 2);
    assert_eq!(grants[0]["principal_type"], "external_caller");
    assert_eq!(grants[0]["principal_id"], caller["id"]);
    assert_eq!(grants[0]["can_read"], 1);
    assert_eq!(grants[0]["can_trigger"], 1);
    assert_eq!(grants[0]["can_stop"], 0);
    assert_eq!(grants[1]["principal_type"], "plugin");
    assert_eq!(grants[1]["principal_id"], plugin_id);
    assert_eq!(grants[1]["can_read"], 1);
    assert_eq!(grants[1]["can_trigger"], 0);
    assert_eq!(grants[1]["can_stop"], 1);
    assert_eq!(count(&db, "executions"), 0);
    assert_eq!(count(&db, "service_sessions"), 0);

    let exported = service.export_config().unwrap();
    validate_v3(&exported).expect("re-export after import must stay schema-valid");
    assert!(!exported.to_string().contains("pmx_imported_token"));
}


#[test]
fn import_validates_scheduled_inputs_presets_and_extended_module_references() {
    let root = TempRoot::new("import-validation");
    let db = db();
    let service = ConfigService::new(&db);
    let task_dir = input_task_package(&root, "task", "home.example.cfg", "Config Task");
    let base = json!({
        "formatVersion": 3,
        "exportedAt": "2026-12-24T08:00:00Z",
        "settings": {},
        "registrations": [{
            "manifestId": "home.example.cfg",
            "directory": task_dir.to_string_lossy(),
            "displayName": "Config Task",
            "kind": "task",
            "enabledSchedule": true,
            "schedule": { "type": "daily", "time": "04:00", "timeZone": "Asia/Shanghai" },
            "scheduledInputs": { "query": "backup", "count": 3 }
        }]
    });
    let preview = service.preview_import(&base.to_string()).unwrap();
    assert!(preview.unsupported_modules.is_empty());
    for bad_inputs in [
        json!({ "query": "backup", "count": 9 }),
        json!({ "query": "backup", "secretToken": "leak" }),
        json!({ "query": "backup", "unknown": "x" }),
    ] {
        let mut doc = base.clone();
        doc["registrations"][0]["scheduledInputs"] = bad_inputs;
        let error = service.preview_import(&doc.to_string()).unwrap_err();
        assert_eq!(error.code, ConfigErrorCode::Validation);
        assert_eq!(error.detail.as_deref(), Some("invalid_scheduled_inputs"));
    }

    let valid = json!({
        "formatVersion": 3,
        "exportedAt": "2026-12-24T08:00:00Z",
        "settings": {
            "theme": "system",
            "notificationChannels": [{
                "name": "Hook",
                "type": "webhook",
                "enabled": false,
                "params": { "url": "https://hooks.example.test/x" },
                "credentialsRedacted": true
            }],
            "notificationRoutes": [{
                "name": "Hook route",
                "channelNames": ["Hook"]
            }],
            "aiProviders": [{
                "name": "Provider",
                "baseUrl": "https://provider.example.test/v1",
                "credentialsRedacted": true
            }],
            "modelRoutes": [{
                "alias": "fast",
                "targets": [{ "providerName": "Provider", "model": "m" }]
            }],
            "externalCallers": [{
                "name": "Bot",
                "credentialsRedacted": true
            }]
        },
        "registrations": []
    });
    let valid_preview = service.preview_import(&valid.to_string()).unwrap();
    assert!(valid_preview.unsupported_modules.is_empty());
    assert!(valid_preview.can_apply);

    let mut bad_channel = valid.clone();
    bad_channel["settings"]["notificationChannels"][0]["params"]["token"] = json!("plain");
    let error = service.preview_import(&bad_channel.to_string()).unwrap_err();
    assert_eq!(error.code, ConfigErrorCode::Validation);
    assert_eq!(error.detail.as_deref(), Some("credentials_forbidden"));

    let mut bad_provider = valid.clone();
    bad_provider["settings"]["aiProviders"][0]["apiKey"] = json!("sk-test");
    let error = service.preview_import(&bad_provider.to_string()).unwrap_err();
    assert_eq!(error.code, ConfigErrorCode::Validation);
    assert_eq!(error.detail.as_deref(), Some("credentials_forbidden"));

    for key in ["token", "secret", "token_hash", "tokenHash"] {
        let mut bad_caller = valid.clone();
        bad_caller["settings"]["externalCallers"][0][key] = json!("credential");
        let error = service.preview_import(&bad_caller.to_string()).unwrap_err();
        assert_eq!(error.code, ConfigErrorCode::Validation, "key {key}");
        assert_eq!(error.detail.as_deref(), Some("credentials_forbidden"), "key {key}");
    }

    let mut missing_channel = valid.clone();
    missing_channel["settings"]["notificationRoutes"][0]["channelNames"] = json!(["Missing"]);
    let error = service.preview_import(&missing_channel.to_string()).unwrap_err();
    assert_eq!(error.code, ConfigErrorCode::Validation);

    let mut missing_provider = valid.clone();
    missing_provider["settings"]["modelRoutes"][0]["targets"][0]["providerName"] =
        json!("Missing");
    let error = service.preview_import(&missing_provider.to_string()).unwrap_err();
    assert_eq!(error.code, ConfigErrorCode::Validation);

    let mut plugin_fields = base.clone();
    plugin_fields["registrations"][0]["grantedPermissions"] = json!(["actions"]);
    let error = service.preview_import(&plugin_fields.to_string()).unwrap_err();
    assert_eq!(error.code, ConfigErrorCode::Validation);
}

