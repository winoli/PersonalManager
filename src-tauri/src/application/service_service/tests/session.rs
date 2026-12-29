use super::*;

#[test]
fn manual_start_persists_session_chain_activity_and_revision_atomically() {
    let harness = Harness::new("start-persist", base_policy());
    let before = harness.env.db.current_revision().unwrap();
    let snapshot = harness
        .service
        .start(&harness.registration_id, ServiceTrigger::Manual)
        .unwrap();
    assert_eq!(snapshot.state, ServiceState::Starting);
    let session_id = snapshot.session_id.clone().expect("session id");
    let chain_id = snapshot.recovery_chain_id.clone().expect("chain id");
    assert_eq!(snapshot.restart_attempt, 0);
    assert_eq!(snapshot.restart_budget_used, 0);
    assert_eq!(snapshot.remaining_restarts, 3);
    assert!(snapshot.pid.is_some());
    assert_eq!(harness.factory.launch_count(), 1);
    assert!(harness.env.db.current_revision().unwrap() > before);

    let session = &sessions(&harness.env.db)[0];
    assert_eq!(text(session, "state"), "starting");
    assert_eq!(text(session, "trigger_type"), "manual");
    assert_eq!(text(session, "recovery_chain_id"), chain_id);
    assert_eq!(text(session, "id"), session_id);
    assert_eq!(session["pid"].as_i64(), snapshot.pid.map(i64::from));
    assert!(session["started_at"].as_str().is_some());

    let chain = &chains(&harness.env.db)[0];
    assert_eq!(text(chain, "id"), chain_id);
    assert_eq!(text(chain, "state"), "active");
    assert_eq!(chain["restart_attempt"].as_i64(), Some(0));
    assert_eq!(chain["restart_budget_used"].as_i64(), Some(0));
    assert!(chain["next_restart_at"].is_null());

    let kinds = activity_kinds(&harness.env.db);
    assert_eq!(
        kinds.last().map(String::as_str),
        Some("service_starting"),
        "service start must project an Activity (registration_created comes from registration)"
    );
    let all_activities = activities(&harness.env.db);
    let activity = all_activities.last().unwrap();
    assert_eq!(text(activity, "entity_type"), "service");
    assert_eq!(text(activity, "entity_id"), text(chain, "service_id"));

    let context_path = harness
        .env
        .data_dir
        .join("runs")
        .join(&session_id)
        .join("context.json");
    assert!(
        context_path.is_file(),
        "context.json is written before spawn"
    );
    let context: Value =
        serde_json::from_str(&fs::read_to_string(&context_path).unwrap()).unwrap();
    assert_eq!(context["kind"], "service");
    assert_eq!(context["runId"], session_id);
    assert_eq!(context["trigger"]["type"], "manual");
    assert_eq!(context["service"]["sessionId"], session_id);
    assert_eq!(context["service"]["recoveryChainId"], chain_id);
    assert_eq!(context["service"]["restartAttempt"], 0);

    // clean stop
    harness.service.stop(&harness.registration_id).unwrap();
    harness.factory.exit(&session_id, 0);
    harness.wait_state(ServiceState::Stopped);
}

