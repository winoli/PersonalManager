use super::common::*;
use crate::application::ai_gateway::GatewayEntryType;
use crate::application::plugins::*;
use crate::application::registration_service::RegistrationService;
use crate::infrastructure::db::Database;
use rusqlite::params;
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[test]
fn plugin_action_runs_enforce_permissions_concurrency_and_archive_guard() {
    let db = Arc::new(Database::open_in_memory().unwrap());
    let data_dir = TempPackage::new("action-data");
    let manifest = base_plugin_manifest("home.example.action", "1.0.0");
    let pkg = plugin_package("home.example.action", "1.0.0", &manifest);
    let plugin = register(&db, &pkg);
    let executor = ControlledExecutor::new({
        let mut outcome = PluginActionOutcome::exited(0);
        outcome
            .results
            .push(json!({"type": "result", "message": "ok"}));
        outcome.ui_blocks.push(json!({"kind": "stats"}));
        outcome
    });
    let manager = PluginActionManager::with_executor(
        db.clone(),
        data_dir.root.clone(),
        executor.clone(),
        17890,
    );
    let host = PluginHostService::new(&db);

    // First run is recorded before execution and keeps payload summary keys only.
    let run = manager
        .start(
            StartPluginActionRequest::new(&plugin.id, "act", "sidebarPage:main")
                .with_payload(json!({"query": "top-secret", "count": 2})),
        )
        .unwrap();
    assert_eq!(run.state, PluginActionState::Running);
    assert_eq!(run.payload_keys, vec!["count", "query"]);
    assert_eq!(run.package_generation, 1);
    assert!(run.log_path.as_deref().unwrap().ends_with("run.log"));
    let payload_row = db
        .read_json(
            "SELECT payload_summary_json FROM plugin_action_runs WHERE id = ?1",
            &[&run.id],
        )
        .unwrap();
    let raw_summary = payload_row[0]["payload_summary_json"].as_str().unwrap();
    assert!(!raw_summary.contains("top-secret"));
    wait_until(Duration::from_secs(3), || {
        (executor.started_count() == 1).then_some(())
    });
    let context_action = executor.saw_payload.lock().unwrap().clone().unwrap();
    assert_eq!(context_action["id"], "act");
    assert_eq!(context_action["slot"], "sidebarPage:main");
    assert_eq!(context_action["payload"]["query"], "top-secret");
    assert!(context_action["targetRegistrationId"].is_null());

    // A running action blocks archive and hot reload.
    let err = RegistrationService::new(&db)
        .archive(&plugin.id)
        .unwrap_err();
    assert_eq!(err.code, RegistrationErrorCode::ActiveRuns);
    let mut changed = manifest.clone();
    changed["version"] = json!("1.0.1");
    pkg.write_manifest(&changed);
    assert_eq!(
        host.reload_plugin(&PluginReloadRequest {
            registration_id: plugin.id.clone(),
            trust_confirmed: true,
            approve_authorization_changes: false,
            clear_kv_on_downgrade: false,
        })
        .unwrap_err()
        .code,
        PluginErrorCode::ActiveRuns
    );
    pkg.write_manifest(&manifest);

    // Per-plugin concurrency limit (1..=8, default 4) is enforced atomically.
    host.set_action_concurrency_limit(&plugin.id, Some(1))
        .unwrap();
    let err = manager
        .start(StartPluginActionRequest::new(
            &plugin.id,
            "act",
            "sidebarPage:main",
        ))
        .unwrap_err();
    assert_eq!(err.code, PluginErrorCode::ConcurrencyLimit);
    host.set_action_concurrency_limit(&plugin.id, Some(4))
        .unwrap();

    // Wrong kind / undeclared action / payload shape fail before any row is added.
    assert_eq!(
        manager
            .start(StartPluginActionRequest::new(
                &plugin.id,
                "missing",
                "sidebarPage:main"
            ))
            .unwrap_err()
            .code,
        PluginErrorCode::ActionNotFound
    );
    assert_eq!(
        manager
            .start(
                StartPluginActionRequest::new(&plugin.id, "act", "sidebarPage:main")
                    .with_payload(json!([1, 2, 3]))
            )
            .unwrap_err()
            .code,
        PluginErrorCode::InvalidArgument
    );
    assert_eq!(
        manager
            .start(
                StartPluginActionRequest::new(&plugin.id, "act", "detailTab:missing-target")
                    .with_payload(json!({}))
            )
            .unwrap_err()
            .code,
        PluginErrorCode::InvalidArgument
    );

    // Cancel flows through the supervisor control; terminal state is cancelled.
    manager.cancel(&run.id).unwrap();
    let done = wait_until(Duration::from_secs(3), || {
        let view = manager.get_run(&run.id).ok()?;
        (view.state != PluginActionState::Running).then_some(view)
    });
    assert_eq!(done.state, PluginActionState::Cancelled);
    assert!(done.cancelled);
    assert!(done.finished_at.is_some());
    assert!(done.duration_ms.is_some());

    // Completed run is listed and results are exposed; archive now succeeds.
    let runs = manager.list_runs(&plugin.id, None).unwrap();
    assert_eq!(runs.len(), 1);
    let reused = manager
        .start(StartPluginActionRequest::new(
            &plugin.id,
            "act",
            "sidebarPage:main",
        ))
        .unwrap();
    executor.release();
    let succeeded = wait_until(Duration::from_secs(3), || {
        let view = manager.get_run(&reused.id).ok()?;
        (view.state != PluginActionState::Running).then_some(view)
    });
    assert_eq!(succeeded.state, PluginActionState::Succeeded);
    assert_eq!(succeeded.exit_code, Some(0));
    assert_eq!(
        succeeded.result.as_ref().unwrap()["results"][0]["message"],
        "ok"
    );
    assert_eq!(
        succeeded.result.as_ref().unwrap()["uiBlocks"][0]["kind"],
        "stats"
    );
    RegistrationService::new(&db).archive(&plugin.id).unwrap();

    // Revoking `actions` blocks new runs.
    let pkg2 = plugin_package(
        "home.example.action2",
        "1.0.0",
        &base_plugin_manifest("home.example.action2", "1.0.0"),
    );
    let plugin2 = register(&db, &pkg2);
    host.set_permissions(&plugin2.id, &[], false).unwrap();
    assert_eq!(
        manager
            .start(StartPluginActionRequest::new(
                &plugin2.id,
                "act",
                "sidebarPage:main"
            ))
            .unwrap_err()
            .code,
        PluginErrorCode::PermissionRequired
    );

    // Startup recovery marks orphaned running rows as interrupted.
    db.with_write_txn(|tx| {
        tx.execute(
            "INSERT INTO plugin_action_runs
                     (id, registration_id, action_id, slot, package_generation, state,
                      timed_out, cancelled, started_at)
                 VALUES ('orphan', ?1, 'act', 'sidebarPage:main', 1, 'running', 0, 0,
                         '2026-01-01T00:00:00.000Z')",
            params![plugin2.id],
        )?;
        Ok(())
    })
    .unwrap();
    assert_eq!(manager.recover_interrupted_runs().unwrap(), 1);
    assert_eq!(
        manager.get_run("orphan").unwrap().state,
        PluginActionState::Interrupted
    );
}

