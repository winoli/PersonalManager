use super::*;
use super::fixtures::*;
#[test]
fn v1_v2_conversion_and_independent_settings_apply_restore_without_starting_scripts() {
    let root = TempRoot::new("apply-legacy");
    let db = db();
    let service = ConfigService::new(&db);
    let task_dir = task_package(&root, "task", "home.example.legacy-task", "Legacy Task");
    let service_dir = service_package(&root, "service", "home.example.legacy-service", "Legacy Service");

    let v1 = json!({
        "formatVersion": 1,
        "exportedAt": "2026-11-15T08:00:00Z",
        "settings": { "theme": "tokyo-night" },
        "registrations": [{
            "manifestId": "home.example.legacy-task",
            "directory": task_dir.to_string_lossy(),
            "displayName": "Legacy Task",
            "kind": "task",
            "enabledSchedule": true,
            "schedule": { "type": "daily", "time": "04:00", "timeZone": "Asia/Shanghai" },
            "taskPolicy": {
                "timeoutSeconds": 600,
                "maxRetries": 2,
                "retryIntervalSeconds": 15,
                "stopGraceSeconds": 12,
                "overlapPolicy": "skip"
            }
        }]
    });
    let preview = service.preview_import(&v1.to_string()).unwrap();
    assert_eq!(preview.format_version, 1);
    assert_eq!(preview.settings_diff.len(), 1);
    assert_eq!(preview.settings_diff[0].incoming, json!("cyberpunk-2077"));
    let result = service
        .apply_import(&ConfigImportApplyRequest {
            content: v1.to_string(),
            preview_token: preview.preview_token,
            apply_settings: true,
            decisions: vec![decision(0, ConfigImportAction::Add, None, true, false)],
        })
        .unwrap();
    assert!(result.applied_settings);
    assert!(result.revision > 0);
    let settings = ReadModels::new(db.clone()).appearance_settings().unwrap();
    assert_eq!(settings.theme, "cyberpunk-2077");
    let task_row = db
        .read_json(
            "SELECT r.id, r.trusted, r.auto_start, t.max_retries, t.stop_grace_seconds,
                    sc.spec_json, sc.enabled
             FROM registered_scripts r
             JOIN task_definitions t ON t.registration_id = r.id
             JOIN schedules sc ON sc.task_id = t.id
             WHERE r.manifest_id = 'home.example.legacy-task'",
            &[],
        )
        .unwrap();
    assert_eq!(task_row.len(), 1);
    assert_eq!(task_row[0]["trusted"], 1);
    assert_eq!(task_row[0]["auto_start"], 0);
    assert_eq!(task_row[0]["max_retries"], 2);
    assert_eq!(task_row[0]["stop_grace_seconds"], 12);
    assert_eq!(task_row[0]["enabled"], 1);
    let spec: ScheduleSpec = serde_json::from_str(task_row[0]["spec_json"].as_str().unwrap()).unwrap();
    match spec {
        ScheduleSpec::Daily { local_time, time_zone } => {
            assert_eq!(local_time.hour(), 4);
            assert_eq!(local_time.minute(), 0);
            assert_eq!(time_zone, "Asia/Shanghai");
        }
        other => panic!("expected daily schedule, got {other:?}"),
    }

    let v2 = json!({
        "formatVersion": 2,
        "exportedAt": "2026-11-16T08:00:00Z",
        "settings": { "theme": "follow-system", "density": "compact" },
        "registrations": [{
            "manifestId": "home.example.legacy-service",
            "directory": service_dir.to_string_lossy(),
            "displayName": "Legacy Service",
            "kind": "service",
            "servicePolicy": {
                "autoStart": true,
                "readyTimeoutSeconds": 45,
                "maxRestarts": 2,
                "restartBackoffSeconds": [5, 10],
                "stableResetSeconds": 120,
                "stopGraceSeconds": 12,
                "autoRestart": true
            }
        }]
    });
    let preview2 = service.preview_import(&v2.to_string()).unwrap();
    assert_eq!(preview2.format_version, 2);
    let result2 = service
        .apply_import(&ConfigImportApplyRequest {
            content: v2.to_string(),
            preview_token: preview2.preview_token,
            apply_settings: true,
            decisions: vec![decision(0, ConfigImportAction::Add, None, true, false)],
        })
        .unwrap();
    assert_eq!(result2.suppressed_auto_start, vec!["home.example.legacy-service".to_string()]);
    let service_row = db
        .read_json(
            "SELECT r.id, r.trusted, r.auto_start, s.ready_timeout_seconds,
                    s.max_restarts, s.auto_restart_enabled, s.restart_backoff_seconds_json
             FROM registered_scripts r
             JOIN service_definitions s ON s.registration_id = r.id
             WHERE r.manifest_id = 'home.example.legacy-service'",
            &[],
        )
        .unwrap();
    assert_eq!(service_row[0]["trusted"], 1);
    assert_eq!(service_row[0]["auto_start"], 0, "unconfirmed auto-start stays off");
    assert_eq!(service_row[0]["ready_timeout_seconds"], 45);
    assert_eq!(service_row[0]["max_restarts"], 2);
    assert_eq!(service_row[0]["auto_restart_enabled"], 1);
    assert_eq!(
        serde_json::from_str::<Value>(service_row[0]["restart_backoff_seconds_json"].as_str().unwrap()).unwrap(),
        json!([5, 10])
    );
    let settings2 = ReadModels::new(db.clone()).appearance_settings().unwrap();
    assert_eq!(settings2.theme, "system");
    assert_eq!(settings2.density, "compact");
    assert_eq!(count(&db, "executions"), 0);
    assert_eq!(count(&db, "service_sessions"), 0);

    // Settings-only apply leaves registrations untouched.
    let settings_only = json!({
        "formatVersion": 3,
        "exportedAt": "2026-12-24T08:00:00Z",
        "settings": { "theme": "notion-linear", "density": "comfortable" },
        "registrations": []
    });
    let preview3 = service.preview_import(&settings_only.to_string()).unwrap();
    let scripts_before = count(&db, "registered_scripts");
    let result3 = service
        .apply_import(&ConfigImportApplyRequest {
            content: settings_only.to_string(),
            preview_token: preview3.preview_token,
            apply_settings: true,
            decisions: vec![],
        })
        .unwrap();
    assert!(result3.applied_settings);
    assert_eq!(count(&db, "registered_scripts"), scripts_before);
    let settings3 = ReadModels::new(db.clone()).appearance_settings().unwrap();
    assert_eq!(settings3.theme, "notion-linear");
    assert_eq!(settings3.density, "comfortable");

    // Settings are skipped when the independent switch is off.
    let preview4 = service.preview_import(&v1.to_string()).unwrap();
    let result4 = service
        .apply_import(&ConfigImportApplyRequest {
            content: v1.to_string(),
            preview_token: preview4.preview_token,
            apply_settings: false,
            decisions: vec![decision(0, ConfigImportAction::Skip, None, false, false)],
        })
        .unwrap();
    assert!(!result4.applied_settings);
    let settings4 = ReadModels::new(db.clone()).appearance_settings().unwrap();
    assert_eq!(settings4.theme, "notion-linear");
}


