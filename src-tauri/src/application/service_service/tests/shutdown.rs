use super::*;

#[test]
fn shutdown_while_launch_blocked_returns_bounded_and_reclaims_late_process_and_context() {
    let harness = Harness::new_with_wait_budget(
        "shutdown-launch",
        base_policy(),
        StdDuration::from_millis(250),
    );
    let Harness {
        env,
        _pkg,
        registration_id,
        clock: _clock,
        factory,
        notifications,
        service,
    } = harness;
    let first = service
        .start(&registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session0 = first.session_id.unwrap();
    service.stop(&registration_id).unwrap();
    factory.exit(&session0, 0);
    wait_until("pre-shutdown stopped".into(), || {
        let snapshot = service.snapshot(&registration_id).ok().flatten();
        if snapshot.map(|snapshot| snapshot.state) == Some(ServiceState::Stopped) {
            Some(())
        } else {
            None
        }
    });

    let (entered_rx, release_tx) = factory.block_next_launch();
    let (result_rx, done_rx, handle) = spawn_restart_and_drop(service, registration_id.clone());
    entered_rx
        .recv_timeout(StdDuration::from_secs(5))
        .expect("actor blocked in factory launch");
    let error = result_rx
        .recv_timeout(StdDuration::from_secs(2))
        .expect("bounded pending result")
        .unwrap_err();
    assert_eq!(
        error.code,
        ServiceErrorCode::RestartAcceptedPendingConfirmation,
        "unexpected error: {error:?}"
    );
    // The restart thread now drops the last ServiceService; Drop must not
    // wait indefinitely for the actor still blocked in factory.launch.
    let drop_started = Instant::now();
    if done_rx.recv_timeout(StdDuration::from_secs(2)).is_err() {
        let _ = release_tx.send(());
        let _ = handle.join();
        panic!("Drop must be bounded while launch is blocked");
    }
    handle.join().unwrap();
    assert!(
        drop_started.elapsed() < StdDuration::from_secs(2),
        "Drop must be bounded while launch is blocked; took {:?}",
        drop_started.elapsed()
    );
    assert_eq!(factory.launch_count(), 1);
    let rows = sessions(&env.db);
    assert_eq!(rows.len(), 2);
    let session1 = text(&rows[1], "id");
    assert_eq!(text(&rows[1], "state"), "starting");
    let run_dir = env.data_dir.join("runs").join(&session1);
    assert!(
        run_dir.join("context.json").is_file(),
        "context exists while launch barrier is held"
    );

    // Releasing the barrier returns a late process handle; the actor must
    // terminate it, scrub its context and never publish a running session.
    release_tx.send(()).unwrap();
    wait_until("late process reclaimed and context scrubbed".into(), || {
        let rows = sessions(&env.db);
        let last_state = rows.last().map(|row| text(row, "state"));
        let process_reclaimed = factory.launch_count() == 2 && {
            let process = factory.latest();
            let state = process.state.lock().unwrap();
            state.exited && state.forced
        };
        if last_state.as_deref() == Some("stopped") && process_reclaimed && !run_dir.exists() {
            Some(())
        } else {
            None
        }
    });
    assert_eq!(factory.launch_count(), 2);
    assert_eq!(text(&sessions(&env.db)[1], "state"), "stopped");
    assert!(!run_dir.exists(), "late context must be scrubbed");
    assert!(notifications.lock().unwrap().is_empty());
}

#[test]
fn shutdown_while_persist_blocked_returns_bounded_and_cleans_late_session() {
    let harness = Harness::new_with_wait_budget(
        "shutdown-persist",
        base_policy(),
        StdDuration::from_millis(300),
    );
    let Harness {
        env,
        _pkg,
        registration_id,
        clock: _clock,
        factory,
        notifications,
        service,
    } = harness;
    let first = service
        .start(&registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session0 = first.session_id.unwrap();
    service.stop(&registration_id).unwrap();
    factory.exit(&session0, 0);
    wait_until("pre-shutdown persist stopped".into(), || {
        let snapshot = service.snapshot(&registration_id).ok().flatten();
        if snapshot.map(|snapshot| snapshot.state) == Some(ServiceState::Stopped) {
            Some(())
        } else {
            None
        }
    });

    let (persist_entered_tx, persist_entered_rx) = mpsc::channel();
    let (persist_release_tx, persist_release_rx) = mpsc::channel();
    let persist_release_rx = Mutex::new(persist_release_rx);
    service.set_test_persist_hook(Arc::new(move |_request| {
        let _ = persist_entered_tx.send(());
        let _ = persist_release_rx.lock().unwrap().recv();
    }));
    let (result_rx, done_rx, handle) = spawn_restart_and_drop(service, registration_id.clone());
    persist_entered_rx
        .recv_timeout(StdDuration::from_secs(5))
        .expect("actor blocked in persistence");
    let error = result_rx
        .recv_timeout(StdDuration::from_secs(2))
        .expect("bounded pending result")
        .unwrap_err();
    assert_eq!(
        error.code,
        ServiceErrorCode::RestartAcceptedPendingConfirmation,
        "unexpected error: {error:?}"
    );
    let drop_started = Instant::now();
    if done_rx.recv_timeout(StdDuration::from_secs(2)).is_err() {
        let _ = persist_release_tx.send(());
        let _ = handle.join();
        panic!("Drop must be bounded while persistence is blocked");
    }
    handle.join().unwrap();
    assert!(
        drop_started.elapsed() < StdDuration::from_secs(2),
        "Drop must be bounded while persistence is blocked; took {:?}",
        drop_started.elapsed()
    );
    assert_eq!(sessions(&env.db).len(), 1);
    assert_eq!(chains(&env.db).len(), 1);
    assert_eq!(factory.launch_count(), 1);

    persist_release_tx.send(()).unwrap();
    wait_until("late persisted session cleaned".into(), || {
        let rows = sessions(&env.db);
        if rows.len() == 2
            && text(&rows[1], "state") == "stopped"
            && factory.launch_count() == 1
            && chains(&env.db).len() == 2
        {
            Some(())
        } else {
            None
        }
    });
    let rows = sessions(&env.db);
    let session1 = text(&rows[1], "id");
    let run_dir = env.data_dir.join("runs").join(&session1);
    assert_eq!(text(&rows[1], "state"), "stopped");
    assert!(!run_dir.exists(), "no late context may remain");
    assert_eq!(
        factory.launch_count(),
        1,
        "no process may launch after shutdown"
    );
    assert!(notifications.lock().unwrap().is_empty());
}

#[test]
fn shutdown_during_finish_consumes_pending_exit_once_and_cleans_context() {
    // Short relative to the 5 s stop grace, but long enough for actor wake-up
    // under parallel test/compile load so setup commands do not time out.
    let harness = Harness::new_with_wait_budget(
        "shutdown-finish-race",
        base_policy(),
        StdDuration::from_millis(500),
    );
    let Harness {
        env,
        _pkg,
        registration_id,
        clock: _clock,
        factory,
        notifications,
        service,
    } = harness;
    let first = service
        .start(&registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session0 = first.session_id.unwrap();
    factory.emit_ready(&session0, "http://127.0.0.1:7601");
    wait_until_within(
        "ready before finish race".into(),
        StdDuration::from_secs(3),
        || {
            let snapshot = service.snapshot(&registration_id).ok().flatten();
            if snapshot.map(|snapshot| snapshot.state) == Some(ServiceState::Ready) {
                Some(())
            } else {
                None
            }
        },
    );
    let run_dir = env.data_dir.join("runs").join(&session0);
    assert!(run_dir.join("context.json").is_file());
    // Leave a pending restart behind: the short caller budget abandons it
    // while the old session is stopping.
    let restart_error = service.restart(&registration_id).unwrap_err();
    assert!(
        restart_error.message.contains("timed out"),
        "unexpected restart error: {restart_error:?}"
    );
    wait_until_within(
        "old session stopping".into(),
        StdDuration::from_secs(3),
        || {
            let snapshot = service.snapshot(&registration_id).ok().flatten();
            if snapshot.map(|snapshot| snapshot.state) == Some(ServiceState::Stopping) {
                Some(())
            } else {
                None
            }
        },
    );

    let process = factory.process(&session0);
    let (finish_entered_rx, finish_release_tx) = block_process_termination(&process);
    factory.exit(&session0, 0);
    finish_entered_rx
        .recv_timeout(StdDuration::from_secs(5))
        .expect("actor blocked in finish");
    let drop_started = Instant::now();
    drop(service);
    assert!(
        drop_started.elapsed() < StdDuration::from_secs(1),
        "Drop must stay bounded while finish is blocked; took {:?}",
        drop_started.elapsed()
    );
    finish_release_tx.send(()).unwrap();

    wait_until_within(
        "shutdown finish cleanup".into(),
        StdDuration::from_secs(3),
        || {
            let rows = sessions(&env.db);
            let last = rows.last()?;
            let kinds = activity_kinds(&env.db);
            let stopped_count = kinds
                .iter()
                .filter(|kind| *kind == "service_stopped")
                .count();
            if text(last, "state") == "stopped"
                && last["exit_code"].as_i64() == Some(0)
                && stopped_count == 1
                && !run_dir.exists()
            {
                Some(())
            } else {
                None
            }
        },
    );
    let rows = sessions(&env.db);
    assert_eq!(rows.len(), 1);
    assert_eq!(text(&rows[0], "state"), "stopped");
    assert_eq!(rows[0]["exit_code"].as_i64(), Some(0));
    assert!(!run_dir.exists(), "context must be scrubbed");
    assert_eq!(chains(&env.db).len(), 1);
    assert_eq!(factory.launch_count(), 1, "no new chain may start");
    let kinds = activity_kinds(&env.db);
    assert_eq!(
        kinds
            .iter()
            .filter(|kind| *kind == "service_stopped")
            .count(),
        1,
        "pending exit must be projected exactly once: {kinds:?}"
    );
    for forbidden in [
        "service_crashed",
        "service_start_failed",
        "service_restarting",
        "service_restart_scheduled",
    ] {
        assert!(
            !kinds.iter().any(|kind| kind == forbidden),
            "shutdown must not project {forbidden}: {kinds:?}"
        );
    }
    let stopped_activity = activities(&env.db)
        .into_iter()
        .find(|row| text(row, "kind") == "service_stopped")
        .unwrap();
    let payload: Value =
        serde_json::from_str(stopped_activity["payload_json"].as_str().unwrap()).unwrap();
    assert_eq!(payload["exitCode"].as_i64(), Some(0));
    assert!(notifications.lock().unwrap().is_empty());
    assert_eq!(
        factory.cancel_reasons(&session0),
        vec![CancelReason::Restart]
    );
}

#[test]
fn shutdown_during_force_terminate_consumes_pending_exit_and_cleans_context() {
    let mut policy = base_policy();
    policy.stop_grace_seconds = 300;
    // Short relative to the 300 s stop grace (bounded Drop stays <1 s), but
    // long enough for actor wake-up under parallel test/compile load.
    let harness = Harness::new_with_wait_budget(
        "shutdown-force-race",
        policy,
        StdDuration::from_millis(500),
    );
    let Harness {
        env,
        _pkg,
        registration_id,
        clock,
        factory,
        notifications,
        service,
    } = harness;
    let first = service
        .start(&registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session0 = first.session_id.unwrap();
    factory.emit_ready(&session0, "http://127.0.0.1:7701");
    wait_until_within(
        "ready before force race".into(),
        StdDuration::from_secs(3),
        || {
            let snapshot = service.snapshot(&registration_id).ok().flatten();
            if snapshot.map(|snapshot| snapshot.state) == Some(ServiceState::Ready) {
                Some(())
            } else {
                None
            }
        },
    );
    let run_dir = env.data_dir.join("runs").join(&session0);
    assert!(run_dir.join("context.json").is_file());

    let process = factory.process(&session0);
    let (force_entered_rx, force_release_tx) = block_process_termination(&process);
    let stopping = service.stop(&registration_id).unwrap();
    assert_eq!(stopping.state, ServiceState::Stopping);
    clock.advance_secs(300);
    force_entered_rx
        .recv_timeout(StdDuration::from_secs(5))
        .expect("actor blocked in force_terminate");
    let drop_started = Instant::now();
    drop(service);
    assert!(
        drop_started.elapsed() < StdDuration::from_secs(1),
        "Drop must stay bounded while force_terminate is blocked; took {:?}",
        drop_started.elapsed()
    );
    force_release_tx.send(()).unwrap();

    let expected_code = JOB_TERMINATED_EXIT_CODE as i64;
    wait_until_within(
        "shutdown force cleanup".into(),
        StdDuration::from_secs(3),
        || {
            let rows = sessions(&env.db);
            let last = rows.last()?;
            let kinds = activity_kinds(&env.db);
            let stopped_count = kinds
                .iter()
                .filter(|kind| *kind == "service_stopped")
                .count();
            if text(last, "state") == "stopped"
                && last["exit_code"].as_i64() == Some(expected_code)
                && stopped_count == 1
                && !run_dir.exists()
            {
                Some(())
            } else {
                None
            }
        },
    );
    let rows = sessions(&env.db);
    assert_eq!(rows.len(), 1);
    assert_eq!(text(&rows[0], "state"), "stopped");
    assert_eq!(rows[0]["exit_code"].as_i64(), Some(expected_code));
    assert!(!run_dir.exists(), "context must be scrubbed");
    assert_eq!(chains(&env.db).len(), 1);
    assert_eq!(factory.launch_count(), 1, "no new chain may start");
    let kinds = activity_kinds(&env.db);
    assert_eq!(
        kinds
            .iter()
            .filter(|kind| *kind == "service_stopped")
            .count(),
        1,
        "forced exit must be projected exactly once: {kinds:?}"
    );
    assert!(!kinds.iter().any(|kind| kind == "service_crashed"));
    assert!(!kinds.iter().any(|kind| kind == "service_start_failed"));
    assert!(!kinds.iter().any(|kind| kind == "service_restarting"));
    let stopped_activity = activities(&env.db)
        .into_iter()
        .find(|row| text(row, "kind") == "service_stopped")
        .unwrap();
    let payload: Value =
        serde_json::from_str(stopped_activity["payload_json"].as_str().unwrap()).unwrap();
    assert_eq!(payload["exitCode"].as_i64(), Some(expected_code));
    assert!(notifications.lock().unwrap().is_empty());
    assert_eq!(factory.cancel_reasons(&session0), vec![CancelReason::User]);
}