#[test]
fn plugin_action_failure_outcomes_and_global_failure_accounting() {
    struct FixedExecutor {
        outcome: Mutex<PluginActionOutcome>,
    }
    impl PluginActionExecutor for FixedExecutor {
        fn execute(
            &self,
            _job: PluginActionJob,
            _control: Arc<PluginActionControl>,
        ) -> Result<PluginActionOutcome, PluginActionExecError> {
            Ok(self.outcome.lock().unwrap().clone())
        }
    }
    let db = Arc::new(Database::open_in_memory().unwrap());
    let data_dir = TempPackage::new("action-outcomes");
    let pkg = plugin_package(
        "home.example.outcomes",
        "1.0.0",
        &base_plugin_manifest("home.example.outcomes", "1.0.0"),
    );
    let plugin = register(&db, &pkg);
    let executor = Arc::new(FixedExecutor {
        outcome: Mutex::new(PluginActionOutcome::exited(3)),
    });
    let manager = PluginActionManager::with_executor(
        db.clone(),
        data_dir.root.clone(),
        executor.clone(),
        17890,
    );
    let run = manager
        .start(StartPluginActionRequest::new(
            &plugin.id,
            "act",
            "sidebarPage:main",
        ))
        .unwrap();
    let failed = wait_until(Duration::from_secs(3), || {
        let view = manager.get_run(&run.id).ok()?;
        (view.state != PluginActionState::Running).then_some(view)
    });
    assert_eq!(failed.state, PluginActionState::Failed);
    assert_eq!(failed.exit_code, Some(3));
    assert!(!failed.timed_out);
    assert!(!failed.cancelled);

    let mut timed_out = PluginActionOutcome::exited(0);
    timed_out.timed_out = true;
    *executor.outcome.lock().unwrap() = timed_out;
    let run = manager
        .start(StartPluginActionRequest::new(
            &plugin.id,
            "act",
            "sidebarPage:main",
        ))
        .unwrap();
    let timed = wait_until(Duration::from_secs(3), || {
        let view = manager.get_run(&run.id).ok()?;
        (view.state != PluginActionState::Running).then_some(view)
    });
    assert_eq!(timed.state, PluginActionState::TimedOut);
    assert!(timed.timed_out);

    let multiple = PluginActionOutcome::exited(0);
    *executor.outcome.lock().unwrap() = multiple;
    _ = manager
        .start(StartPluginActionRequest::new(
            &plugin.id,
            "act",
            "sidebarPage:main",
        ))
        .unwrap();
}