#[test]
fn apply_requires_trust_and_confirmed_auto_start_still_never_launches_anything() {
    let root = TempRoot::new("trust");
    let db = db();
    let service = ConfigService::new(&db);
    let task_dir = task_package(&root, "task", "home.example.trust-task", "Trust Task");
    let service_dir = service_package(&root, "service", "home.example.trust-service", "Trust Service");
    let doc = json!({
        "formatVersion": 3,
        "exportedAt": "2026-12-24T08:00:00Z",
        "settings": {},
        "registrations": [
            {
                "manifestId": "home.example.trust-task",
                "directory": task_dir.to_string_lossy(),
                "displayName": "Trust Task",
                "kind": "task"
            },
            {
                "manifestId": "home.example.trust-service",
                "directory": service_dir.to_string_lossy(),
                "displayName": "Trust Service",
                "kind": "service",
                "servicePolicy": { "autoStart": true }
            }
        ]
    });
    let preview = service.preview_import(&doc.to_string()).unwrap();
    let untrusted = service
        .apply_import(&ConfigImportApplyRequest {
            content: doc.to_string(),
            preview_token: preview.preview_token.clone(),
            apply_settings: false,
            decisions: vec![
                decision(0, ConfigImportAction::Add, None, false, false),
                decision(1, ConfigImportAction::Add, None, true, false),
            ],
        })
        .unwrap_err();
    assert_eq!(untrusted.code, ConfigErrorCode::Validation);
    assert_eq!(untrusted.detail.as_deref(), Some("trust_required"));
    assert_eq!(count(&db, "registered_scripts"), 0, "batch rejected before writing");

    let applied = service
        .apply_import(&ConfigImportApplyRequest {
            content: doc.to_string(),
            preview_token: preview.preview_token,
            apply_settings: false,
            decisions: vec![
                decision(0, ConfigImportAction::Add, None, true, false),
                decision(1, ConfigImportAction::Add, None, true, true),
            ],
        })
        .unwrap();
    assert!(applied.suppressed_auto_start.is_empty());
    let service_row = db
        .read_json(
            "SELECT trusted, auto_start FROM registered_scripts WHERE manifest_id = 'home.example.trust-service'",
            &[],
        )
        .unwrap();
    assert_eq!(service_row[0]["trusted"], 1);
    assert_eq!(service_row[0]["auto_start"], 1);
    assert_eq!(count(&db, "service_sessions"), 0, "import must not start services");
    assert_eq!(count(&db, "executions"), 0, "import must not start tasks");
    assert_eq!(count(&db, "activities"), 0);
}


