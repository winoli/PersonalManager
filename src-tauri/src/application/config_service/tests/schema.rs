use super::*;
use super::fixtures::*;
#[test]
fn format_dispatch_handles_v1_v2_v3_and_rejects_invalid_or_unknown_versions() {
    let root = TempRoot::new("dispatch");
    let db = db();
    let service = ConfigService::new(&db);
    let task_dir = task_package(&root, "task", "home.example.dispatch", "Dispatch");
    let dir_text = task_dir.to_string_lossy().to_string();

    let v1 = json!({
        "formatVersion": 1,
        "exportedAt": "2026-11-15T08:00:00Z",
        "settings": { "theme": "tokyo-night" },
        "registrations": [{
            "manifestId": "home.example.dispatch",
            "directory": dir_text,
            "displayName": "V1 Task",
            "kind": "task",
            "taskPolicy": { "maxRetries": 2 }
        }]
    })
    .to_string();
    let preview = service.preview_import(&v1).unwrap();
    assert_eq!(preview.format_version, 1);
    assert_eq!(preview.exported_at.as_deref(), Some("2026-11-15T08:00:00Z"));
    assert!(preview.unsupported_modules.is_empty());
    assert!(preview.can_apply);

    let v2 = json!({
        "formatVersion": 2,
        "exportedAt": "2026-11-16T08:00:00Z",
        "settings": {
            "theme": "follow-system",
            "preferredLightTheme": "notion-linear",
            "preferredDarkTheme": "cyberpunk-2077",
            "density": "compact"
        },
        "registrations": [{
            "manifestId": "home.example.dispatch",
            "directory": dir_text,
            "displayName": "V2 Task",
            "kind": "task",
            "taskPolicy": { "maxRetries": 4 }
        }]
    })
    .to_string();
    let preview2 = service.preview_import(&v2).unwrap();
    assert_eq!(preview2.format_version, 2);
    assert_eq!(preview2.settings_diff.len(), 1);
    assert_eq!(preview2.settings_diff[0].field, "density");

    let v3 = json!({
        "formatVersion": 3,
        "exportedAt": "2026-12-24T08:00:00Z",
        "settings": { "theme": "system" },
        "registrations": [{
            "manifestId": "home.example.dispatch",
            "directory": dir_text,
            "displayName": "V3 Task",
            "kind": "task",
            "taskPolicy": { "maxRetries": 5 }
        }]
    })
    .to_string();
    let preview3 = service.preview_import(&v3).unwrap();
    assert_eq!(preview3.format_version, 3);

    let before = count(&db, "registered_scripts");
    let before_rev = db.current_revision().unwrap();
    for bad in [
        json!({"formatVersion": 4, "exportedAt": "2026-12-24T08:00:00Z", "settings": {}, "registrations": []}).to_string(),
        json!({"formatVersion": 0, "exportedAt": "2026-12-24T08:00:00Z", "settings": {}, "registrations": []}).to_string(),
        json!({"formatVersion": "3", "exportedAt": "2026-12-24T08:00:00Z", "settings": {}, "registrations": []}).to_string(),
        "{not json".to_string(),
    ] {
        let err = service.preview_import(&bad).unwrap_err();
        assert_eq!(err.code, ConfigErrorCode::Validation);
    }
    let unknown = service
        .preview_import(
            &json!({"formatVersion": 4, "exportedAt": "2026-12-24T08:00:00Z", "settings": {}, "registrations": []}).to_string(),
        )
        .unwrap_err();
    assert_eq!(unknown.detail.as_deref(), Some("unsupported_format_version"));
    assert_eq!(count(&db, "registered_scripts"), before);
    assert_eq!(db.current_revision().unwrap(), before_rev);

    // v2 predates plugins.
    let v2_plugin = json!({
        "formatVersion": 2,
        "exportedAt": "2026-11-16T08:00:00Z",
        "settings": {},
        "registrations": [{
            "manifestId": "home.example.dispatch",
            "directory": dir_text,
            "displayName": "Plugin",
            "kind": "plugin"
        }]
    })
    .to_string();
    let err = service.preview_import(&v2_plugin).unwrap_err();
    assert_eq!(err.code, ConfigErrorCode::Validation);

    // v1 stays on the legacy schema: maxRetries beyond v1/v3 limits is rejected.
    let v1_bad = json!({
        "formatVersion": 1,
        "exportedAt": "2026-11-15T08:00:00Z",
        "settings": {},
        "registrations": [{
            "manifestId": "home.example.dispatch",
            "directory": dir_text,
            "displayName": "Bad",
            "kind": "task",
            "taskPolicy": { "maxRetries": 11 }
        }]
    })
    .to_string();
    assert_eq!(
        service.preview_import(&v1_bad).unwrap_err().code,
        ConfigErrorCode::Validation
    );
    // v3 rejects the legacy prototype theme and invalid policies.
    let v3_bad_theme = json!({
        "formatVersion": 3,
        "exportedAt": "2026-12-24T08:00:00Z",
        "settings": { "theme": "tokyo-night" },
        "registrations": []
    })
    .to_string();
    assert_eq!(
        service.preview_import(&v3_bad_theme).unwrap_err().code,
        ConfigErrorCode::Validation
    );
    let v3_bad_policy = json!({
        "formatVersion": 3,
        "exportedAt": "2026-12-24T08:00:00Z",
        "settings": {},
        "registrations": [{
            "manifestId": "home.example.dispatch",
            "directory": dir_text,
            "displayName": "Bad",
            "kind": "task",
            "taskPolicy": { "maxRetries": 11 }
        }]
    })
    .to_string();
    assert_eq!(
        service.preview_import(&v3_bad_policy).unwrap_err().code,
        ConfigErrorCode::Validation
    );
}


