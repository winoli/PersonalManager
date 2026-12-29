use super::*;

#[test]
fn real_process_marker_failure_is_force_terminated_within_budget_and_cleans_context() {
    let _lock = lock_process_tests();
    let mut policy = base_policy();
    policy.stop_grace_seconds = 1;
    policy.ready_timeout_seconds = 5;
    let harness = RealFixtureHarness::new("real-marker-fail", "ignore_cancel", policy);
    let started = harness
        .service
        .start_manual(&harness.registration_id)
        .unwrap();
    let session_id = started.session_id.clone().unwrap();
    let ready = harness.wait_state(ServiceState::Ready);
    let pid = ready.pid.expect("fixture pid");
    assert!(process_alive(pid), "real fixture should be running");
    let run_dir = harness.env.data_dir.join("runs").join(&session_id);
    let context_path = run_dir.join("context.json");
    assert!(context_path.is_file(), "context.json exists while running");
    let cancel_file = run_dir.join("cancel.requested");
    let mut unrelated = spawn_inert_fixture();
    std::thread::sleep(StdDuration::from_millis(80));
    assert!(
        unrelated.try_wait().unwrap().is_none(),
        "unrelated fixture should start outside the service job"
    );

    // Simulate a cancel-marker creation failure: the marker path already
    // exists after spawn, so writing the cooperative marker must fail.
    fs::write(&cancel_file, b"external-marker-blocker").unwrap();

    let started_at = Instant::now();
    let stopping = harness.service.stop(&harness.registration_id).unwrap();
    assert_eq!(stopping.state, ServiceState::Stopping);
    let stopped = harness.wait_state(ServiceState::Stopped);
    let elapsed = started_at.elapsed();
    assert!(
        elapsed < StdDuration::from_secs(5),
        "forced stop must be bounded even when the fixture ignores cancel and would self-exit at 7 s; took {elapsed:?}"
    );
    assert_eq!(stopped.state, ServiceState::Stopped);
    let rows = sessions(&harness.env.db);
    let session = rows.last().unwrap();
    assert_eq!(text(session, "state"), "stopped");
    assert_eq!(
        session["exit_code"].as_i64(),
        Some(JOB_TERMINATED_EXIT_CODE as i64),
        "owned Job termination code must be recorded"
    );
    assert!(
        !run_dir.exists(),
        "context and run directory must be scrubbed"
    );
    assert!(
        !process_alive(pid),
        "service fixture process must be terminated"
    );
    assert!(
        unrelated.try_wait().unwrap().is_none(),
        "terminating the owned job must not kill unrelated processes"
    );
    let _ = unrelated.kill();
    let _ = unrelated.wait();

    let log_file = harness
        .env
        .data_dir
        .join("logs")
        .join("services")
        .join(&session_id)
        .join("run.log");
    let log_text = fs::read_to_string(&log_file).unwrap_or_default();
    assert!(
        log_text.contains("service.ready"),
        "pipes must be drained and log flushed after forced termination: {log_text:?}"
    );
    assert!(
        harness.notifications.lock().unwrap().is_empty(),
        "manual stop never notifies"
    );
}

#[test]
fn real_process_ignoring_cancel_is_force_terminated_within_budget_and_cleans_context() {
    let _lock = lock_process_tests();
    let mut policy = base_policy();
    policy.stop_grace_seconds = 1;
    policy.ready_timeout_seconds = 5;
    let harness = RealFixtureHarness::new("real-ignore-cancel", "ignore_cancel", policy);
    let started = harness
        .service
        .start_manual(&harness.registration_id)
        .unwrap();
    let session_id = started.session_id.clone().unwrap();
    let ready = harness.wait_state(ServiceState::Ready);
    let pid = ready.pid.expect("fixture pid");
    assert!(process_alive(pid));
    let run_dir = harness.env.data_dir.join("runs").join(&session_id);
    let cancel_file = run_dir.join("cancel.requested");

    let started_at = Instant::now();
    let stopping = harness.service.stop(&harness.registration_id).unwrap();
    assert_eq!(stopping.state, ServiceState::Stopping);
    let marker = fs::read_to_string(&cancel_file).expect("cancel marker written");
    assert!(
        marker.contains("\"reason\":\"user\""),
        "cooperative marker should be created when possible: {marker}"
    );
    let stopped = harness.wait_state(ServiceState::Stopped);
    let elapsed = started_at.elapsed();
    assert!(
        elapsed < StdDuration::from_secs(5),
        "forced stop must be bounded despite the 7 s fixture self-exit cap; took {elapsed:?}"
    );
    assert_eq!(stopped.state, ServiceState::Stopped);
    let rows = sessions(&harness.env.db);
    let session = rows.last().unwrap();
    assert_eq!(text(session, "state"), "stopped");
    assert_eq!(
        session["exit_code"].as_i64(),
        Some(JOB_TERMINATED_EXIT_CODE as i64)
    );
    assert!(
        !run_dir.exists(),
        "context and run directory must be scrubbed"
    );
    assert!(!process_alive(pid), "uncooperative fixture must be dead");
    let log_file = harness
        .env
        .data_dir
        .join("logs")
        .join("services")
        .join(&session_id)
        .join("run.log");
    let log_text = fs::read_to_string(&log_file).unwrap_or_default();
    assert!(log_text.contains("service.ready"));
}

#[test]
fn dropping_running_service_terminates_process_and_cleans_context_without_hanging() {
    let _lock = lock_process_tests();
    let mut policy = base_policy();
    policy.stop_grace_seconds = 300;
    policy.ready_timeout_seconds = 5;
    let harness = RealFixtureHarness::new("real-drop", "ignore_cancel", policy);
    let started = harness
        .service
        .start_manual(&harness.registration_id)
        .unwrap();
    let session_id = started.session_id.clone().unwrap();
    let ready = harness.wait_state(ServiceState::Ready);
    let pid = ready.pid.expect("fixture pid");
    assert!(process_alive(pid));
    let run_dir = harness.env.data_dir.join("runs").join(&session_id);
    assert!(run_dir.join("context.json").is_file());

    let RealFixtureHarness {
        env: _env,
        _pkg,
        registration_id: _registration_id,
        service,
        notifications: _notifications,
    } = harness;
    let started_at = Instant::now();
    drop(service);
    let elapsed = started_at.elapsed();
    assert!(
        elapsed < StdDuration::from_secs(3),
        "dropping a running service actor must not hang; took {elapsed:?}"
    );
    let deadline = Instant::now() + StdDuration::from_secs(2);
    while process_alive(pid) {
        assert!(
            Instant::now() < deadline,
            "dropping the service must terminate its process"
        );
        std::thread::sleep(StdDuration::from_millis(10));
    }
    assert!(
        !run_dir.exists(),
        "shutdown must scrub the service context and run directory"
    );
}