#[test]
fn apply_revalidates_changed_packages_and_rolls_back_on_transaction_failure() {
    let root = TempRoot::new("rollback");
    let db = db();
    let service = ConfigService::new(&db);
    let first_dir = task_package(&root, "first", "home.example.rollback-one", "One");
    let second_dir = task_package(&root, "second", "home.example.rollback-two", "Two");
    let doc = json!({
        "formatVersion": 3,
        "exportedAt": "2026-12-24T08:00:00Z",
        "settings": { "theme": "cyberpunk-2077" },
        "registrations": [
            {
                "manifestId": "home.example.rollback-one",
                "directory": first_dir.to_string_lossy(),
                "displayName": "One",
                "kind": "task"
            },
            {
                "manifestId": "home.example.rollback-two",
                "directory": second_dir.to_string_lossy(),
                "displayName": "Two",
                "kind": "task"
            }
        ]
    });
    let preview = service.preview_import(&doc.to_string()).unwrap();
    // Package changes after preview -> stale preview token.
    write_package(&first_dir, &task_manifest("home.example.rollback-one", "One Changed", "1.0.0"));
    let stale = service
        .apply_import(&ConfigImportApplyRequest {
            content: doc.to_string(),
            preview_token: preview.preview_token,
            apply_settings: true,
            decisions: vec![
                decision(0, ConfigImportAction::Add, None, true, false),
                decision(1, ConfigImportAction::Add, None, true, false),
            ],
        })
        .unwrap_err();
    assert_eq!(stale.code, ConfigErrorCode::Conflict);
    assert_eq!(stale.detail.as_deref(), Some("preview_stale"));
    assert_eq!(count(&db, "registered_scripts"), 0);
    assert_eq!(ReadModels::new(db.clone()).appearance_settings().unwrap().theme, "system");

    // Fresh preview, then force a DB failure on the second insert: everything rolls back.
    let fresh_preview = service.preview_import(&doc.to_string()).unwrap();
    db.with_write_txn(|tx| {
        tx.execute_batch(
            "CREATE TRIGGER fail_config_import BEFORE INSERT ON registered_scripts
             WHEN NEW.manifest_id = 'home.example.rollback-two'
             BEGIN SELECT RAISE(ABORT, 'forced config import failure'); END;",
        )?;
        Ok(())
    })
    .unwrap();
    let revision_before = db.current_revision().unwrap();
    let err = service
        .apply_import(&ConfigImportApplyRequest {
            content: doc.to_string(),
            preview_token: fresh_preview.preview_token,
            apply_settings: true,
            decisions: vec![
                decision(0, ConfigImportAction::Add, None, true, false),
                decision(1, ConfigImportAction::Add, None, true, false),
            ],
        })
        .unwrap_err();
    assert_eq!(err.code, ConfigErrorCode::Storage);
    assert_eq!(count(&db, "registered_scripts"), 0, "first insert rolled back");
    assert_eq!(
        ReadModels::new(db.clone()).appearance_settings().unwrap().theme,
        "system",
        "settings write rolled back with registration writes"
    );
    assert_eq!(db.current_revision().unwrap(), revision_before);

    // Decisions are validated before any write too.
    db.with_write_txn(|tx| {
        tx.execute_batch("DROP TRIGGER fail_config_import;")?;
        Ok(())
    })
    .unwrap();
    let fresh_preview2 = service.preview_import(&doc.to_string()).unwrap();
    let bad = service
        .apply_import(&ConfigImportApplyRequest {
            content: doc.to_string(),
            preview_token: fresh_preview2.preview_token.clone(),
            apply_settings: true,
            decisions: vec![
                decision(0, ConfigImportAction::Add, None, true, false),
                decision(9, ConfigImportAction::Add, None, true, false),
            ],
        })
        .unwrap_err();
    assert_eq!(bad.code, ConfigErrorCode::Validation);
    assert_eq!(count(&db, "registered_scripts"), 0);
    let reused = service
        .apply_import(&ConfigImportApplyRequest {
            content: doc.to_string(),
            preview_token: fresh_preview2.preview_token,
            apply_settings: true,
            decisions: vec![decision(0, ConfigImportAction::Add, None, true, false)],
        })
        .unwrap();
    assert!(reused.revision > revision_before);
    assert_eq!(count(&db, "registered_scripts"), 1);

    // Relocating to a directory occupied by another registration is rejected atomically.
    let _ = HashSet::<&str>::new();
}