#[test]
fn preview_rejects_credentials_and_local_only_fields_anywhere() {
    let root = TempRoot::new("credentials");
    let db = db();
    let service = ConfigService::new(&db);
    let task_dir = task_package(&root, "task", "home.example.credentials", "Credentials");
    let dir_text = task_dir.to_string_lossy().to_string();
    let base = json!({
        "formatVersion": 3,
        "exportedAt": "2026-12-24T08:00:00Z",
        "settings": {
            "notificationChannels": [{
                "name": "Webhook",
                "type": "webhook",
                "enabled": true,
                "credentialsRedacted": true
            }]
        },
        "registrations": [{
            "manifestId": "home.example.credentials",
            "directory": dir_text,
            "displayName": "Task",
            "kind": "task"
        }]
    });
    for (key, value) in [
        ("token", json!("plain")),
        ("secret", json!("plain")),
        ("token_hash", json!("hash")),
        ("tokenHash", json!("hash")),
        ("apiKey", json!("sk-test")),
        ("api_key", json!("sk-test")),
        ("password", json!("pw")),
        ("dpapiCiphertext", json!("cipher")),
        ("encryptedSecret", json!("cipher")),
        ("credential", json!("cred")),
        ("credentials", json!({})),
    ] {
        let mut doc = base.clone();
        doc["settings"]["notificationChannels"][0][key] = value;
        let err = service.preview_import(&doc.to_string()).unwrap_err();
        assert_eq!(err.code, ConfigErrorCode::Validation, "key {key}");
        assert_eq!(err.detail.as_deref(), Some("credentials_forbidden"), "key {key}");
    }
    for (field, value) in [
        ("devUiUrl", json!("http://127.0.0.1:5173")),
        ("pluginKv", json!({"k": "v"})),
        ("kv", json!({"k": "v"})),
    ] {
        let mut doc = base.clone();
        doc["registrations"][0][field] = value;
        let err = service.preview_import(&doc.to_string()).unwrap_err();
        assert_eq!(err.code, ConfigErrorCode::Validation);
        assert_eq!(err.detail.as_deref(), Some("local_fields_forbidden"));
    }
    for field in ["logs", "history", "gatewayAuditLedger", "artifacts"] {
        let mut doc = base.clone();
        doc[field] = json!([]);
        let err = service.preview_import(&doc.to_string()).unwrap_err();
        assert_eq!(err.code, ConfigErrorCode::Validation);
        assert_eq!(err.detail.as_deref(), Some("local_fields_forbidden"));
    }
    // An unknown future root/registration field is ignored, not rejected.
    let mut future = base.clone();
    future["settings"] = json!({ "theme": "system" });
    future["futureRootField"] = json!({"anything": true});
    future["registrations"][0]["futureRegistrationField"] = json!({"x": 1});
    let preview = service.preview_import(&future.to_string()).unwrap();
    assert!(preview.unsupported_modules.is_empty());
    assert!(preview.can_apply);
}


