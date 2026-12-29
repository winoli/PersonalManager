use super::*;

// -- Parallelism / retries / lifecycle ----------------------------------

#[test]
fn parallel_limit_counts_waiting_retry_and_skips_when_full() {
    let env = TempEnv::new("parallel");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![
        Step::Block,
        Step::Block,
        started_success(),
    ]));
    let (_pkg, reg) = register_task(&env, "parallel", parallel_policy(1, 1, 5));
    let service = env.service(components(clock.clone(), authorizer, executor.clone()));

    let first = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    let first_exec = first.execution_id.clone().unwrap();
    executor.wait_entered(1);

    let second = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    assert_eq!(second.outcome, RequestOutcome::Skipped);
    assert_eq!(
        service
            .get_request(&second.request_id)
            .unwrap()
            .unwrap()
            .reason,
        Some(RequestReason::ParallelLimit)
    );

    executor.release(&first_exec, 1, ExecutorOutcome::Exited { exit_code: 2 });
    let waiting = wait_for_execution(&service, &first_exec, |s| {
        s.status == ExecutionState::WaitingRetry
    });
    assert_eq!(waiting.attempt, 1);
    assert_eq!(
        waiting.next_retry_at.as_deref(),
        Some(ts(t0() + Duration::seconds(5)).as_str())
    );
    let attempts = env
        .db
        .read_json(
            "SELECT state, failure_reason, exit_code FROM attempts ORDER BY attempt_no",
            &[],
        )
        .unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0]["state"].as_str(), Some("failed"));
    assert_eq!(
        attempts[0]["failure_reason"].as_str(),
        Some("non_zero_exit")
    );
    assert_eq!(attempts[0]["exit_code"].as_i64(), Some(2));

    // waiting_retry still occupies concurrency: new trigger is skipped.
    let third = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    assert_eq!(third.outcome, RequestOutcome::Skipped);
    assert_eq!(
        service
            .get_request(&third.request_id)
            .unwrap()
            .unwrap()
            .reason,
        Some(RequestReason::ParallelLimit)
    );
    assert!(service.has_frozen_input(&first_exec));

    // Not due yet: no retry attempt.
    clock.advance_secs(4);
    assert_eq!(service.process_due_retries().unwrap(), 0);
    assert_eq!(count(&env.db, "attempts"), 1);

    clock.advance_secs(1);
    assert_eq!(service.process_due_retries().unwrap(), 1);
    assert_eq!(service.process_due_retries().unwrap(), 0);
    executor.wait_entered(2);
    let retrying = wait_for_execution(&service, &first_exec, |s| {
        s.status == ExecutionState::Running && s.attempt == 2
    });
    assert_eq!(retrying.next_retry_at, None);

    let fourth = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    assert_eq!(fourth.outcome, RequestOutcome::Skipped);
    assert_eq!(count(&env.db, "attempts"), 2);
    assert_eq!(count(&env.db, "executions"), 1);

    executor.release(&first_exec, 2, ExecutorOutcome::Exited { exit_code: 0 });
    wait_for_execution(&service, &first_exec, |s| {
        s.status == ExecutionState::Succeeded
    });
    assert!(!service.has_frozen_input(&first_exec));
    assert_eq!(count(&env.db, "attempts"), 2);
    let attempts = env
        .db
        .read_json(
            "SELECT attempt_no, state FROM attempts ORDER BY attempt_no",
            &[],
        )
        .unwrap();
    assert_eq!(attempts[0]["state"].as_str(), Some("failed"));
    assert_eq!(attempts[1]["state"].as_str(), Some("succeeded"));

    let fifth = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    assert_eq!(fifth.outcome, RequestOutcome::Started);
    let fifth_exec = fifth.execution_id.clone().unwrap();
    wait_for_execution(&service, &fifth_exec, |s| {
        s.status == ExecutionState::Succeeded
    });
    assert!(activity_kinds(&env.db)
        .iter()
        .any(|k| k == "request_skipped"));
    assert!(activity_kinds(&env.db)
        .iter()
        .any(|k| k == "execution_waiting_retry"));
}