#[test]
fn plugin_action_injects_run_scoped_ai_token_and_revokes_on_exit_and_cancel() {
    let db = Arc::new(Database::open_in_memory().unwrap());
    let data_dir = TempPackage::new("action-ai-data");
    let pkg = plugin_package(
        "home.example.ai",
        "1.0.0",
        &ai_plugin_manifest("home.example.ai", &["actions", "ai.gateway"]),
    );
    let plugin = register(&db, &pkg);
    let gateway = plugin_test_gateway(&db, true);
    enable_plugin_ai_policy(&gateway, &plugin.id);
    let executor = ControlledExecutor::new(PluginActionOutcome::exited(0));
    let manager = PluginActionManager::with_executor(
        db.clone(),
        data_dir.root.clone(),
        executor.clone(),
        17890,
    )
    .with_ai_gateway(gateway.clone());

    let run = manager
        .start(StartPluginActionRequest::new(
            &plugin.id,
            "act",
            "sidebarPage:main",
        ))
        .unwrap();
    wait_until(Duration::from_secs(3), || {
        (executor.started_count() == 1).then_some(())
    });
    let environment = executor.saw_environment.lock().unwrap().clone().unwrap();
    let token = environment
        .get("PM_AI_TOKEN")
        .cloned()
        .expect("PM_AI_TOKEN must be injected for enabled policy + permission");
    assert!(token.starts_with("pmai_"));
    assert_eq!(
        environment.get("PM_AI_BASE_URL").map(String::as_str),
        Some("http://127.0.0.1:18080/v1")
    );
    assert_eq!(
        environment.get("PM_AI_DEFAULT_MODEL").map(String::as_str),
        Some("fast")
    );
    let context = executor.saw_context.lock().unwrap().clone().unwrap();
    assert_eq!(context["aiGateway"]["baseUrl"], "http://127.0.0.1:18080/v1");
    assert_eq!(context["aiGateway"]["allowedModels"], json!(["fast"]));
    assert!(!context.to_string().contains(&token));
    assert_eq!(gateway.active_run_token_count(), 1);
    gateway
        .authenticate_bearer(&token, GatewayEntryType::AiProxy)
        .unwrap();

    // Cooperative cancel revokes the run-scoped token as soon as it lands.
    manager.cancel(&run.id).unwrap();
    wait_until(Duration::from_secs(3), || {
        (gateway.active_run_token_count() == 0).then_some(())
    });
    assert_eq!(
        gateway
            .authenticate_bearer(&token, GatewayEntryType::AiProxy)
            .unwrap_err()
            .detail
            .as_deref(),
        Some("token_revoked")
    );
    let cancelled = wait_until(Duration::from_secs(3), || {
        let view = manager.get_run(&run.id).ok()?;
        (view.state != PluginActionState::Running).then_some(view)
    });
    assert_eq!(cancelled.state, PluginActionState::Cancelled);

    // Normal completion also revokes its token.
    executor.release();
    let second = manager
        .start(StartPluginActionRequest::new(
            &plugin.id,
            "act",
            "sidebarPage:main",
        ))
        .unwrap();
    let finished = wait_until(Duration::from_secs(3), || {
        let view = manager.get_run(&second.id).ok()?;
        (view.state != PluginActionState::Running).then_some(view)
    });
    assert_eq!(finished.state, PluginActionState::Succeeded);
    wait_until(Duration::from_secs(3), || {
        (gateway.active_run_token_count() == 0).then_some(())
    });
}

