use super::*;
use super::fixtures::*;
#[test]
fn export_emits_redacted_v3_from_supported_domains_only() {
    let root = TempRoot::new("export");
    let db = db();
    let models = ReadModels::new(db.clone());
    models
        .update_appearance_settings(&UpdateAppearanceSettingsRequest {
            theme: Some("cyberpunk-2077".to_string()),
            preferred_light_theme: Some("notion-linear".to_string()),
            preferred_dark_theme: Some("cyberpunk-2077".to_string()),
            density: Some("compact".to_string()),
        })
        .unwrap();

    let task_dir = task_package(&root, "task", "home.example.backup", "Backup");
    let task_policy = TaskPolicy {
        max_retries: 3,
        timeout_seconds: Some(3600),
        overlap_policy: OverlapPolicy::QueueOne,
        max_parallel_executions: 2,
        ..Default::default()
    };
    let task = register_task(&db, &task_dir, "Daily Backup", task_policy);
    insert_daily_schedule(&db, task.task_definition_id.as_deref().unwrap(), true);

    let service_dir = service_package(&root, "service", "home.example.media", "Media");
    let service_policy = ServicePolicy {
        auto_start: true,
        ready_timeout_seconds: 45,
        auto_restart_enabled: true,
        restart_backoff_seconds: vec![5, 10],
        ..Default::default()
    };
    let service = register_service(&db, &service_dir, "Media Server", service_policy);

    let plugin_dir = plugin_package(&root, "plugin", "home.example.studio", "Studio");
    let plugin = RegistrationService::new(&db)
        .register(
            RegisterRequest::new(&plugin_dir)
                .with_trust_confirmed(true)
                .with_display_name("Studio Plugin"),
        )
        .unwrap();

    let archived_dir = task_package(&root, "archived", "home.example.archived", "Archived");
    let archived = register_task(&db, &archived_dir, "Archived Task", TaskPolicy::default());
    RegistrationService::new(&db)
        .archive(&archived.id)
        .unwrap();

    // Internal cursor + credential-like + future scalar settings.
    db.with_write_txn(|tx| {
        tx.execute(
            "INSERT INTO settings (key, value_json) VALUES
                ('notification_read_through_id', '9'),
                ('apiKey', '\"secret-value\"'),
                ('futureScalar', '\"kept\"')
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
            [],
        )?;
        Ok(())
    })
    .unwrap();

    let doc = ConfigService::new(&db).export_config().unwrap();
    validate_v3(&doc).expect("export must satisfy schemas/config-export/v3.schema.json");
    assert_eq!(doc["formatVersion"], 3);
    chrono::DateTime::parse_from_rfc3339(doc["exportedAt"].as_str().unwrap()).unwrap();
    assert_eq!(doc["settings"]["theme"], "cyberpunk-2077");
    assert_eq!(doc["settings"]["preferredLightTheme"], "notion-linear");
    assert_eq!(doc["settings"]["preferredDarkTheme"], "cyberpunk-2077");
    assert_eq!(doc["settings"]["density"], "compact");
    assert!(doc["settings"].get("notification_read_through_id").is_none());
    assert!(doc["settings"].get("apiKey").is_none());
    assert_eq!(doc["settings"]["futureScalar"], "kept");
    let serialized = doc.to_string();
    assert!(!serialized.contains("notification_read_through_id"));
    assert!(!serialized.contains("secret-value"));

    let registrations = doc["registrations"].as_array().unwrap();
    assert_eq!(registrations.len(), 3, "archived registration is history");
    let by_id = |manifest_id: &str| {
        registrations
            .iter()
            .find(|entry| entry["manifestId"] == manifest_id)
            .unwrap()
    };

    let exported_task = by_id("home.example.backup");
    assert_eq!(exported_task["displayName"], "Daily Backup");
    assert_eq!(exported_task["kind"], "task");
    assert_eq!(exported_task["directory"], canonical(&task_dir));
    assert_eq!(exported_task["enabledSchedule"], true);
    assert_eq!(exported_task["schedule"]["type"], "daily");
    assert_eq!(exported_task["schedule"]["time"], "04:00");
    assert_eq!(exported_task["schedule"]["timeZone"], "Asia/Shanghai");
    assert_eq!(exported_task["taskPolicy"]["maxRetries"], 3);
    assert_eq!(exported_task["taskPolicy"]["timeoutSeconds"], 3600);
    assert_eq!(exported_task["taskPolicy"]["overlapPolicy"], "queue_one");
    assert_eq!(exported_task["taskPolicy"]["maxParallelExecutions"], 2);

    let exported_service = by_id("home.example.media");
    assert_eq!(exported_service["kind"], "service");
    assert_eq!(exported_service["servicePolicy"]["autoStart"], true);
    assert_eq!(exported_service["servicePolicy"]["readyTimeoutSeconds"], 45);
    assert_eq!(exported_service["servicePolicy"]["autoRestart"], true);
    assert_eq!(
        exported_service["servicePolicy"]["restartBackoffSeconds"],
        json!([5, 10])
    );

    let exported_plugin = by_id("home.example.studio");
    assert_eq!(exported_plugin["kind"], "plugin");
    assert!(exported_plugin.get("devUiUrl").is_none());
    assert!(exported_plugin.get("kv").is_none());
    assert!(exported_plugin.get("pluginKv").is_none());
    assert!(registrations
        .iter()
        .all(|entry| entry["manifestId"] != "home.example.archived"));
    for forbidden in [
        "logs",
        "history",
        "gatewayAuditLedger",
        "artifacts",
        "secret",
        "token",
        "token_hash",
        "tokenHash",
        "apiKey",
    ] {
        assert!(
            !serialized.contains(&format!("\"{forbidden}\"")),
            "export must exclude `{forbidden}`"
        );
    }
    let _ = (task.id, service.id, plugin.id);
}