#[test]
fn retry_on_nonzero_and_timeout_uses_frozen_inputs_then_succeeds() {
    let env = TempEnv::new("retry");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![
        Step::Immediate(ExecutorOutcome::Exited { exit_code: 2 }),
        Step::Immediate(ExecutorOutcome::TimedOut),
        started_success(),
    ]));
    let (_pkg, reg) = register_task(&env, "retry", policy(OverlapPolicy::Skip, 2, 5));
    let service = env.service(components(clock.clone(), authorizer, executor.clone()));

    let receipt = service
        .submit(
            SubmitRequest::new(&reg, Principal::user("alice"))
                .with_input("name", json!("frozen-name")),
        )
        .unwrap();
    let exec_id = receipt.execution_id.clone().unwrap();
    let first_wait = wait_for_execution(&service, &exec_id, |s| {
        s.status == ExecutionState::WaitingRetry && s.attempt == 1
    });
    assert_eq!(
        first_wait.next_retry_at.as_deref(),
        Some(ts(t0() + Duration::seconds(5)).as_str())
    );
    assert!(service.has_frozen_input(&exec_id));

    // Simulate the manifest snapshot's default changing: retries must use
    // the frozen snapshot, never re-read defaults.
    let stored_manifest: String = {
        let rows = env
            .db
            .read_json(
                "SELECT manifest_json FROM registered_scripts WHERE id = ?1",
                &[&reg],
            )
            .unwrap();
        rows[0]["manifest_json"].as_str().unwrap().to_string()
    };
    let mut mutated: Value = serde_json::from_str(&stored_manifest).unwrap();
    mutated["inputs"][0]["default"] = json!("changed-default");
    env.db
        .with_write_txn(|tx| {
            tx.execute(
                "UPDATE registered_scripts SET manifest_json = ?1 WHERE id = ?2",
                params![mutated.to_string(), reg],
            )?;
            Ok(())
        })
        .unwrap();

    clock.advance_secs(5);
    assert_eq!(service.process_due_retries().unwrap(), 1);
    let second_wait = wait_for_execution(&service, &exec_id, |s| {
        s.status == ExecutionState::WaitingRetry && s.attempt == 2
    });
    assert_eq!(second_wait.failure_reason(), Some(FailureReason::TimedOut));
    assert_eq!(
        second_wait.next_retry_at.as_deref(),
        Some(ts(t0() + Duration::seconds(10)).as_str())
    );
    let attempts = env
        .db
        .read_json(
            "SELECT attempt_no, state, failure_reason FROM attempts ORDER BY attempt_no",
            &[],
        )
        .unwrap();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0]["state"].as_str(), Some("failed"));
    assert_eq!(
        attempts[0]["failure_reason"].as_str(),
        Some("non_zero_exit")
    );
    assert_eq!(attempts[1]["state"].as_str(), Some("timed_out"));
    assert_eq!(attempts[1]["failure_reason"].as_str(), Some("timed_out"));

    let jobs = executor.jobs();
    assert_eq!(jobs.len(), 2);
    assert!(jobs[0].context_json.contains("frozen-name"));
    assert!(jobs[1].context_json.contains("frozen-name"));
    assert!(!jobs[1].context_json.contains("changed-default"));
    assert_eq!(jobs[0].execution_id, jobs[1].execution_id);
    assert_eq!(jobs[0].request_id, jobs[1].request_id);
    assert_ne!(jobs[0].run_id, jobs[1].run_id);
    assert_eq!(jobs[1].attempt_no, 2);

    clock.advance_secs(5);
    assert_eq!(service.process_due_retries().unwrap(), 1);
    let final_snap = wait_for_execution(&service, &exec_id, |s| {
        s.status == ExecutionState::Succeeded
    });
    assert_eq!(final_snap.attempt, 3);
    assert_eq!(final_snap.exit_code, Some(0));
    assert_eq!(final_snap.failure_reason(), None);
    assert!(!service.has_frozen_input(&exec_id));
    assert_eq!(service.frozen_input_count(), 0);
    let attempts = env
        .db
        .read_json(
            "SELECT attempt_no, state FROM attempts ORDER BY attempt_no",
            &[],
        )
        .unwrap();
    let states: Vec<&str> = attempts
        .iter()
        .map(|row| row["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, vec!["failed", "timed_out", "succeeded"]);
    assert_eq!(count(&env.db, "executions"), 1);
    assert_eq!(count(&env.db, "task_requests"), 1);
    assert_eq!(executor.calls(), 3);
}

#[test]
fn retries_exhausted_finalize_failed_timed_out_and_spawn_failure_retries() {
    let env = TempEnv::new("exhaust");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![
        Step::Immediate(ExecutorOutcome::Exited { exit_code: 2 }),
        Step::Immediate(ExecutorOutcome::Exited { exit_code: 3 }),
        Step::Immediate(ExecutorOutcome::TimedOut),
        Step::Immediate(ExecutorOutcome::SpawnFailed {
            message: "spawn boom".into(),
        }),
        started_success(),
    ]));
    let (_pkg_a, reg_a) = register_task(&env, "exhaust-a", policy(OverlapPolicy::Skip, 1, 1));
    let (_pkg_b, reg_b) = register_task(&env, "exhaust-b", policy(OverlapPolicy::Skip, 0, 1));
    let (_pkg_c, reg_c) = register_task(&env, "exhaust-c", policy(OverlapPolicy::Skip, 1, 2));
    let service = env.service(components(clock.clone(), authorizer, executor.clone()));

    // Non-zero exit, one retry allowed, second failure finalizes Failed.
    let a = service
        .submit(SubmitRequest::new(&reg_a, Principal::user("alice")))
        .unwrap();
    let a_exec = a.execution_id.clone().unwrap();
    wait_for_execution(&service, &a_exec, |s| {
        s.status == ExecutionState::WaitingRetry
    });
    clock.advance_secs(1);
    assert_eq!(service.process_due_retries().unwrap(), 1);
    let a_final = wait_for_execution(&service, &a_exec, |s| s.status.is_terminal());
    assert_eq!(a_final.status, ExecutionState::Failed);
    assert_eq!(a_final.failure_reason(), Some(FailureReason::NonZeroExit));
    assert_eq!(a_final.exit_code, Some(3));
    assert_eq!(a_final.attempt, 2);
    assert!(!service.has_frozen_input(&a_exec));

    // Timeout with no retries finalizes timed_out.
    let b = service
        .submit(SubmitRequest::new(&reg_b, Principal::user("alice")))
        .unwrap();
    let b_exec = b.execution_id.clone().unwrap();
    let b_final = wait_for_execution(&service, &b_exec, |s| s.status.is_terminal());
    assert_eq!(b_final.status, ExecutionState::TimedOut);
    assert_eq!(b_final.failure_reason(), Some(FailureReason::TimedOut));
    assert_eq!(b_final.exit_code, None);
    assert_eq!(count(&env.db, "attempts"), 3);

    // Spawn failure is retryable (doc/01 §6.2).
    let c = service
        .submit(SubmitRequest::new(&reg_c, Principal::user("alice")))
        .unwrap();
    let c_exec = c.execution_id.clone().unwrap();
    let c_wait = wait_for_execution(&service, &c_exec, |s| {
        s.status == ExecutionState::WaitingRetry
    });
    assert_eq!(c_wait.failure_reason(), Some(FailureReason::SpawnFailed));
    assert_eq!(c_wait.exit_code, None);
    clock.advance_secs(2);
    assert_eq!(service.process_due_retries().unwrap(), 1);
    let c_final = wait_for_execution(&service, &c_exec, |s| s.status.is_terminal());
    assert_eq!(c_final.status, ExecutionState::Succeeded);
    assert_eq!(c_final.attempt, 2);
    let c_attempts = env
        .db
        .read_json(
            "SELECT attempt_no, state, failure_reason FROM attempts
                 WHERE execution_id = ?1 ORDER BY attempt_no",
            &[&c_exec],
        )
        .unwrap();
    assert_eq!(c_attempts.len(), 2);
    assert_eq!(c_attempts[0]["state"].as_str(), Some("failed"));
    assert_eq!(
        c_attempts[0]["failure_reason"].as_str(),
        Some("spawn_failed")
    );
    assert_eq!(c_attempts[1]["state"].as_str(), Some("succeeded"));
}