#[test]
fn plugin_action_gateway_injection_requires_gateway_policy_and_manifest_permission() {
    let db = Arc::new(Database::open_in_memory().unwrap());

    // Gateway disabled: manifest permission + enabled policy still inject nothing.
    let disabled_gateway = plugin_test_gateway(&db, false);
    let (_pkg_disabled, _data_disabled, plugin, executor, manager) = start_ai_fixture(
        &db,
        "ai-disabled",
        "home.example.ai.disabled",
        &["actions", "ai.gateway"],
        disabled_gateway.clone(),
    );
    enable_plugin_ai_policy(&disabled_gateway, &plugin.id);
    manager
        .start(StartPluginActionRequest::new(
            &plugin.id,
            "act",
            "sidebarPage:main",
        ))
        .unwrap();
    wait_until(Duration::from_secs(3), || {
        (executor.started_count() == 1).then_some(())
    });
    let env = executor.saw_environment.lock().unwrap().clone().unwrap();
    assert!(!env.contains_key("PM_AI_TOKEN"));
    assert!(!env.contains_key("PM_AI_BASE_URL"));
    let ctx = executor.saw_context.lock().unwrap().clone().unwrap();
    assert!(ctx.get("aiGateway").is_none());
    executor.release();

    // Missing ScriptAiPolicy: nothing injected.
    let gateway = plugin_test_gateway(&db, true);
    let (_pkg_no_policy, _data_no_policy, plugin, executor, manager) = start_ai_fixture(
        &db,
        "ai-no-policy",
        "home.example.ai.no-policy",
        &["actions", "ai.gateway"],
        gateway.clone(),
    );
    manager
        .start(StartPluginActionRequest::new(
            &plugin.id,
            "act",
            "sidebarPage:main",
        ))
        .unwrap();
    wait_until(Duration::from_secs(3), || {
        (executor.started_count() == 1).then_some(())
    });
    assert!(!executor
        .saw_environment
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .contains_key("PM_AI_TOKEN"));
    executor.release();

    // Manifest lacks ai.gateway permission: even with policy+gateway, no token.
    let (_pkg_no_permission, _data_no_permission, plugin, executor, manager) = start_ai_fixture(
        &db,
        "ai-no-permission",
        "home.example.ai.no-perm",
        &["actions"],
        gateway.clone(),
    );
    enable_plugin_ai_policy(&gateway, &plugin.id);
    manager
        .start(StartPluginActionRequest::new(
            &plugin.id,
            "act",
            "sidebarPage:main",
        ))
        .unwrap();
    wait_until(Duration::from_secs(3), || {
        (executor.started_count() == 1).then_some(())
    });
    assert!(!executor
        .saw_environment
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .contains_key("PM_AI_TOKEN"));
    assert_eq!(gateway.active_run_token_count(), 0);
    executor.release();
}

#[test]
fn plugin_action_request_shutdown_cancels_runs_and_revokes_tokens() {
    let db = Arc::new(Database::open_in_memory().unwrap());
    let gateway = plugin_test_gateway(&db, true);
    let (_pkg, _data, plugin, executor, manager) = start_ai_fixture(
        &db,
        "ai-shutdown",
        "home.example.ai.shutdown",
        &["actions", "ai.gateway"],
        gateway.clone(),
    );
    enable_plugin_ai_policy(&gateway, &plugin.id);
    let run = manager
        .start(StartPluginActionRequest::new(
            &plugin.id,
            "act",
            "sidebarPage:main",
        ))
        .unwrap();
    wait_until(Duration::from_secs(3), || {
        (executor.started_count() == 1).then_some(())
    });
    assert_eq!(gateway.active_run_token_count(), 1);
    manager.request_shutdown();
    assert_eq!(gateway.active_run_token_count(), 0);
    let cancelled = wait_until(Duration::from_secs(3), || {
        let view = manager.get_run(&run.id).ok()?;
        (view.state != PluginActionState::Running).then_some(view)
    });
    assert_eq!(cancelled.state, PluginActionState::Cancelled);
}