#[test]
fn export_covers_notifications_gateway_plugins_and_scheduled_inputs_without_credentials() {
    let root = TempRoot::new("export-extended");
    let db = db();
    let task_dir = input_task_package(&root, "task", "home.example.cfg", "Config Task");
    let task = register_task(&db, &task_dir, "Config Task", TaskPolicy::default());
    insert_daily_schedule(&db, task.task_definition_id.as_deref().unwrap(), true);
    let plugin_dir = config_plugin_package(&root, "plugin", "work.example.cfg", "Config Plugin");
    let plugin = RegistrationService::new(&db)
        .register(
            RegisterRequest::new(&plugin_dir)
                .with_trust_confirmed(true)
                .with_display_name("Config Plugin"),
        )
        .unwrap();
    let ts = "2026-01-01T00:00:00.000Z";
    db.with_write_txn(|tx| {
        tx.execute(
            "UPDATE schedules SET scheduled_inputs_json = ?1 WHERE task_id = ?2",
            rusqlite::params![
                r#"{"query":"backup","count":2}"#,
                task.task_definition_id.as_deref().unwrap()
            ],
        )?;
        tx.execute(
            "INSERT INTO notification_channels
                 (id, name, channel_type, enabled, params_json, credential_ciphertext,
                  timeout_seconds, rate_limit_per_minute, follow_quiet_hours, built_in,
                  created_at, updated_at)
             VALUES ('ch-web', 'Webhook', 'webhook', 1, ?1, ?2, 15, 7, 0, 0, ?3, ?3)",
            rusqlite::params![
                r#"{"url":"https://hooks.example.test/x"}"#,
                vec![0xDEu8, 0xAD, 0xBE, 0xEF],
                ts
            ],
        )?;
        tx.execute(
            "INSERT INTO notification_routes
                 (id, name, enabled, sort_order, source_scope, source_registration_ids_json,
                  min_level, target_channel_ids_json, built_in, created_at, updated_at)
             VALUES ('route-err', 'Errors', 1, 5, 'registrations', ?1, 'error', ?2, 0, ?3, ?3)",
            rusqlite::params![
                json!([task.id]).to_string(),
                json!(["windows_native", "ch-web"]).to_string(),
                ts
            ],
        )?;
        tx.execute(
            "INSERT INTO ai_providers
                 (id, name, base_url, api_key_ciphertext, timeout_seconds, enabled,
                  models_json, created_at, updated_at)
             VALUES ('prov-1', 'Local Ollama', 'http://127.0.0.1:11434/v1', ?1, 45, 1, ?2, ?3, ?3)",
            rusqlite::params![
                vec![1u8, 2, 3, 4],
                json!(["qwen2.5:7b"]).to_string(),
                ts
            ],
        )?;
        tx.execute(
            "INSERT INTO ai_model_routes (id, alias, targets_json, enabled, created_at, updated_at)
             VALUES ('route-fast', 'fast', ?1, 1, ?2, ?2)",
            rusqlite::params![
                json!([{ "providerId": "prov-1", "model": "qwen2.5:7b" }]).to_string(),
                ts
            ],
        )?;
        tx.execute(
            "INSERT INTO external_callers
                 (id, name, enabled, token_hash, token_prefix, control_rpm_limit,
                  default_model, allowed_models_json, max_concurrent_streams, rpm_limit,
                  daily_request_limit, daily_token_limit, max_tokens_per_request,
                  last_active_at, created_at, updated_at)
             VALUES ('caller-1', 'QQ Bot', 1, 'hash-secret-value', 'pmx_test', 120,
                     'fast', ?1, 2, 10, 100, 500, 1024, NULL, ?2, ?2)",
            rusqlite::params![json!(["fast"]).to_string(), ts],
        )?;
        tx.execute(
            "INSERT INTO script_ai_policies
                 (registration_id, enabled, default_model, allowed_models_json,
                  max_concurrent_streams, rpm_limit, daily_request_limit,
                  daily_token_limit, max_tokens_per_request, created_at, updated_at)
             VALUES (?1, 1, 'fast', ?2, 2, 30, 200, 1000, 2048, ?3, ?3)",
            rusqlite::params![task.id, json!(["fast"]).to_string(), ts],
        )?;
        tx.execute(
            "INSERT INTO caller_script_permissions
                 (principal_type, principal_id, registration_id, can_read, can_trigger,
                  can_stop, created_at, updated_at)
             VALUES ('external_caller', 'caller-1', ?1, 1, 1, 0, ?2, ?2)",
            rusqlite::params![task.id, ts],
        )?;
        tx.execute(
            "INSERT INTO caller_script_permissions
                 (principal_type, principal_id, registration_id, can_read, can_trigger,
                  can_stop, created_at, updated_at)
             VALUES ('plugin', ?1, ?2, 1, 0, 1, ?3, ?3)",
            rusqlite::params![plugin.id, task.id, ts],
        )?;
        tx.execute(
            "INSERT INTO settings (key, value_json) VALUES ('quiet_hours', ?1)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
            rusqlite::params![
                json!({
                    "enabled": true,
                    "start": "22:00",
                    "end": "07:00",
                    "allowError": true
                })
                .to_string()
            ],
        )?;
        tx.execute(
            "INSERT INTO settings (key, value_json) VALUES ('gateway', ?1)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
            rusqlite::params![
                json!({
                    "enabled": true,
                    "autoStart": true,
                    "port": 18080,
                    "listenHost": "127.0.0.1"
                })
                .to_string()
            ],
        )?;
        tx.execute(
            "UPDATE registered_scripts
             SET permissions_json = ?1, enabled_slots_json = ?2, widget_order_json = ?3,
                 authorized_targets_json = ?4, allowed_media_roots_json = ?5
             WHERE id = ?6",
            rusqlite::params![
                json!(["actions", "notify"]).to_string(),
                json!({
                    "sidebarPages": { "main": true },
                    "dashboardWidgets": { "w1": false },
                    "detailTabs": {},
                    "detailActions": {},
                    "themes": {}
                })
                .to_string(),
                json!(["w1"]).to_string(),
                json!([{
                    "slotId": "tab1",
                    "manifestIds": ["home.example.cfg"],
                    "kinds": []
                }])
                .to_string(),
                json!(["\\\\?\\D:\\Outputs"]).to_string(),
                plugin.id,
            ],
        )?;
        Ok(())
    })
    .unwrap();

    let doc = ConfigService::new(&db).export_config().unwrap();
    validate_v3(&doc).expect("extended export must satisfy v3 schema");
    assert_eq!(doc["settings"]["quietHours"]["enabled"], true);
    assert_eq!(doc["settings"]["quietHours"]["start"], "22:00");
    assert_eq!(doc["settings"]["gateway"]["port"], 18080);
    assert_eq!(doc["settings"]["gateway"]["autoStart"], true);
    assert_eq!(doc["settings"]["gateway"]["listenHost"], "127.0.0.1");

    let channels = doc["settings"]["notificationChannels"].as_array().unwrap();
    let webhook = channels.iter().find(|item| item["name"] == "Webhook").unwrap();
    assert_eq!(webhook["type"], "webhook");
    assert_eq!(webhook["enabled"], true);
    assert_eq!(webhook["params"]["url"], "https://hooks.example.test/x");
    assert_eq!(webhook["timeoutSeconds"], 15);
    assert_eq!(webhook["rateLimitPerMinute"], 7);
    assert_eq!(webhook["followQuietHours"], false);
    assert_eq!(webhook["credentialsRedacted"], true);
    assert!(webhook.get("credential_ciphertext").is_none());
    assert!(webhook.get("hasCredentials").is_none());

    let routes = doc["settings"]["notificationRoutes"].as_array().unwrap();
    let route = routes.iter().find(|item| item["name"] == "Errors").unwrap();
    assert_eq!(route["enabled"], true);
    assert_eq!(route["sortOrder"], 5);
    assert_eq!(route["sourceScope"], "registrations");
    assert_eq!(
        route["sourceRegistrationManifestIds"],
        json!(["home.example.cfg"])
    );
    assert_eq!(route["minLevel"], "error");
    let channel_names = route["channelNames"].as_array().unwrap();
    assert!(channel_names.contains(&json!("Windows desktop notifications")));
    assert!(channel_names.contains(&json!("Webhook")));

    let providers = doc["settings"]["aiProviders"].as_array().unwrap();
    let provider = providers
        .iter()
        .find(|item| item["name"] == "Local Ollama")
        .unwrap();
    assert_eq!(provider["baseUrl"], "http://127.0.0.1:11434/v1");
    assert_eq!(provider["timeoutSeconds"], 45);
    assert_eq!(provider["enabled"], true);
    assert_eq!(provider["models"], json!(["qwen2.5:7b"]));
    assert_eq!(provider["credentialsRedacted"], true);
    assert!(provider.get("apiKey").is_none());

    let model_routes = doc["settings"]["modelRoutes"].as_array().unwrap();
    let model_route = model_routes.iter().find(|item| item["alias"] == "fast").unwrap();
    assert_eq!(model_route["enabled"], true);
    assert_eq!(
        model_route["targets"],
        json!([{ "providerName": "Local Ollama", "model": "qwen2.5:7b" }])
    );

    let callers = doc["settings"]["externalCallers"].as_array().unwrap();
    let caller = callers.iter().find(|item| item["name"] == "QQ Bot").unwrap();
    assert_eq!(caller["enabled"], true);
    assert_eq!(caller["controlRpmLimit"], 120);
    assert_eq!(caller["tokenPrefix"], "pmx_test");
    assert_eq!(caller["defaultModel"], "fast");
    assert_eq!(caller["allowedModels"], json!(["fast"]));
    assert_eq!(caller["maxConcurrentStreams"], 2);
    assert_eq!(caller["rpmLimit"], 10);
    assert_eq!(caller["dailyRequestLimit"], 100);
    assert_eq!(caller["dailyTokenLimit"], 500);
    assert_eq!(caller["maxTokensPerRequest"], 1024);
    assert_eq!(caller["credentialsRedacted"], true);
    assert!(caller.get("token_hash").is_none());

    let registrations = doc["registrations"].as_array().unwrap();
    let exported_task = registrations
        .iter()
        .find(|entry| entry["manifestId"] == "home.example.cfg")
        .unwrap();
    assert_eq!(
        exported_task["scheduledInputs"],
        json!({ "query": "backup", "count": 2 })
    );
    assert_eq!(exported_task["aiPolicy"]["enabled"], true);
    assert_eq!(exported_task["aiPolicy"]["defaultModel"], "fast");
    assert_eq!(exported_task["aiPolicy"]["allowedModels"], json!(["fast"]));
    assert_eq!(exported_task["aiPolicy"]["maxConcurrentStreams"], 2);
    assert_eq!(exported_task["aiPolicy"]["maxTokensPerRequest"], 2048);
    let grants = exported_task["grants"].as_array().unwrap();
    assert!(grants.iter().any(|grant| {
        grant["principalType"] == "external_caller"
            && grant["externalCallerName"] == "QQ Bot"
            && grant["grants"] == json!({ "read": true, "trigger": true, "stop": false })
    }));
    assert!(grants.iter().any(|grant| {
        grant["principalType"] == "plugin"
            && grant["principalManifestId"] == "work.example.cfg"
            && grant["grants"] == json!({ "read": true, "trigger": false, "stop": true })
    }));

    let exported_plugin = registrations
        .iter()
        .find(|entry| entry["manifestId"] == "work.example.cfg")
        .unwrap();
    assert_eq!(exported_plugin["enabledSlots"], json!(["sidebarPage:main"]));
    assert_eq!(
        exported_plugin["grantedPermissions"],
        json!(["actions", "notify"])
    );
    assert_eq!(exported_plugin["widgetOrder"], json!(["w1"]));
    assert_eq!(
        exported_plugin["authorizedTargets"],
        json!([{
            "slotType": "detailTab",
            "slotId": "tab1",
            "target": { "manifestIds": ["home.example.cfg"] }
        }])
    );
    assert_eq!(exported_plugin["allowedMediaRoots"], json!(["D:\\Outputs"]));

    let serialized = doc.to_string();
    for forbidden in [
        "hash-secret-value",
        "\"token_hash\"",
        "\"tokenHash\"",
        "\"api_key_ciphertext\"",
        "\"credential_ciphertext\"",
        "\"apiKey\"",
        "\"hasCredentials\"",
        "\"secret\"",
    ] {
        assert!(
            !serialized.contains(forbidden),
            "extended export must exclude `{forbidden}`"
        );
    }
}