#[test]
fn stop_execution_cancels_waiting_retry_and_prevents_new_attempt() {
    let env = TempEnv::new("stop-wait");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![Step::Immediate(
        ExecutorOutcome::Exited { exit_code: 2 },
    )]));
    let (_pkg, reg) = register_task(&env, "stop-wait", policy(OverlapPolicy::Skip, 3, 5));
    let service = env.service(components(clock.clone(), authorizer, executor.clone()));

    let receipt = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    let exec_id = receipt.execution_id.clone().unwrap();
    wait_for_execution(&service, &exec_id, |s| {
        s.status == ExecutionState::WaitingRetry
    });
    assert!(service.has_frozen_input(&exec_id));
    assert_eq!(service.process_due_retries().unwrap(), 0);

    let snap = service.stop_execution(&exec_id).unwrap();
    assert_eq!(snap.status, ExecutionState::Cancelled);
    assert_eq!(snap.failure_reason(), Some(FailureReason::UserCancelled));
    assert_eq!(snap.next_retry_at, None);
    assert!(snap.finished_at.is_some());
    assert!(!service.has_frozen_input(&exec_id));

    clock.advance_secs(3600);
    assert_eq!(service.process_due_retries().unwrap(), 0);
    assert_eq!(count(&env.db, "attempts"), 1);
    assert_eq!(executor.calls(), 1);
    let err = service.stop_execution(&exec_id).unwrap_err();
    assert_eq!(err.code, TaskErrorCode::Conflict);
    let final_view = service.get_request(&receipt.request_id).unwrap().unwrap();
    assert_eq!(final_view.status, RequestStatus::Started);
}