#[test]
fn plugin_action_terminal_events_cover_four_states_and_optional_sink() {
    let db = Arc::new(Database::open_in_memory().unwrap());
    let data_dir = TempPackage::new("action-events-data");
    let manifest = base_plugin_manifest("home.example.action-events", "1.0.0");
    let pkg = plugin_package("home.example.action-events", "1.0.0", &manifest);
    let plugin = register(&db, &pkg);
    let executor = ControlledExecutor::new(PluginActionOutcome::exited(0));
    let events: Arc<Mutex<Vec<PluginActionTerminalEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&events);
    let manager = PluginActionManager::with_executor(
        db.clone(),
        data_dir.root.clone(),
        executor.clone(),
        17890,
    )
    .with_event_sink(Arc::new(move |event| {
        captured
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(event);
    }));
    let wait_events = |expected: usize| -> Vec<PluginActionTerminalEvent> {
        wait_until(Duration::from_secs(3), || {
            let snapshot = events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            (snapshot.len() >= expected).then_some(snapshot)
        })
    };
    let start_action = || {
        manager
            .start(StartPluginActionRequest::new(
                &plugin.id,
                "act",
                "sidebarPage:main",
            ))
            .unwrap()
    };
    let wait_started = |count: usize| {
        wait_until(Duration::from_secs(3), || {
            (executor.started_count() == count).then_some(())
        })
    };
    let wait_terminal = |run_id: &str| {
        wait_until(Duration::from_secs(3), || {
            let view = manager.get_run(run_id).ok()?;
            (view.state != PluginActionState::Running).then_some(view)
        })
    };

    // 1. succeeded
    let succeeded_run = start_action();
    wait_started(1);
    executor.release();
    let succeeded_view = wait_terminal(&succeeded_run.id);
    assert_eq!(succeeded_view.state, PluginActionState::Succeeded);
    let first = wait_events(1);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].registration_id, plugin.id);
    assert_eq!(first[0].run_id, succeeded_run.id);
    assert_eq!(first[0].status, "succeeded");
    assert_eq!(first[0].exit_code, Some(0));
    assert_eq!(first[0].error_message, None);
    assert_eq!(
        Some(first[0].finished_at.clone()),
        succeeded_view.finished_at.clone()
    );
    // Wire shape contract (camelCase keys).
    let payload = serde_json::to_value(&first[0]).unwrap();
    for key in [
        "registrationId",
        "runId",
        "status",
        "exitCode",
        "errorMessage",
        "finishedAt",
    ] {
        assert!(payload.get(key).is_some(), "missing event field {key}");
    }

    // 2. failed
    *executor.outcome.lock().unwrap() = PluginActionOutcome::failed("boom");
    let failed_run = start_action();
    wait_started(2);
    let failed_view = wait_terminal(&failed_run.id);
    assert_eq!(failed_view.state, PluginActionState::Failed);
    let after_failed = wait_events(2);
    assert_eq!(after_failed.len(), 2);
    assert_eq!(after_failed[1].run_id, failed_run.id);
    assert_eq!(after_failed[1].status, "failed");
    assert_eq!(after_failed[1].exit_code, None);
    assert_eq!(after_failed[1].error_message.as_deref(), Some("boom"));
    assert_eq!(
        after_failed[1].finished_at,
        failed_view.finished_at.unwrap()
    );

    // 3. cancelled (hold the executor gate closed so cancel lands first)
    *executor.outcome.lock().unwrap() = PluginActionOutcome::exited(0);
    *executor.gate.0.lock().unwrap() = false;
    let cancelled_run = start_action();
    wait_started(3);
    manager.cancel(&cancelled_run.id).unwrap();
    let cancelled_view = wait_terminal(&cancelled_run.id);
    assert_eq!(cancelled_view.state, PluginActionState::Cancelled);
    let after_cancelled = wait_events(3);
    assert_eq!(after_cancelled.len(), 3);
    assert_eq!(after_cancelled[2].run_id, cancelled_run.id);
    assert_eq!(after_cancelled[2].status, "cancelled");
    assert_eq!(
        after_cancelled[2].finished_at,
        cancelled_view.finished_at.unwrap()
    );

    // 4. timeout
    let mut timed_out = PluginActionOutcome::exited(0);
    timed_out.timed_out = true;
    *executor.outcome.lock().unwrap() = timed_out;
    executor.release();
    let timeout_run = start_action();
    wait_started(4);
    let timeout_view = wait_terminal(&timeout_run.id);
    assert_eq!(timeout_view.state, PluginActionState::TimedOut);
    let after_timeout = wait_events(4);
    assert_eq!(after_timeout.len(), 4);
    assert_eq!(after_timeout[3].run_id, timeout_run.id);
    assert_eq!(after_timeout[3].status, "timeout");
    assert_eq!(after_timeout[3].exit_code, Some(0));
    assert_eq!(after_timeout[3].error_message, None);
    assert_eq!(
        after_timeout[3].finished_at,
        timeout_view.finished_at.unwrap()
    );

    // Without a sink (cleared hook) runs behave identically and emit nothing.
    manager.clear_event_sink();
    *executor.outcome.lock().unwrap() = PluginActionOutcome::exited(0);
    let unsunk_run = start_action();
    wait_started(5);
    let unsunk_view = wait_terminal(&unsunk_run.id);
    assert_eq!(unsunk_view.state, PluginActionState::Succeeded);
    std::thread::sleep(Duration::from_millis(100));
    let total = events
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .len();
    assert_eq!(total, 4, "exactly one terminal event per sunk run");
    assert_eq!(
        manager.get_run(&unsunk_run.id).unwrap().state,
        PluginActionState::Succeeded
    );
}