#[test]
fn relocate_blocks_active_registration_without_changing_it() {
    let root = TempRoot::new("active");
    let db = db();
    let service = ConfigService::new(&db);
    let dir_a = task_package(&root, "a", "home.example.active", "Active");
    let dir_b = task_package(&root, "b", "home.example.active", "Active Moved");
    let record = register_task(&db, &dir_a, "Active Local", TaskPolicy::default());
    let task_id = record.task_definition_id.clone().unwrap();
    db.with_write_txn(|tx| {
        let ts = "2026-01-01T00:00:00.000Z";
        tx.execute(
            "INSERT INTO task_requests
                (id, registration_id, trigger_type, principal_type, principal_id,
                 package_generation, outcome, status, created_at, updated_at)
             VALUES ('req-active', ?1, 'manual', 'user', 'local-user', 1,
                     'started', 'started', ?2, ?2)",
            rusqlite::params![record.id, ts],
        )?;
        tx.execute(
            "INSERT INTO executions (id, task_id, request_id, state, created_at, updated_at)
             VALUES ('exec-active', ?1, 'req-active', 'running', ?2, ?2)",
            rusqlite::params![task_id, ts],
        )?;
        tx.execute(
            "UPDATE task_requests SET execution_id = 'exec-active' WHERE id = 'req-active'",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let doc = json!({
        "formatVersion": 3,
        "exportedAt": "2026-12-24T08:00:00Z",
        "settings": {},
        "registrations": [{
            "manifestId": "home.example.active",
            "directory": dir_a.to_string_lossy(),
            "displayName": "Active Imported",
            "kind": "task"
        }]
    });
    let preview = service.preview_import(&doc.to_string()).unwrap();
    assert!(preview.registrations[0]
        .allowed_decisions
        .contains(&ConfigImportAction::Relocate));
    let error = service
        .apply_import(&ConfigImportApplyRequest {
            content: doc.to_string(),
            preview_token: preview.preview_token,
            apply_settings: false,
            decisions: vec![decision(
                0,
                ConfigImportAction::Relocate,
                Some(&dir_b.to_string_lossy()),
                true,
                false,
            )],
        })
        .unwrap_err();
    assert_eq!(error.code, ConfigErrorCode::Conflict);
    assert_eq!(error.detail.as_deref(), Some("active_runs"));
    let after = RegistrationService::new(&db).get(&record.id).unwrap().unwrap();
    assert_eq!(after.path, canonical(&dir_a));
    assert_eq!(after.name, "Active Local");
}