#[test]
fn stop_running_execution_cancels_attempt_and_dequeues_next_request() {
    let env = TempEnv::new("stop-run");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block, Step::Block]));
    let (_pkg, reg) = register_task(&env, "stop-run", policy(OverlapPolicy::QueueOne, 2, 5));
    let service = env.service(components(clock.clone(), authorizer, executor.clone()));

    let first = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    let first_exec = first.execution_id.clone().unwrap();
    executor.wait_entered(1);
    let queued = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    assert_eq!(queued.outcome, RequestOutcome::Queued);

    let stopping = service.stop_execution(&first_exec).unwrap();
    assert_eq!(stopping.status, ExecutionState::Stopping);
    let first_final = wait_for_execution(&service, &first_exec, |s| s.status.is_terminal());
    assert_eq!(first_final.status, ExecutionState::Cancelled);
    assert_eq!(
        first_final.failure_reason(),
        Some(FailureReason::UserCancelled)
    );
    assert_eq!(first_final.attempt, 1);

    let started = wait_for_request(&service, &queued.request_id, |v| {
        v.status == RequestStatus::Started && v.execution_id.is_some()
    });
    let second_exec = started.execution_id.clone().unwrap();
    executor.wait_entered(2);
    assert!(!service.has_frozen_input(&first_exec));
    assert!(service.has_frozen_input(&second_exec));
    wait_for_execution(&service, &second_exec, |s| {
        s.status == ExecutionState::Running && s.attempt == 1
    });

    // A stop signal is never retried.
    clock.advance_secs(60);
    assert_eq!(service.process_due_retries().unwrap(), 0);
    assert_eq!(count(&env.db, "attempts"), 2);
    let first_attempts = env
        .db
        .read_json(
            "SELECT state, failure_reason FROM attempts WHERE execution_id = ?1",
            &[&first_exec],
        )
        .unwrap();
    assert_eq!(first_attempts.len(), 1);
    assert_eq!(first_attempts[0]["state"].as_str(), Some("cancelled"));
    assert_eq!(
        first_attempts[0]["failure_reason"].as_str(),
        Some("user_cancelled")
    );

    executor.release(&second_exec, 1, ExecutorOutcome::Exited { exit_code: 0 });
    wait_for_execution(&service, &second_exec, |s| {
        s.status == ExecutionState::Succeeded
    });
    assert!(!service.has_frozen_input(&second_exec));
    assert_eq!(service.frozen_input_count(), 0);
}

