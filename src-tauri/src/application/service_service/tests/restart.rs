use super::*;

#[test]
fn auto_restart_disabled_retains_failure_and_never_spends_budget() {
    let harness = Harness::new("auto-off", policy_with(false, 3, &[1]));
    let start = harness
        .service
        .start(&harness.registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session_id = start.session_id.unwrap();
    harness
        .factory
        .emit_ready(&session_id, "http://127.0.0.1:5000");
    harness.wait_state(ServiceState::Ready);
    harness.factory.exit(&session_id, 7);
    harness.wait_state(ServiceState::Crashed);

    harness.clock.advance_secs(30);
    std::thread::sleep(StdDuration::from_millis(80));
    let snapshot = harness.snapshot();
    assert_eq!(snapshot.state, ServiceState::Crashed);
    assert_eq!(snapshot.restart_budget_used, 0);
    assert_eq!(snapshot.restart_attempt, 0);
    assert_eq!(snapshot.remaining_restarts, 3);
    assert_eq!(harness.factory.launch_count(), 1);
    let chain = &chains(&harness.env.db)[0];
    assert_eq!(chain["restart_budget_used"].as_i64(), Some(0));
    assert_eq!(chain["restart_attempt"].as_i64(), Some(0));
    assert!(chain["next_restart_at"].is_null());
    assert_eq!(harness.notifications().len(), 1);
    assert!(!activity_kinds(&harness.env.db).contains(&"service_restart_scheduled".to_string()));
}

#[test]
fn auto_restart_backoff_budget_exhaustion_and_notification_rules() {
    let harness = Harness::new("budget-exhaustion", policy_with(true, 2, &[1, 2]));
    let trigger = ServiceTrigger::Manual;
    let first = harness
        .service
        .start(&harness.registration_id, trigger)
        .unwrap();
    let session0 = first.session_id.clone().unwrap();
    let chain_id = first.recovery_chain_id.clone().unwrap();
    harness.factory.exit(&session0, 1);
    let waiting = harness.wait_state(ServiceState::WaitingRestart);
    assert_eq!(waiting.restart_budget_used, 1);
    assert_eq!(waiting.restart_attempt, 1);
    assert_eq!(waiting.remaining_restarts, 1);
    assert!(waiting.next_restart_at.is_some());
    let chain = &chains(&harness.env.db)[0];
    assert_eq!(text(chain, "state"), "waiting_restart");
    assert_eq!(chain["restart_attempt"].as_i64(), Some(1));
    assert_eq!(chain["restart_budget_used"].as_i64(), Some(1));
    assert!(chain["next_restart_at"].as_str().is_some());
    assert!(activity_kinds(&harness.env.db).contains(&"service_restart_scheduled".to_string()));
    let notifications = harness.notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(
        notifications[0].kind,
        RecoveryNotificationKind::RecoveryCycleStarted
    );
    assert_eq!(notifications[0].recovery_chain_id, chain_id);

    harness.clock.advance_secs(1);
    let second = harness.wait_launch_count(2);
    assert_eq!(second.state, ServiceState::Starting);
    assert_eq!(second.restart_attempt, 1);
    let session1 = second.session_id.clone().unwrap();
    let chain = &chains(&harness.env.db)[0];
    assert_eq!(text(chain, "state"), "active");
    assert!(chain["next_restart_at"].is_null());
    assert_eq!(
        text(&sessions(&harness.env.db)[1], "trigger_type"),
        "restart"
    );

    // middle failure: activity only, no notification
    harness.factory.exit(&session1, 2);
    let waiting2 = harness.wait_state(ServiceState::WaitingRestart);
    assert_eq!(waiting2.restart_budget_used, 2);
    assert_eq!(waiting2.restart_attempt, 2);
    assert_eq!(
        harness.notifications().len(),
        1,
        "middle failures must not notify"
    );
    let chain = &chains(&harness.env.db)[0];
    assert_eq!(chain["restart_budget_used"].as_i64(), Some(2));
    assert!(chain["next_restart_at"].as_str().is_some());

    let waiting_at = waiting2.next_restart_at.unwrap();
    assert_eq!(
        waiting_at,
        t0() + Duration::seconds(1 + 2),
        "second ladder value"
    );

    harness.clock.advance_secs(2);
    let third = harness.wait_launch_count(3);
    let session2 = third.session_id.clone().unwrap();
    assert_eq!(third.restart_attempt, 2);
    assert_eq!(third.restart_budget_used, 2);

    harness.factory.exit(&session2, 3);
    let failed = harness.wait_state(ServiceState::RestartFailed);
    assert_eq!(failed.restart_budget_used, 2);
    assert_eq!(failed.restart_attempt, 2);
    assert_eq!(failed.remaining_restarts, 0);
    let chain = &chains(&harness.env.db)[0];
    assert_eq!(text(chain, "state"), "restart_failed");
    assert_eq!(chain["restart_budget_used"].as_i64(), Some(2));
    assert_eq!(chain["restart_attempt"].as_i64(), Some(2));
    assert!(chain["next_restart_at"].is_null());
    let rows = sessions(&harness.env.db);
    assert_eq!(text(&rows[2], "state"), "restart_failed");
    assert!(activity_kinds(&harness.env.db).contains(&"service_restart_failed".to_string()));
    let notifications = harness.notifications();
    assert_eq!(notifications.len(), 2);
    assert_eq!(
        notifications[1].kind,
        RecoveryNotificationKind::RecoveryExhausted
    );
    assert_eq!(notifications[1].recovery_chain_id, chain_id);

    harness.clock.advance_secs(60);
    std::thread::sleep(StdDuration::from_millis(80));
    assert_eq!(
        harness.factory.launch_count(),
        3,
        "exhausted chain must not restart"
    );
    assert_eq!(harness.snapshot().state, ServiceState::RestartFailed);
}

#[test]
fn max_restarts_zero_merges_first_and_final_notification() {
    let harness = Harness::new("merge-zero", policy_with(true, 0, &[1]));
    let start = harness
        .service
        .start(&harness.registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session_id = start.session_id.unwrap();
    harness.factory.exit(&session_id, 1);
    let failed = harness.wait_state(ServiceState::RestartFailed);
    assert_eq!(failed.restart_budget_used, 0);
    assert_eq!(failed.restart_attempt, 0);
    let chain = &chains(&harness.env.db)[0];
    assert_eq!(text(chain, "state"), "restart_failed");
    assert_eq!(chain["restart_budget_used"].as_i64(), Some(0));
    let notifications = harness.notifications();
    assert_eq!(
        notifications.len(),
        1,
        "first and final notification must merge"
    );
    assert_eq!(
        notifications[0].kind,
        RecoveryNotificationKind::MergedFirstAndFinal
    );

    harness.clock.advance_secs(30);
    std::thread::sleep(StdDuration::from_millis(80));
    assert_eq!(harness.factory.launch_count(), 1);
}

#[test]
fn stable_reset_clears_budget_but_keeps_attempt_and_rearms_cycle_notification() {
    let mut policy = policy_with(true, 1, &[1]);
    policy.stable_reset_seconds = 60;
    let harness = Harness::new("stable-reset", policy);
    let first = harness
        .service
        .start(&harness.registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session0 = first.session_id.unwrap();
    harness.factory.exit(&session0, 1);
    harness.wait_state(ServiceState::WaitingRestart);
    assert_eq!(harness.notifications().len(), 1);

    harness.clock.advance_secs(1);
    let second = harness.wait_launch_count(2);
    let session1 = second.session_id.unwrap();
    assert_eq!(second.restart_attempt, 1);
    harness
        .factory
        .emit_ready(&session1, "http://127.0.0.1:6001");
    harness.wait_state(ServiceState::Ready);

    harness.clock.advance_secs(59);
    std::thread::sleep(StdDuration::from_millis(80));
    assert_eq!(harness.snapshot().restart_budget_used, 1);

    harness.clock.advance_secs(2);
    wait_until("stable reset".to_string(), || {
        let chain = &chains(&harness.env.db)[0];
        if chain["restart_budget_used"].as_i64() == Some(0) {
            Some(())
        } else {
            None
        }
    });
    let after_reset = harness.snapshot();
    assert_eq!(after_reset.state, ServiceState::Ready);
    assert_eq!(after_reset.restart_budget_used, 0);
    assert_eq!(after_reset.restart_attempt, 1, "attempt never rolls back");
    assert_eq!(after_reset.remaining_restarts, 1);
    let chain = &chains(&harness.env.db)[0];
    assert_eq!(chain["restart_attempt"].as_i64(), Some(1));
    assert!(activity_kinds(&harness.env.db).contains(&"service_stable_reset".to_string()));

    // Next failure starts a fresh notification cycle and uses the next attempt ordinal.
    harness.factory.exit(&session1, 5);
    let waiting = harness.wait_state(ServiceState::WaitingRestart);
    assert_eq!(waiting.restart_budget_used, 1);
    assert_eq!(waiting.restart_attempt, 2);
    let notifications = harness.notifications();
    assert_eq!(notifications.len(), 2);
    assert_eq!(
        notifications[1].kind,
        RecoveryNotificationKind::RecoveryCycleStarted
    );
    harness.clock.advance_secs(1);
    let third = harness.wait_launch_count(3);
    assert_eq!(third.restart_attempt, 2);
}

#[test]
fn cancel_waiting_restart_transitions_to_stopped_and_cancels_chain() {
    let harness = Harness::new("cancel-wait", policy_with(true, 2, &[5]));
    let start = harness
        .service
        .start(&harness.registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session_id = start.session_id.unwrap();
    harness.factory.exit(&session_id, 1);
    harness.wait_state(ServiceState::WaitingRestart);

    harness.clock.advance_secs(2);
    let stopped = harness.service.stop(&harness.registration_id).unwrap();
    assert_eq!(stopped.state, ServiceState::Stopped);
    let rows = sessions(&harness.env.db);
    assert_eq!(text(&rows[0], "state"), "stopped");
    assert!(rows[0]["finished_at"].as_str().is_some());
    let chain = &chains(&harness.env.db)[0];
    assert_eq!(text(chain, "state"), "cancelled");
    assert!(chain["next_restart_at"].is_null());
    assert!(activity_kinds(&harness.env.db).contains(&"service_recovery_cancelled".to_string()));
    assert!(
        harness.notifications().len() == 1,
        "only the cycle-start notification"
    );

    harness.clock.advance_secs(30);
    std::thread::sleep(StdDuration::from_millis(80));
    assert_eq!(harness.factory.launch_count(), 1, "timer must be cancelled");
    assert_eq!(harness.snapshot().state, ServiceState::Stopped);
}

#[test]
fn manual_restart_during_wait_creates_new_chain_and_resets_counters() {
    let harness = Harness::new("restart-new-chain", policy_with(true, 2, &[5]));
    let first = harness
        .service
        .start(&harness.registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session0 = first.session_id.unwrap();
    let chain0 = first.recovery_chain_id.clone().unwrap();
    harness.factory.exit(&session0, 1);
    harness.wait_state(ServiceState::WaitingRestart);

    let restarted = harness.service.restart(&harness.registration_id).unwrap();
    assert_eq!(restarted.state, ServiceState::Starting);
    let chain1 = restarted.recovery_chain_id.clone().unwrap();
    assert_ne!(chain0, chain1);
    assert_eq!(restarted.restart_attempt, 0);
    assert_eq!(restarted.restart_budget_used, 0);
    assert_eq!(restarted.remaining_restarts, 2);
    let session1 = restarted.session_id.clone().unwrap();
    assert_ne!(session0, session1);
    assert_eq!(harness.factory.launch_count(), 2);
    let rows = sessions(&harness.env.db);
    assert_eq!(rows.len(), 2);
    assert_eq!(text(&rows[0], "state"), "stopped");
    assert_eq!(text(&rows[1], "state"), "starting");
    assert_eq!(text(&rows[1], "trigger_type"), "restart");
    assert_eq!(text(&rows[1], "recovery_chain_id"), chain1);
    let chains_rows = chains(&harness.env.db);
    assert_eq!(chains_rows.len(), 2);
    assert_eq!(text(&chains_rows[0], "state"), "cancelled");
    assert_eq!(text(&chains_rows[1], "state"), "active");
    assert_eq!(chains_rows[1]["restart_attempt"].as_i64(), Some(0));
    assert_eq!(chains_rows[1]["restart_budget_used"].as_i64(), Some(0));

    let context_path = harness
        .env
        .data_dir
        .join("runs")
        .join(&session1)
        .join("context.json");
    let context: Value =
        serde_json::from_str(&fs::read_to_string(&context_path).unwrap()).unwrap();
    assert_eq!(context["trigger"]["type"], "restart");
    assert_eq!(context["service"]["recoveryChainId"], chain1);
    assert_eq!(context["service"]["restartAttempt"], 0);

    // Old timer must not resurrect the old chain.
    harness.clock.advance_secs(30);
    std::thread::sleep(StdDuration::from_millis(80));
    assert_eq!(harness.factory.launch_count(), 2);
    assert_eq!(
        harness.snapshot().recovery_chain_id.as_deref(),
        Some(chain1.as_str())
    );
}

#[test]
fn manual_restart_while_ready_stops_old_session_and_starts_new_chain() {
    let harness = Harness::new("restart-active", policy_with(false, 2, &[5]));
    let service = harness.service.clone();
    let registration_id = harness.registration_id.clone();
    let first = service
        .start(&registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session_a = first.session_id.unwrap();
    let chain_a = first.recovery_chain_id.unwrap();
    harness
        .factory
        .emit_ready(&session_a, "http://127.0.0.1:7001");
    harness.wait_state(ServiceState::Ready);

    let restarter = service.clone();
    let reg_for_thread = registration_id.clone();
    let handle = std::thread::spawn(move || restarter.restart(&reg_for_thread));
    wait_until("restart stop request".to_string(), || {
        let snapshot = service.snapshot(&registration_id).unwrap().unwrap();
        let reasons = harness.factory.cancel_reasons(&session_a);
        if snapshot.state == ServiceState::Stopping && reasons.contains(&CancelReason::Restart)
        {
            Some(())
        } else {
            None
        }
    });
    harness.factory.exit(&session_a, 0);
    let restarted = handle.join().unwrap().unwrap();
    assert_eq!(restarted.state, ServiceState::Starting);
    let session_b = restarted.session_id.clone().unwrap();
    let chain_b = restarted.recovery_chain_id.clone().unwrap();
    assert_ne!(session_a, session_b);
    assert_ne!(chain_a, chain_b);
    assert_eq!(harness.factory.launch_count(), 2);

    let rows = sessions(&harness.env.db);
    assert_eq!(text(&rows[0], "state"), "stopped");
    assert!(rows[0]["finished_at"].as_str().is_some());
    assert_eq!(text(&rows[1], "state"), "starting");
    assert_eq!(text(&rows[1], "trigger_type"), "restart");
    assert_eq!(text(&rows[1], "recovery_chain_id"), chain_b);
    assert_eq!(chains(&harness.env.db).len(), 2);

    let old_run = harness.env.data_dir.join("runs").join(&session_a);
    assert!(!old_run.exists(), "old session context must be scrubbed");
    let new_context = harness
        .env
        .data_dir
        .join("runs")
        .join(&session_b)
        .join("context.json");
    assert!(new_context.is_file());

    service.stop(&registration_id).unwrap();
    harness.factory.exit(&session_b, 0);
    harness.wait_state(ServiceState::Stopped);
}


#[test]
fn long_grace_restart_uses_old_policy_deadline_and_creates_new_chain_after_clock_advance() {
    let mut policy = base_policy();
    policy.stop_grace_seconds = 300;
    policy.ready_timeout_seconds = 60;
    let harness = Harness::new("long-grace-restart", policy);
    let service = harness.service.clone();
    let registration_id = harness.registration_id.clone();
    let first = service
        .start(&registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session_a = first.session_id.unwrap();
    let chain_a = first.recovery_chain_id.unwrap();
    // New policy is shorter, but the live session keeps the old 300 s grace.
    harness
        .env
        .db
        .with_write_txn(|tx| {
            tx.execute(
                "UPDATE service_definitions SET stop_grace_seconds = 1
                 WHERE registration_id = ?1",
                rusqlite::params![&registration_id],
            )?;
            Ok(())
        })
        .unwrap();

    let restarter = service.clone();
    let reg_for_thread = registration_id.clone();
    let handle = std::thread::spawn(move || restarter.restart(&reg_for_thread));
    wait_until("long grace restart stop request".into(), || {
        let snapshot = service.snapshot(&registration_id).unwrap().unwrap();
        let reasons = harness.factory.cancel_reasons(&session_a);
        if snapshot.state == ServiceState::Stopping && reasons.contains(&CancelReason::Restart)
        {
            Some(())
        } else {
            None
        }
    });
    harness.clock.advance_secs(299);
    std::thread::sleep(StdDuration::from_millis(80));
    assert_eq!(
        harness.snapshot().state,
        ServiceState::Stopping,
        "the old policy's 300 s grace must not be shortened by the new policy"
    );
    assert_eq!(harness.factory.launch_count(), 1);
    assert!(!handle.is_finished());

    harness.clock.advance_secs(1);
    let restarted = handle.join().unwrap().unwrap();
    assert_eq!(restarted.state, ServiceState::Starting);
    let session_b = restarted.session_id.unwrap();
    let chain_b = restarted.recovery_chain_id.unwrap();
    assert_ne!(session_a, session_b);
    assert_ne!(chain_a, chain_b);
    assert_eq!(restarted.restart_attempt, 0);
    assert_eq!(harness.factory.launch_count(), 2);
    let rows = sessions(&harness.env.db);
    assert_eq!(text(&rows[0], "state"), "stopped");
    assert_eq!(text(&rows[1], "state"), "starting");
    let context_path = harness
        .env
        .data_dir
        .join("runs")
        .join(&session_b)
        .join("context.json");
    let context: Value =
        serde_json::from_str(&fs::read_to_string(&context_path).unwrap()).unwrap();
    assert_eq!(
        context["cancellation"]["gracePeriodSeconds"], 1,
        "new session uses the new policy"
    );
    assert!(
        harness.notifications().is_empty(),
        "manual restart never notifies"
    );

    service.stop(&registration_id).unwrap();
    harness.factory.exit(&session_b, 0);
    harness.wait_state(ServiceState::Stopped);
}
