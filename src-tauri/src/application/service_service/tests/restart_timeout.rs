use super::*;

#[test]
fn abandoned_restart_timeout_does_not_start_new_chain_later() {
    let mut policy = base_policy();
    policy.stop_grace_seconds = 300;
    // The caller budget must comfortably cover actor wake-up under parallel
    // test/compile load; the timeout is still forced deterministically by the
    // 300 s stop grace (the old session cannot exit until the clock advances).
    let harness = Harness::new_with_wait_budget(
        "abandoned-restart",
        policy,
        StdDuration::from_secs(1),
    );
    let service = harness.service.clone();
    let registration_id = harness.registration_id.clone();
    let first = service
        .start(&registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session_a = first.session_id.unwrap();
    let (result_rx, handle) = spawn_restart(service.clone(), registration_id.clone());
    // Barrier: actor has accepted the stop and is waiting for the old
    // session to exit; it cannot claim the restart before that. Wait on the
    // fake process Condvar instead of polling snapshots.
    harness
        .factory
        .wait_cancel_reason(&session_a, CancelReason::Restart);
    assert_eq!(harness.snapshot().state, ServiceState::Stopping);
    let error = result_rx
        .recv_timeout(StdDuration::from_secs(10))
        .expect("restart timeout result")
        .unwrap_err();
    assert!(
        error.message.contains("timed out"),
        "expected response timeout, got {error:?}"
    );
    handle.join().unwrap();
    assert_eq!(harness.snapshot().state, ServiceState::Stopping);
    assert_eq!(harness.factory.launch_count(), 1);

    // The actor eventually force-terminates the old session; because the
    // caller already received a timeout, the pending restart must not
    // start a new chain afterwards.
    harness.clock.advance_secs(300);
    let stopped = harness.wait_state(ServiceState::Stopped);
    assert_eq!(stopped.state, ServiceState::Stopped);
    let snapshot = wait_until("actor settled after abandoned restart".into(), || {
        service.snapshot(&registration_id).ok().flatten()
    });
    assert_eq!(snapshot.state, ServiceState::Stopped);
    assert_eq!(
        harness.factory.launch_count(),
        1,
        "abandoned restart must not start after the caller saw a failure"
    );
    assert_eq!(sessions(&harness.env.db).len(), 1);
    assert_eq!(chains(&harness.env.db).len(), 1);
    assert!(
        harness.notifications().is_empty(),
        "abandoned manual restart must not notify as failure"
    );
    let rows = sessions(&harness.env.db);
    assert_eq!(text(&rows[0], "state"), "stopped");
    assert_eq!(
        harness.factory.cancel_reasons(&session_a),
        vec![CancelReason::Restart]
    );
}

#[test]
fn restart_timeout_wins_direct_path_before_actor_claims() {
    // The caller budget must comfortably cover actor wake-up under parallel
    // test/compile load; losing the wake-up race would abort the restart
    // before the direct WaitingRestart branch is entered.
    let harness = Harness::new_with_wait_budget(
        "timeout-direct",
        policy_with(true, 1, &[60]),
        StdDuration::from_secs(1),
    );
    let service = harness.service.clone();
    let registration_id = harness.registration_id.clone();
    let first = service
        .start(&registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session0 = first.session_id.unwrap();
    harness.factory.exit(&session0, 1);
    harness.wait_state(ServiceState::WaitingRestart);

    // Deterministic Condvar barrier: the direct WaitingRestart branch emits
    // its stopping projection before claiming the restart. Block there until
    // the caller budget has elapsed.
    let hook_gate = EventGate::new();
    let actor_gate = hook_gate.clone();
    service.set_test_event_hook(Arc::new(move |event| {
        if matches!(event, ServiceSupervisorEvent::Stopped { .. }) {
            actor_gate.enter_and_wait();
        }
    }));
    let (result_rx, handle) = spawn_restart(service.clone(), registration_id.clone());
    assert!(
        hook_gate.wait_entered(StdDuration::from_secs(10)),
        "actor reached stopping projection before claim"
    );
    let error = result_rx
        .recv_timeout(StdDuration::from_secs(10))
        .expect("restart timeout result")
        .unwrap_err();
    assert!(
        error.message.contains("timed out"),
        "expected timeout to win, got {error:?}"
    );
    handle.join().unwrap();
    hook_gate.release();
    let snapshot = wait_until("actor settled after direct timeout".into(), || {
        service.snapshot(&registration_id).ok().flatten()
    });
    assert_eq!(snapshot.state, ServiceState::Stopped);
    assert_eq!(
        harness.factory.launch_count(),
        1,
        "timeout must win before any new chain can start"
    );
    assert_eq!(sessions(&harness.env.db).len(), 1);
    assert_eq!(chains(&harness.env.db).len(), 1);
    assert_eq!(text(&chains(&harness.env.db)[0], "state"), "cancelled");
    assert_eq!(text(&sessions(&harness.env.db)[0], "state"), "stopped");
}

#[test]
fn restart_claimed_before_timeout_direct_returns_actual_start() {
    let harness = Harness::new_with_wait_budget(
        "claimed-direct",
        base_policy(),
        StdDuration::from_millis(500),
    );
    let service = harness.service.clone();
    let registration_id = harness.registration_id.clone();
    let first = service
        .start(&registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session0 = first.session_id.unwrap();
    let chain0 = first.recovery_chain_id.unwrap();
    service.stop(&registration_id).unwrap();
    harness.factory.exit(&session0, 0);
    harness.wait_state(ServiceState::Stopped);

    let (entered_rx, release_tx) = harness.factory.block_next_launch();
    let (result_rx, handle) = spawn_restart(service.clone(), registration_id.clone());
    entered_rx
        .recv_timeout(StdDuration::from_secs(5))
        .expect("actor claimed the restart and reached launch");
    assert!(
        result_rx
            .recv_timeout(StdDuration::from_millis(700))
            .is_err(),
        "after claiming, the caller must wait for the actual result instead of returning a false timeout"
    );
    release_tx.send(()).unwrap();
    let restarted = result_rx
        .recv_timeout(StdDuration::from_secs(2))
        .expect("actual restart result")
        .expect("restart succeeds");
    handle.join().unwrap();
    assert_eq!(restarted.state, ServiceState::Starting);
    let session1 = restarted.session_id.clone().unwrap();
    let chain1 = restarted.recovery_chain_id.clone().unwrap();
    assert_ne!(session0, session1);
    assert_ne!(chain0, chain1);
    assert_eq!(harness.factory.launch_count(), 2);
    assert_eq!(sessions(&harness.env.db).len(), 2);
    assert_eq!(chains(&harness.env.db).len(), 2);
    let snapshot = wait_until("claimed direct restart settled".into(), || {
        service.snapshot(&registration_id).ok().flatten()
    });
    assert_eq!(snapshot.state, ServiceState::Starting);
    assert_eq!(snapshot.session_id.as_deref(), Some(session1.as_str()));
    assert_eq!(harness.factory.launch_count(), 2, "no duplicate launch");

    service.stop(&registration_id).unwrap();
    harness.factory.exit(&session1, 0);
    harness.wait_state(ServiceState::Stopped);
}

#[test]
fn restart_claimed_before_timeout_delayed_returns_actual_start() {
    let mut policy = base_policy();
    policy.stop_grace_seconds = 300;
    let harness =
        Harness::new_with_wait_budget("claimed-delayed", policy, StdDuration::from_millis(500));
    let service = harness.service.clone();
    let registration_id = harness.registration_id.clone();
    let first = service
        .start(&registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session0 = first.session_id.unwrap();
    let chain0 = first.recovery_chain_id.unwrap();
    harness
        .factory
        .emit_ready(&session0, "http://127.0.0.1:7100");
    harness.wait_state(ServiceState::Ready);

    let (entered_rx, release_tx) = harness.factory.block_next_launch();
    let (result_rx, handle) = spawn_restart(service.clone(), registration_id.clone());
    wait_until("delayed restart stopping".into(), || {
        let snapshot = service.snapshot(&registration_id).unwrap().unwrap();
        let reasons = harness.factory.cancel_reasons(&session0);
        if snapshot.state == ServiceState::Stopping && reasons.contains(&CancelReason::Restart)
        {
            Some(())
        } else {
            None
        }
    });
    harness.clock.advance_secs(300);
    entered_rx
        .recv_timeout(StdDuration::from_secs(5))
        .expect("actor claimed the delayed restart and reached launch");
    assert!(
        result_rx
            .recv_timeout(StdDuration::from_millis(700))
            .is_err(),
        "after claiming the delayed restart, the caller must wait for the actual result"
    );
    release_tx.send(()).unwrap();
    let restarted = result_rx
        .recv_timeout(StdDuration::from_secs(2))
        .expect("actual delayed restart result")
        .expect("delayed restart succeeds");
    handle.join().unwrap();
    assert_eq!(restarted.state, ServiceState::Starting);
    let session1 = restarted.session_id.clone().unwrap();
    let chain1 = restarted.recovery_chain_id.clone().unwrap();
    assert_ne!(session0, session1);
    assert_ne!(chain0, chain1);
    assert_eq!(harness.factory.launch_count(), 2);
    let rows = sessions(&harness.env.db);
    assert_eq!(rows.len(), 2);
    assert_eq!(text(&rows[0], "state"), "stopped");
    assert_eq!(text(&rows[1], "state"), "starting");
    assert_eq!(chains(&harness.env.db).len(), 2);
    let snapshot = wait_until("claimed delayed restart settled".into(), || {
        service.snapshot(&registration_id).ok().flatten()
    });
    assert_eq!(snapshot.state, ServiceState::Starting);
    assert_eq!(snapshot.session_id.as_deref(), Some(session1.as_str()));
    assert_eq!(harness.factory.launch_count(), 2, "no duplicate launch");

    service.stop(&registration_id).unwrap();
    harness.factory.exit(&session1, 0);
    harness.wait_state(ServiceState::Stopped);
}

#[test]
fn restart_persist_failure_propagates_actual_error_direct() {
    let harness = Harness::new("persist-fail-direct", base_policy());
    let service = harness.service.clone();
    let registration_id = harness.registration_id.clone();
    let first = service
        .start(&registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session0 = first.session_id.unwrap();
    service.stop(&registration_id).unwrap();
    harness.factory.exit(&session0, 0);
    harness.wait_state(ServiceState::Stopped);
    harness
        .env
        .db
        .with_write_txn(|tx| {
            tx.execute_batch(
                "CREATE TRIGGER fail_service_restart_activity
                 BEFORE INSERT ON activities
                 WHEN NEW.kind = 'service_starting'
                 BEGIN SELECT RAISE(ABORT, 'restart activity failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();
    let before_sessions = sessions(&harness.env.db).len();
    let before_chains = chains(&harness.env.db).len();
    let error = service.restart(&registration_id).unwrap_err();
    assert!(
        !error.message.contains("timed out"),
        "persist failure must surface the actual error, got {error:?}"
    );
    assert!(
        error.message.contains("restart activity failure")
            || error.message.contains("failed to persist"),
        "unexpected error {error:?}"
    );
    assert_eq!(harness.factory.launch_count(), 1);
    assert_eq!(sessions(&harness.env.db).len(), before_sessions);
    assert_eq!(chains(&harness.env.db).len(), before_chains);
    let snapshot = harness.snapshot();
    assert_eq!(snapshot.state, ServiceState::Stopped);
    assert!(snapshot.recovery_chain_id.is_none());
}

#[test]
fn delayed_restart_persist_failure_propagates_without_duplicate_start() {
    let harness = Harness::new("persist-fail-delayed", base_policy());
    let service = harness.service.clone();
    let registration_id = harness.registration_id.clone();
    let first = service
        .start(&registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session0 = first.session_id.unwrap();
    harness
        .factory
        .emit_ready(&session0, "http://127.0.0.1:7200");
    harness.wait_state(ServiceState::Ready);
    harness
        .env
        .db
        .with_write_txn(|tx| {
            tx.execute_batch(
                "CREATE TRIGGER fail_service_restart_activity
                 BEFORE INSERT ON activities
                 WHEN NEW.kind = 'service_starting'
                 BEGIN SELECT RAISE(ABORT, 'restart activity failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();
    let (result_rx, handle) = spawn_restart(service.clone(), registration_id.clone());
    wait_until("delayed persist failure stop".into(), || {
        let snapshot = service.snapshot(&registration_id).unwrap().unwrap();
        let reasons = harness.factory.cancel_reasons(&session0);
        if snapshot.state == ServiceState::Stopping && reasons.contains(&CancelReason::Restart)
        {
            Some(())
        } else {
            None
        }
    });
    harness.factory.exit(&session0, 0);
    let error = result_rx
        .recv_timeout(StdDuration::from_secs(2))
        .expect("delayed persist failure result")
        .unwrap_err();
    handle.join().unwrap();
    assert!(
        !error.message.contains("timed out"),
        "delayed persist failure must surface the actual error, got {error:?}"
    );
    assert!(
        error.message.contains("restart activity failure")
            || error.message.contains("failed to persist"),
        "unexpected error {error:?}"
    );
    assert_eq!(harness.factory.launch_count(), 1);
    assert_eq!(sessions(&harness.env.db).len(), 1);
    assert_eq!(chains(&harness.env.db).len(), 1);
    let snapshot = wait_until("delayed persist failure settled".into(), || {
        service.snapshot(&registration_id).ok().flatten()
    });
    assert_eq!(snapshot.state, ServiceState::Stopped);
    assert!(
        harness.notifications().is_empty(),
        "manual restart persistence failure must not notify as a crash"
    );
    assert_eq!(text(&sessions(&harness.env.db)[0], "state"), "stopped");
}

#[test]
fn direct_restart_claimed_long_launch_block_returns_pending_confirmation() {
    let harness = Harness::new_with_wait_budget(
        "pending-direct",
        base_policy(),
        StdDuration::from_millis(250),
    );
    let service = harness.service.clone();
    let registration_id = harness.registration_id.clone();
    let first = service
        .start(&registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session0 = first.session_id.unwrap();
    service.stop(&registration_id).unwrap();
    harness.factory.exit(&session0, 0);
    harness.wait_state(ServiceState::Stopped);

    let (entered_rx, release_tx) = harness.factory.block_next_launch();
    let (result_rx, handle) = spawn_restart(service.clone(), registration_id.clone());
    entered_rx
        .recv_timeout(StdDuration::from_secs(5))
        .expect("actor claimed and reached launch barrier");
    let started = Instant::now();
    let error = result_rx
        .recv_timeout(StdDuration::from_secs(2))
        .expect("bounded pending result")
        .unwrap_err();
    assert_eq!(
        error.code,
        ServiceErrorCode::RestartAcceptedPendingConfirmation,
        "unexpected error: {error:?}"
    );
    assert!(error.message.contains("accepted"), "{error:?}");
    assert!(error.message.contains("pending"), "{error:?}");
    assert!(
        !error.message.contains("timed out"),
        "pending confirmation must not masquerade as a timeout: {error:?}"
    );
    assert!(
        started.elapsed() < StdDuration::from_secs(2),
        "claimed follow-up wait must be bounded; took {:?}",
        started.elapsed()
    );
    handle.join().unwrap();
    assert_eq!(harness.factory.launch_count(), 1);
    let rows_while_blocked = sessions(&harness.env.db);
    assert_eq!(rows_while_blocked.len(), 2);
    let session1 = text(&rows_while_blocked[1], "id");
    assert_eq!(text(&rows_while_blocked[1], "state"), "starting");
    assert!(rows_while_blocked[1]["pid"].is_null());

    release_tx.send(()).unwrap();
    wait_until("late direct start completes".into(), || {
        let rows = sessions(&harness.env.db);
        if harness.factory.launch_count() == 2
            && rows.len() == 2
            && rows[1]["pid"].as_i64().is_some()
        {
            Some(())
        } else {
            None
        }
    });
    let snapshot = wait_until("late direct snapshot".into(), || {
        service
            .snapshot(&registration_id)
            .ok()
            .flatten()
            .filter(|snapshot| snapshot.state == ServiceState::Starting)
    });
    assert_eq!(snapshot.session_id.as_deref(), Some(session1.as_str()));
    assert_eq!(chains(&harness.env.db).len(), 2);
    assert_eq!(harness.factory.launch_count(), 2, "no duplicate launch");
    service.stop(&registration_id).unwrap();
    harness.factory.exit(&session1, 0);
    harness.wait_state(ServiceState::Stopped);
}

#[test]
fn delayed_restart_claimed_long_persist_block_returns_pending_confirmation() {
    let mut policy = base_policy();
    policy.stop_grace_seconds = 300;
    let harness =
        Harness::new_with_wait_budget("pending-delayed", policy, StdDuration::from_millis(500));
    let service = harness.service.clone();
    let registration_id = harness.registration_id.clone();
    let first = service
        .start(&registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session0 = first.session_id.unwrap();
    harness
        .factory
        .emit_ready(&session0, "http://127.0.0.1:7300");
    harness.wait_state(ServiceState::Ready);

    let (persist_entered_tx, persist_entered_rx) = mpsc::channel();
    let (persist_release_tx, persist_release_rx) = mpsc::channel();
    let persist_release_rx = Mutex::new(persist_release_rx);
    service.set_test_persist_hook(Arc::new(move |_request| {
        let _ = persist_entered_tx.send(());
        let _ = persist_release_rx.lock().unwrap().recv();
    }));
    let (result_rx, handle) = spawn_restart(service.clone(), registration_id.clone());
    wait_until("delayed pending restart stopping".into(), || {
        let snapshot = service.snapshot(&registration_id).unwrap().unwrap();
        let reasons = harness.factory.cancel_reasons(&session0);
        if snapshot.state == ServiceState::Stopping && reasons.contains(&CancelReason::Restart)
        {
            Some(())
        } else {
            None
        }
    });
    harness.clock.advance_secs(300);
    persist_entered_rx
        .recv_timeout(StdDuration::from_secs(5))
        .expect("actor claimed delayed restart and blocked in persistence");
    let started = Instant::now();
    let error = result_rx
        .recv_timeout(StdDuration::from_secs(3))
        .expect("bounded pending result")
        .unwrap_err();
    assert_eq!(
        error.code,
        ServiceErrorCode::RestartAcceptedPendingConfirmation,
        "unexpected delayed pending error: {error:?}"
    );
    assert!(!error.message.contains("timed out"), "{error:?}");
    assert!(
        started.elapsed() < StdDuration::from_secs(2),
        "claimed delayed follow-up wait must be bounded; took {:?}",
        started.elapsed()
    );
    handle.join().unwrap();
    assert_eq!(harness.factory.launch_count(), 1);
    assert_eq!(sessions(&harness.env.db).len(), 1);
    assert_eq!(chains(&harness.env.db).len(), 1);

    persist_release_tx.send(()).unwrap();
    wait_until("late delayed start completes".into(), || {
        let rows = sessions(&harness.env.db);
        if harness.factory.launch_count() == 2 && rows.len() == 2 {
            Some(())
        } else {
            None
        }
    });
    let rows = sessions(&harness.env.db);
    assert_eq!(text(&rows[0], "state"), "stopped");
    assert_eq!(text(&rows[1], "state"), "starting");
    assert_eq!(text(&rows[1], "trigger_type"), "restart");
    let session1 = text(&rows[1], "id");
    let snapshot = wait_until("late delayed snapshot".into(), || {
        service
            .snapshot(&registration_id)
            .ok()
            .flatten()
            .filter(|snapshot| snapshot.state == ServiceState::Starting)
    });
    assert_eq!(snapshot.session_id.as_deref(), Some(session1.as_str()));
    assert_eq!(chains(&harness.env.db).len(), 2);
    assert_eq!(harness.factory.launch_count(), 2, "no duplicate launch");
    service.stop(&registration_id).unwrap();
    harness.factory.exit(&session1, 0);
    harness.wait_state(ServiceState::Stopped);
}