#[test]
fn process_wait_never_holds_a_transaction_or_target_lock_and_retry_is_not_duplicated() {
    let env = TempEnv::new("no-txn");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![
        Step::Block,
        Step::Block,
        started_success(),
    ]));
    let (_pkg, reg) = register_task(&env, "no-txn", policy(OverlapPolicy::QueueOne, 1, 5));
    let service = env.service(components(clock.clone(), authorizer, executor.clone()));

    let receipt = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    let exec_id = receipt.execution_id.clone().unwrap();
    executor.wait_entered(1);

    // While the attempt is blocked in the executor, an independent
    // SQLite connection can still commit a write transaction (no open
    // transaction / no busy lock held by the service across process wait).
    let other = Database::open_file(&env.db_path).unwrap();
    let started_at = Instant::now();
    other
        .with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO settings (key, value_json) VALUES ('probe', '1')",
                [],
            )?;
            Ok(())
        })
        .unwrap();
    assert!(started_at.elapsed() < TestDuration::from_secs(2));

    // Admission for the same target is not blocked on the running process
    // (queue_one accepts a queued request immediately).
    let queued = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    assert_eq!(queued.outcome, RequestOutcome::Queued);
    // process_due_retries is a no-op for an actively running execution.
    assert_eq!(service.process_due_retries().unwrap(), 0);
    assert_eq!(count(&env.db, "attempts"), 1);

    executor.release(&exec_id, 1, ExecutorOutcome::Exited { exit_code: 2 });
    wait_for_execution(&service, &exec_id, |s| {
        s.status == ExecutionState::WaitingRetry && s.attempt == 1
    });

    // Even if process_due_retries is called twice after the due instant,
    // only one retry attempt is created.
    clock.advance_secs(5);
    let first = service.process_due_retries().unwrap();
    let second = service.process_due_retries().unwrap();
    assert_eq!(first, 1);
    assert_eq!(second, 0);
    executor.wait_entered(2);
    wait_for_execution(&service, &exec_id, |s| {
        s.status == ExecutionState::Running && s.attempt == 2
    });
    assert_eq!(count(&env.db, "attempts"), 2);
    // Retry began, then the queued request dequeues only after the retry
    // execution reaches a terminal state (waiting_retry occupies the slot).
    let still_queued = service.get_request(&queued.request_id).unwrap().unwrap();
    assert_eq!(still_queued.status, RequestStatus::Queued);
    assert_eq!(count(&env.db, "executions"), 1);

    executor.release(&exec_id, 2, ExecutorOutcome::Exited { exit_code: 0 });
    wait_for_execution(&service, &exec_id, |s| {
        s.status == ExecutionState::Succeeded
    });
    let dequeued = wait_for_request(&service, &queued.request_id, |v| {
        v.status == RequestStatus::Started && v.execution_id.is_some()
    });
    let queued_exec = dequeued.execution_id.clone().unwrap();
    wait_for_execution(&service, &queued_exec, |s| {
        s.status == ExecutionState::Succeeded
    });
    assert_eq!(count(&env.db, "executions"), 2);
    assert_eq!(count(&env.db, "attempts"), 3);
}

#[test]
fn stop_all_cancels_queued_request_then_stops_active_executions() {
    let env = TempEnv::new("stop-all");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block]));
    let (_pkg, reg) = register_task(&env, "stop-all", policy(OverlapPolicy::QueueOne, 0, 30));
    let service = env.service(components(clock, authorizer, executor.clone()));

    let first = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    let first_exec = first.execution_id.clone().unwrap();
    executor.wait_entered(1);
    let queued = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    assert_eq!(queued.outcome, RequestOutcome::Queued);

    let stopped = service.stop_all_for_registration(&reg).unwrap();
    assert_eq!(stopped.len(), 1);
    assert!(matches!(
        stopped[0].status,
        ExecutionState::Stopping | ExecutionState::Cancelled
    ));
    let queued_view = service.get_request(&queued.request_id).unwrap().unwrap();
    assert_eq!(queued_view.status, RequestStatus::Cancelled);
    assert_eq!(queued_view.reason, Some(RequestReason::User));
    assert!(!service.has_frozen_input(&queued.request_id));

    let final_snap = wait_for_execution(&service, &first_exec, |s| s.status.is_terminal());
    assert_eq!(final_snap.status, ExecutionState::Cancelled);
    // The cancelled queue slot was never dequeued.
    assert_eq!(count(&env.db, "executions"), 1);
    assert_eq!(count(&env.db, "attempts"), 1);
    assert_eq!(service.frozen_input_count(), 0);
    assert!(service.stop_all().unwrap().is_empty());
}

// -- Quality-review fix: bounded ProcessExecutor cancel failure ----------