#[test]
fn late_ready_after_timeout_enters_running_not_ready_then_ready_without_killing() {
    let mut policy = base_policy();
    policy.ready_timeout_seconds = 5;
    let harness = Harness::new("late-ready", policy);
    let start = harness
        .service
        .start(&harness.registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session_id = start.session_id.clone().unwrap();

    harness.clock.advance_secs(6);
    let timed_out = harness.wait_state(ServiceState::RunningNotReady);
    assert_eq!(timed_out.session_id.as_deref(), Some(session_id.as_str()));
    assert!(harness.factory.alive(&session_id));
    assert!(harness.factory.cancel_reasons(&session_id).is_empty());
    assert_eq!(
        text(&sessions(&harness.env.db)[0], "state"),
        "running_not_ready"
    );
    assert!(activity_kinds(&harness.env.db).contains(&"service_ready_timeout".to_string()));

    harness
        .factory
        .emit_ready(&session_id, "http://127.0.0.1:9001");
    let ready = harness.wait_state(ServiceState::Ready);
    assert_eq!(ready.session_id.as_deref(), Some(session_id.as_str()));
    assert!(harness.factory.alive(&session_id));
    assert!(harness.factory.cancel_reasons(&session_id).is_empty());
    let session = &sessions(&harness.env.db)[0];
    assert_eq!(text(session, "state"), "ready");
    assert!(session["ready_at"].as_str().is_some());
    let saved: Value =
        serde_json::from_str(session["ready_addresses_json"].as_str().unwrap()).unwrap();
    assert_eq!(saved["url"], "http://127.0.0.1:9001");
    assert_eq!(saved["links"][0]["label"], "Admin");
    assert!(activity_kinds(&harness.env.db).contains(&"service_ready".to_string()));

    // a later valid ready updates the address without creating a session
    harness
        .factory
        .emit_ready(&session_id, "http://127.0.0.1:9002");
    wait_until("ready address update".to_string(), || {
        let rows = sessions(&harness.env.db);
        let session = &rows[0];
        let saved: Value =
            serde_json::from_str(session["ready_addresses_json"].as_str().unwrap_or("{}"))
                .ok()?;
        if saved["url"] == "http://127.0.0.1:9002" {
            Some(())
        } else {
            None
        }
    });
    assert_eq!(count(&harness.env.db, "service_sessions"), 1);
    let snapshot = harness.snapshot();
    assert_eq!(snapshot.state, ServiceState::Ready);
    assert_eq!(snapshot.session_id.as_deref(), Some(session_id.as_str()));
    assert_eq!(
        snapshot.ready.as_ref().unwrap().url,
        "http://127.0.0.1:9002"
    );
    assert!(activity_kinds(&harness.env.db).contains(&"service_ready_updated".to_string()));

    harness.service.stop(&harness.registration_id).unwrap();
    harness.factory.exit(&session_id, 0);
    harness.wait_state(ServiceState::Stopped);
}

#[test]
fn old_session_events_are_ignored_after_new_session_starts() {
    let harness = Harness::new("old-session", policy_with(true, 2, &[1]));
    let first = harness
        .service
        .start(&harness.registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session_a = first.session_id.clone().unwrap();
    harness.factory.exit(&session_a, 1);
    harness.wait_state(ServiceState::WaitingRestart);

    harness.clock.advance_secs(1);
    let started_b = harness.wait_launch_count(2);
    assert_eq!(started_b.state, ServiceState::Starting);
    let session_b = started_b.session_id.clone().unwrap();
    assert_ne!(session_a, session_b);
    assert_eq!(
        started_b.recovery_chain_id, first.recovery_chain_id,
        "auto restart keeps the recovery chain"
    );
    assert_eq!(started_b.restart_attempt, 1);
    let db_sessions = sessions(&harness.env.db);
    assert_eq!(db_sessions.len(), 2);
    assert_eq!(text(&db_sessions[0], "state"), "waiting_restart");
    assert_eq!(text(&db_sessions[1], "state"), "starting");
    assert_eq!(text(&db_sessions[1], "trigger_type"), "restart");

    // Late ready for the old session must be ignored.
    harness
        .factory
        .emit_ready(&session_a, "http://127.0.0.1:1111");
    std::thread::sleep(StdDuration::from_millis(80));
    let snapshot = harness.snapshot();
    assert_eq!(snapshot.state, ServiceState::Starting);
    assert_eq!(snapshot.session_id.as_deref(), Some(session_b.as_str()));
    let rows = sessions(&harness.env.db);
    assert_eq!(text(&rows[1], "state"), "starting");
    assert!(rows[1]["ready_at"].is_null());

    // Same-session ready for the new session is accepted.
    harness
        .factory
        .emit_ready(&session_b, "http://127.0.0.1:2222");
    let ready = harness.wait_state(ServiceState::Ready);
    assert_eq!(ready.session_id.as_deref(), Some(session_b.as_str()));
    assert_eq!(ready.ready.as_ref().unwrap().url, "http://127.0.0.1:2222");

    harness.service.stop(&harness.registration_id).unwrap();
    harness.factory.exit(&session_b, 0);
    harness.wait_state(ServiceState::Stopped);
}

#[test]
fn stop_ready_race_ignores_ready_accepted_after_stop() {
    let harness = Harness::new("stop-ready-race", base_policy());
    let start = harness
        .service
        .start(&harness.registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session_id = start.session_id.clone().unwrap();
    let stopping = harness.service.stop(&harness.registration_id).unwrap();
    assert_eq!(stopping.state, ServiceState::Stopping);
    assert_eq!(
        harness.factory.cancel_reasons(&session_id),
        vec![CancelReason::User]
    );

    harness
        .factory
        .emit_ready(&session_id, "http://127.0.0.1:3333");
    std::thread::sleep(StdDuration::from_millis(80));
    let snapshot = harness.snapshot();
    assert_eq!(
        snapshot.state,
        ServiceState::Stopping,
        "late ready must be ignored"
    );
    assert!(snapshot.ready.is_none());
    let session = &sessions(&harness.env.db)[0];
    assert_eq!(text(session, "state"), "stopping");
    assert!(session["ready_at"].is_null());
    assert!(!activity_kinds(&harness.env.db).contains(&"service_ready".to_string()));

    harness.factory.exit(&session_id, 0);
    let stopped = harness.wait_state(ServiceState::Stopped);
    assert_eq!(stopped.state, ServiceState::Stopped);
    let rows = sessions(&harness.env.db);
    assert_eq!(text(&rows[0], "state"), "stopped");
    assert_eq!(rows[0]["exit_code"].as_i64(), Some(0));
    assert!(rows[0]["finished_at"].as_str().is_some());
    assert!(!activity_kinds(&harness.env.db).contains(&"service_crashed".to_string()));
    assert!(
        harness.notifications().is_empty(),
        "manual stop never notifies"
    );
}

#[test]
fn exit_before_ready_is_start_failed_and_exit_zero_after_ready_is_crashed() {
    let harness = Harness::new("failure-classification", base_policy());
    let first = harness
        .service
        .start(&harness.registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session_a = first.session_id.clone().unwrap();
    harness.factory.exit(&session_a, 0);
    harness.wait_state(ServiceState::StartFailed);
    let row = &sessions(&harness.env.db)[0];
    assert_eq!(text(row, "state"), "start_failed");
    assert_eq!(row["exit_code"].as_i64(), Some(0));
    assert!(row["finished_at"].as_str().is_some());
    assert!(activity_kinds(&harness.env.db).contains(&"service_start_failed".to_string()));
    assert!(!activity_kinds(&harness.env.db).contains(&"service_crashed".to_string()));
    let notifications = harness.notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(
        notifications[0].kind,
        RecoveryNotificationKind::FailureRetained
    );

    let second = harness
        .service
        .start(&harness.registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session_b = second.session_id.clone().unwrap();
    assert_ne!(second.recovery_chain_id, first.recovery_chain_id);
    assert_eq!(second.restart_attempt, 0);
    harness
        .factory
        .emit_ready(&session_b, "http://127.0.0.1:4444");
    harness.wait_state(ServiceState::Ready);
    harness.factory.exit(&session_b, 0);
    harness.wait_state(ServiceState::Crashed);

    let rows = sessions(&harness.env.db);
    assert_eq!(text(&rows[1], "state"), "crashed");
    assert_eq!(rows[1]["exit_code"].as_i64(), Some(0));
    assert!(activity_kinds(&harness.env.db).contains(&"service_crashed".to_string()));
    let notifications = harness.notifications();
    assert_eq!(notifications.len(), 2);
    assert_eq!(
        notifications[1].kind,
        RecoveryNotificationKind::FailureRetained
    );
    assert_eq!(notifications[1].failure_state, ServiceState::Crashed);
}


#[test]
fn spawn_failure_is_classified_as_start_failed_and_scrubs_context() {
    let harness = Harness::new("spawn-fail", base_policy());
    harness.factory.set_fail_launches(true);
    let started = harness
        .service
        .start(&harness.registration_id, ServiceTrigger::Manual)
        .unwrap();
    assert_eq!(started.state, ServiceState::StartFailed);
    let session_id = started.session_id.clone().unwrap();
    let row = &sessions(&harness.env.db)[0];
    assert_eq!(text(row, "state"), "start_failed");
    assert!(row["summary"]
        .as_str()
        .unwrap_or("")
        .contains("fake spawn failure"));
    assert!(activity_kinds(&harness.env.db).contains(&"service_start_failed".to_string()));
    let context_path = harness
        .env
        .data_dir
        .join("runs")
        .join(&session_id)
        .join("context.json");
    assert!(
        !context_path.exists(),
        "failed launch must not leave context.json"
    );
    let notifications = harness.notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(
        notifications[0].kind,
        RecoveryNotificationKind::FailureRetained
    );
}
