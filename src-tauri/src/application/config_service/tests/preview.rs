use super::*;
use super::fixtures::*;
#[test]
fn preview_reports_settings_diff_unsupported_modules_and_plugin_theme_fallback() {
    let root = TempRoot::new("preview-settings");
    let db = db();
    let service = ConfigService::new(&db);
    let task_dir = task_package(&root, "task", "home.example.settings", "Settings");
    let dir_text = task_dir.to_string_lossy().to_string();

    let unsupported_doc = json!({
        "formatVersion": 3,
        "exportedAt": "2026-12-24T08:00:00Z",
        "settings": {
            "theme": "notion-linear",
            "logRetentionDays": 30,
            "notificationChannels": [{
                "name": "Webhook",
                "type": "webhook",
                "enabled": false,
                "params": { "url": "https://hooks.example.test/x" },
                "credentialsRedacted": true
            }],
            "gateway": { "port": 17890, "autoStart": true, "listenHost": "127.0.0.1" }
        },
        "registrations": [{
            "manifestId": "home.example.settings",
            "directory": dir_text,
            "displayName": "Settings Task",
            "kind": "task",
            "allowedInputRoots": ["D:\\Downloads"],
            "notificationRouteRefs": ["Ops"],
            "grants": [{ "principalType": "external_caller", "externalCallerName": "Bot", "grants": { "read": true, "trigger": false, "stop": false } }]
        }]
    });
    let preview = service.preview_import(&unsupported_doc.to_string()).unwrap();
    assert!(!preview.can_apply);
    let paths: Vec<&str> = preview
        .unsupported_modules
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    for expected in [
        "settings.logRetentionDays",
        "registrations[0].allowedInputRoots",
        "registrations[0].notificationRouteRefs",
    ] {
        assert!(paths.contains(&expected), "missing {expected} in {paths:?}");
    }
    for supported in [
        "settings.notificationChannels",
        "settings.gateway",
        "registrations[0].grants",
    ] {
        assert!(!paths.contains(&supported), "unexpected {supported} in {paths:?}");
    }
    let theme_diff = preview
        .settings_diff
        .iter()
        .find(|change| change.field == "theme")
        .unwrap();
    assert_eq!(theme_diff.current, json!("system"));
    assert_eq!(theme_diff.incoming, json!("notion-linear"));
    assert!(preview.settings_diff.iter().any(|change| change.field == "gateway"));
    assert!(preview
        .settings_diff
        .iter()
        .any(|change| change.field == "notificationChannels"));

    let before_scripts = count(&db, "registered_scripts");
    let before_rev = db.current_revision().unwrap();
    let apply = service
        .apply_import(&ConfigImportApplyRequest {
            content: unsupported_doc.to_string(),
            preview_token: preview.preview_token,
            apply_settings: true,
            decisions: vec![decision(0, ConfigImportAction::Add, None, true, false)],
        })
        .unwrap_err();
    assert_eq!(apply.code, ConfigErrorCode::Validation);
    assert_eq!(apply.detail.as_deref(), Some("unsupported_modules"));
    assert_eq!(count(&db, "registered_scripts"), before_scripts);
    assert_eq!(db.current_revision().unwrap(), before_rev);

    // Empty unsupported containers do not block; empty grants list is no config.
    let empty_doc = json!({
        "formatVersion": 3,
        "exportedAt": "2026-12-24T08:00:00Z",
        "settings": { "theme": "system", "notificationChannels": [] },
        "registrations": [{
            "manifestId": "home.example.settings",
            "directory": dir_text,
            "displayName": "Settings Task",
            "kind": "task",
            "allowedInputRoots": [],
            "grants": []
        }]
    });
    let preview_empty = service.preview_import(&empty_doc.to_string()).unwrap();
    assert!(preview_empty.unsupported_modules.is_empty());
    assert!(preview_empty.can_apply);

    // Plugin theme references are explicitly surfaced and reset to builtin defaults.
    ReadModels::new(db.clone())
        .update_appearance_settings(&UpdateAppearanceSettingsRequest {
            theme: Some("notion-linear".to_string()),
            preferred_light_theme: Some("notion-linear".to_string()),
            preferred_dark_theme: Some("notion-linear".to_string()),
            density: Some("comfortable".to_string()),
        })
        .unwrap();
    let plugin_theme_doc = json!({
        "formatVersion": 3,
        "exportedAt": "2026-12-24T08:00:00Z",
        "settings": {
            "theme": "plugin:demo.pack:ocean",
            "preferredLightTheme": "notion-linear",
            "preferredDarkTheme": "plugin:demo.pack:midnight"
        },
        "registrations": []
    });
    let fallback_preview = service.preview_import(&plugin_theme_doc.to_string()).unwrap();
    assert!(fallback_preview.unsupported_modules.is_empty());
    assert_eq!(fallback_preview.theme_fallbacks.len(), 2);
    let fallbacks: Vec<(&str, &str, &str)> = fallback_preview
        .theme_fallbacks
        .iter()
        .map(|entry| (entry.field.as_str(), entry.requested.as_str(), entry.applied.as_str()))
        .collect();
    assert!(fallbacks.contains(&("theme", "plugin:demo.pack:ocean", "system")));
    assert!(fallbacks.contains(&(
        "preferredDarkTheme",
        "plugin:demo.pack:midnight",
        "cyberpunk-2077"
    )));
    let applied = service
        .apply_import(&ConfigImportApplyRequest {
            content: plugin_theme_doc.to_string(),
            preview_token: fallback_preview.preview_token,
            apply_settings: true,
            decisions: vec![],
        })
        .unwrap();
    assert!(applied.applied_settings);
    let after = ReadModels::new(db.clone()).appearance_settings().unwrap();
    assert_eq!(after.theme, "system");
    assert_eq!(after.preferred_dark_theme, "cyberpunk-2077");
}