#[test]
fn process_executor_cancel_marker_failure_is_bounded_and_releases_job() {
    use crate::runtime::process_supervisor::test_support;

    let _process_guard = test_support::lock_process_tests();
    let root = test_support::TempRoot::new("task-executor-cancel-fail");
    let pkg_dir = root.path().join("pkg");
    let run_dir = root.path().join("run");
    fs::create_dir_all(&pkg_dir).unwrap();
    fs::create_dir_all(&run_dir).unwrap();
    let context_file = run_dir.join("context.json");
    let cancel_file = run_dir.join("cancel.requested");
    let log_file = run_dir.join("run.log");
    let ready_file = root.path().join("ready");
    let pid_file = root.path().join("pid");

    let exe = test_support::current_exe_plain();
    let resolved = resolve_executable(
        &pkg_dir,
        &exe.to_string_lossy(),
        &WindowsPathEnv::from_current_process(),
    )
    .expect("resolve test fixture executable");
    let manifest_json = json!({
        "manifestVersion": 1,
        "protocolVersion": "1.0",
        "id": "pm.test.executor-fixture",
        "name": "Executor Fixture",
        "version": "1.0.0",
        "kind": "task",
        "entry": { "executable": "./run.exe", "args": [], "workingDirectory": "." }
    });
    let manifest = parse_manifest_bytes(manifest_json.to_string().as_bytes()).unwrap();
    let negotiated = manifest.negotiate(&HostSupport::v1_3_default()).unwrap();

    let mut environment = BTreeMap::new();
    environment.insert("PM_PROTOCOL_VERSION".into(), "1.0".into());
    environment.insert(
        "PM_CONTEXT_FILE".into(),
        context_file.to_string_lossy().into_owned(),
    );
    environment.insert(
        "PM_PACKAGE_DIR".into(),
        pkg_dir.to_string_lossy().into_owned(),
    );
    environment.insert("PM_RUN_DIR".into(), run_dir.to_string_lossy().into_owned());
    environment.insert(
        "PM_CANCEL_FILE".into(),
        cancel_file.to_string_lossy().into_owned(),
    );
    environment.insert("PM_RUN_ID".into(), Uuid::new_v4().to_string());
    environment.insert("PM_FIXTURE_MODE".into(), "linger".into());
    environment.insert(
        "PM_FIXTURE_READY_FILE".into(),
        ready_file.to_string_lossy().into_owned(),
    );
    environment.insert(
        "PM_FIXTURE_PID_FILE".into(),
        pid_file.to_string_lossy().into_owned(),
    );
    environment.insert("PM_FIXTURE_LINGER_MS".into(), "4000".into());

    let context_handle = RunContextFile::create(&context_file, b"{}").unwrap();
    let job = AttemptJob {
        execution_id: Uuid::new_v4().to_string(),
        request_id: Uuid::new_v4().to_string(),
        registration_id: Uuid::new_v4().to_string(),
        task_id: Uuid::new_v4().to_string(),
        attempt_no: 1,
        run_id: Uuid::new_v4().to_string(),
        manifest,
        negotiated,
        resolved_executable: resolved,
        args: test_support::fixture_args(),
        working_dir: root.path().to_path_buf(),
        package_dir: pkg_dir,
        run_dir,
        context_file,
        cancel_file: cancel_file.clone(),
        log_file,
        environment,
        context_json: "{}".into(),
        frozen_inputs: Map::new(),
        trigger_type: TriggerType::Manual,
        timeout_seconds: None,
        stop_grace_seconds: 5,
        context: context_handle,
    };
    let control = Arc::new(RunControl::default());
    let control_thread = control.clone();
    let started = Arc::new(AtomicBool::new(false));
    let started_thread = started.clone();
    let (result_tx, result_rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let on_started = move || {
            started_thread.store(true, Ordering::SeqCst);
        };
        let result = ProcessExecutor.execute(job, control_thread, &on_started);
        let _ = result_tx.send(result);
    });

    wait_until_condition(
        || ready_file.exists(),
        "fixture process ready",
        TestDuration::from_secs(5),
    );
    let pid: u32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // Make the supervisor's cancel marker create fail: the script path is
    // replaced by a directory, so `create_new` cannot create the marker.
    fs::create_dir(&cancel_file).expect("occupy cancel path with a directory");
    let cancel_requested_at = Instant::now();
    control.request_cancel(ProcessCancelReason::User);
    let outcome = result_rx
        .recv_timeout(TestDuration::from_secs(2))
        .expect("ProcessExecutor must exit boundedly when cancel marker creation fails");
    assert!(
        matches!(outcome, Ok(ExecutorOutcome::Failed { .. })),
        "cancel-marker failure must yield a failed outcome, got {outcome:?}"
    );
    assert!(cancel_requested_at.elapsed() < TestDuration::from_secs(2));
    wait_until_condition(
        || !test_support::process_alive(pid),
        "fixture process release after job drop",
        TestDuration::from_secs(3),
    );
    let _ = fs::remove_dir(&cancel_file);
    worker.join().unwrap();
}