#[test]
fn preview_reports_conflicts_and_missing_directories_and_apply_applies_decisions() {
    let root = TempRoot::new("conflicts");
    let db = db();
    let service = ConfigService::new(&db);
    let dir_a = task_package(&root, "a", "home.example.existing", "Existing");
    let dir_b = task_package(&root, "b", "home.example.other", "Other");
    let dir_c = task_package(&root, "c", "home.example.fresh", "Fresh");
    let dir_d = task_package(&root, "d", "home.example.existing", "Existing Moved");
    let dir_e = task_package(&root, "e", "home.example.existing-two", "Existing Two");
    let missing = root.missing("missing-env");

    let existing_policy = TaskPolicy {
        max_retries: 1,
        ..Default::default()
    };
    let existing = register_task(&db, &dir_a, "Existing Local", existing_policy);
    let existing_two = register_task(
        &db,
        &dir_e,
        "Local Two",
        TaskPolicy::default(),
    );
    let other = register_task(&db, &dir_b, "Other Local", TaskPolicy::default());

    let doc = json!({
        "formatVersion": 3,
        "exportedAt": "2026-12-24T08:00:00Z",
        "settings": { "theme": "system" },
        "registrations": [
            {
                "manifestId": "home.example.existing",
                "directory": dir_a.to_string_lossy(),
                "displayName": "Existing Imported",
                "kind": "task",
                "taskPolicy": { "maxRetries": 5, "timeoutSeconds": 120, "overlapPolicy": "parallel" }
            },
            {
                "manifestId": "home.example.missing",
                "directory": missing.to_string_lossy(),
                "displayName": "Missing",
                "kind": "task"
            },
            {
                "manifestId": "home.example.mismatch",
                "directory": dir_a.to_string_lossy(),
                "displayName": "Mismatch",
                "kind": "task"
            },
            {
                "manifestId": "home.example.fresh",
                "directory": dir_c.to_string_lossy(),
                "displayName": "Fresh Task",
                "kind": "task",
                "taskPolicy": { "maxRetries": 2 }
            },
            {
                "manifestId": "home.example.existing-two",
                "directory": dir_e.to_string_lossy(),
                "displayName": "Imported Two",
                "kind": "task",
                "taskPolicy": { "maxRetries": 8 }
            }
        ]
    });
    let preview = service.preview_import(&doc.to_string()).unwrap();
    assert!(preview.unsupported_modules.is_empty());
    assert_eq!(preview.registrations.len(), 5);

    let item0 = &preview.registrations[0];
    assert!(item0.directory_available);
    assert!(item0.manifest_matches);
    assert_eq!(item0.existing_registration_id.as_deref(), Some(existing.id.as_str()));
    assert!(item0.manifest_id_conflict.is_some());
    assert!(item0.path_conflict.is_none());
    assert!(item0.allowed_decisions.contains(&ConfigImportAction::UpdatePolicy));
    assert!(item0.allowed_decisions.contains(&ConfigImportAction::Relocate));
    assert!(!item0.allowed_decisions.contains(&ConfigImportAction::Add));

    let item1 = &preview.registrations[1];
    assert!(!item1.directory_available);
    assert!(item1.directory_error.is_some());
    assert!(item1.existing_registration_id.is_none());
    assert!(!item1.allowed_decisions.contains(&ConfigImportAction::Add));
    assert!(item1.allowed_decisions.contains(&ConfigImportAction::Relocate));
    assert!(item1.allowed_decisions.contains(&ConfigImportAction::Skip));

    let item2 = &preview.registrations[2];
    assert!(item2.directory_available);
    assert!(!item2.manifest_matches);
    assert!(item2.path_conflict.is_some());
    assert!(!item2.allowed_decisions.contains(&ConfigImportAction::Add));
    assert!(item2.allowed_decisions.contains(&ConfigImportAction::Relocate));

    let item3 = &preview.registrations[3];
    assert!(item3.directory_available);
    assert!(item3.manifest_matches);
    assert!(item3.existing_registration_id.is_none());
    assert!(item3.allowed_decisions.contains(&ConfigImportAction::Add));
    assert!(item3.allowed_decisions.contains(&ConfigImportAction::Skip));
    assert!(!item3.allowed_decisions.contains(&ConfigImportAction::Relocate));

    let item4 = &preview.registrations[4];
    assert_eq!(
        item4.existing_registration_id.as_deref(),
        Some(existing_two.id.as_str())
    );
    assert!(item4.path_conflict.is_none());
    assert!(item4.allowed_decisions.contains(&ConfigImportAction::UpdatePolicy));
    assert!(item4.allowed_decisions.contains(&ConfigImportAction::Relocate));
    assert!(!item4.allowed_decisions.contains(&ConfigImportAction::Add));

    let revision_before = db.current_revision().unwrap();
    let result = service
        .apply_import(&ConfigImportApplyRequest {
            content: doc.to_string(),
            preview_token: preview.preview_token.clone(),
            apply_settings: false,
            decisions: vec![
                decision(
                    0,
                    ConfigImportAction::Relocate,
                    Some(&dir_d.to_string_lossy()),
                    true,
                    false,
                ),
                decision(1, ConfigImportAction::Skip, None, false, false),
                decision(3, ConfigImportAction::Add, None, true, false),
                decision(4, ConfigImportAction::UpdatePolicy, None, false, false),
            ],
        })
        .unwrap();
    assert!(result.revision > revision_before);
    assert!(!result.applied_settings);
    assert_eq!(result.registrations.len(), 5);
    assert_eq!(result.registrations[1].action, ConfigImportAction::Skip);
    assert!(result.registrations[1].registration_id.is_none());
    assert_eq!(result.registrations[2].action, ConfigImportAction::Skip);

    let records = RegistrationService::new(&db);
    let local_existing = records.get(&existing.id).unwrap().unwrap();
    assert_eq!(local_existing.path, canonical(&dir_d), "relocate re-points existing");
    assert_eq!(local_existing.name, "Existing Imported");
    assert!(local_existing.trusted);
    let existing_def = db
        .read_json(
            "SELECT max_retries, timeout_seconds, overlap_policy FROM task_definitions WHERE registration_id = ?1",
            &[&existing.id],
        )
        .unwrap();
    assert_eq!(existing_def[0]["max_retries"], 5);
    assert_eq!(existing_def[0]["timeout_seconds"], 120);
    assert_eq!(existing_def[0]["overlap_policy"], "parallel");

    let local_two = records.get(&existing_two.id).unwrap().unwrap();
    assert_eq!(local_two.path, canonical(&dir_e), "update-policy keeps the local path");
    assert_eq!(local_two.name, "Local Two", "update-policy keeps the local name");
    let two_def = db
        .read_json(
            "SELECT max_retries, timeout_seconds FROM task_definitions WHERE registration_id = ?1",
            &[&existing_two.id],
        )
        .unwrap();
    assert_eq!(two_def[0]["max_retries"], 8);
    assert_eq!(two_def[0]["timeout_seconds"], Value::Null);
    let other_record = records.get(&other.id).unwrap().unwrap();
    assert_eq!(other_record.path, canonical(&dir_b), "unmentioned conflict stays untouched");

    let fresh = db
        .read_json(
            "SELECT id, trusted, auto_start FROM registered_scripts WHERE manifest_id = 'home.example.fresh'",
            &[],
        )
        .unwrap();
    assert_eq!(fresh.len(), 1);
    assert_eq!(fresh[0]["trusted"], 1);
    assert_eq!(fresh[0]["auto_start"], 0);
    let fresh_policy = db
        .read_json(
            "SELECT max_retries FROM task_definitions WHERE registration_id = ?1",
            &[&fresh[0]["id"].as_str().unwrap()],
        )
        .unwrap();
    assert_eq!(fresh_policy[0]["max_retries"], 2);
    assert_eq!(count(&db, "registered_scripts"), 4);
    assert_eq!(count(&db, "executions"), 0);
    assert_eq!(count(&db, "service_sessions"), 0);
    assert_eq!(count(&db, "task_requests"), 0);
    let settings_after = ReadModels::new(db.clone()).appearance_settings().unwrap();
    assert_eq!(settings_after.theme, "system", "settings untouched when not selected");

    // A second apply with the old token is stale.
    let stale = service
        .apply_import(&ConfigImportApplyRequest {
            content: doc.to_string(),
            preview_token: preview.preview_token,
            apply_settings: false,
            decisions: vec![],
        })
        .unwrap_err();
    assert_eq!(stale.code, ConfigErrorCode::Conflict);
    assert_eq!(stale.detail.as_deref(), Some("preview_stale"));
}


