use super::*;

// -- Spec-review fixes B2: re-verify before retry Attempt ----------------

struct RetryFixture {
    env: TempEnv,
    clock: Arc<TestClock>,
    authorizer: Arc<TestAuthorizer>,
    executor: Arc<ScriptedExecutor>,
    service: TaskService,
    pkg: TempPackage,
    reg: String,
    request_id: String,
    exec_id: String,
}

fn retry_fixture(
    label: &str,
    manifest: Option<Value>,
    policy: TaskPolicy,
    inputs: Map<String, Value>,
    idempotency_key: Option<&str>,
) -> RetryFixture {
    let env = TempEnv::new(label);
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![
        Step::Immediate(ExecutorOutcome::Exited { exit_code: 2 }),
        started_success(),
        started_success(),
    ]));
    let (pkg, reg) = match manifest {
        Some(manifest) => register_package(&env, label, manifest, policy),
        None => register_task(&env, label, policy),
    };
    let service = env.service(components(
        clock.clone(),
        authorizer.clone(),
        executor.clone(),
    ));
    let mut request = SubmitRequest::new(&reg, Principal::user("alice")).with_inputs(inputs);
    if let Some(key) = idempotency_key {
        request = request.with_idempotency_key(key);
    }
    let receipt = service.submit(request).unwrap();
    let exec_id = receipt.execution_id.clone().unwrap();
    wait_for_execution(&service, &exec_id, |s| {
        s.status == ExecutionState::WaitingRetry && s.attempt == 1
    });
    assert!(service.has_frozen_input(&exec_id));
    RetryFixture {
        env,
        clock,
        authorizer,
        executor,
        service,
        pkg,
        reg,
        request_id: receipt.request_id,
        exec_id,
    }
}

fn cancellation_reasons(db: &Database) -> Vec<String> {
    db.read_json(
        "SELECT payload_json FROM activities WHERE kind = 'execution_cancelled' ORDER BY id",
        &[],
    )
    .unwrap()
    .into_iter()
    .filter_map(|row| {
        row.get("payload_json")
            .and_then(Value::as_str)
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .and_then(|payload| {
                payload
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
    })
    .collect()
}

fn assert_retry_invalidated(fixture: &RetryFixture, expected_reason: &str) {
    let before = fixture
        .service
        .get_execution(&fixture.exec_id)
        .unwrap()
        .unwrap()
        .revision;
    fixture.clock.advance_secs(5);
    let started = fixture.service.process_due_retries().unwrap();
    assert_eq!(started, 0, "invalid retry must not create an attempt");

    let snapshot = wait_for_execution(&fixture.service, &fixture.exec_id, |s| {
        s.status.is_terminal()
    });
    assert_eq!(snapshot.status, ExecutionState::Cancelled);
    assert_eq!(
        snapshot.failure_reason(),
        Some(FailureReason::UserCancelled)
    );
    assert_eq!(snapshot.attempt, 1);
    assert_eq!(snapshot.next_retry_at, None);
    assert!(snapshot.finished_at.is_some());
    assert!(snapshot.revision > before);
    assert_eq!(count(&fixture.env.db, "attempts"), 1);
    assert_eq!(fixture.executor.calls(), 1);
    assert!(!fixture.service.has_frozen_input(&fixture.exec_id));
    assert_eq!(fixture.service.frozen_input_count(), 0);

    // The request keeps its started mapping forever.
    let view = fixture
        .service
        .get_request(&fixture.request_id)
        .unwrap()
        .unwrap();
    assert_eq!(view.status, RequestStatus::Started);
    assert_eq!(view.execution_id.as_deref(), Some(fixture.exec_id.as_str()));
    assert_eq!(view.reason, None);

    let reasons = cancellation_reasons(&fixture.env.db);
    assert!(
        reasons.iter().any(|reason| reason == expected_reason),
        "expected cancellation reason {expected_reason} in {reasons:?}"
    );

    // Further ticks must not resurrect the execution or touch inputs.
    fixture.clock.advance_secs(60);
    assert_eq!(fixture.service.process_due_retries().unwrap(), 0);
    assert_eq!(count(&fixture.env.db, "attempts"), 1);
    assert_eq!(fixture.service.frozen_input_count(), 0);
}

#[test]
fn retry_is_cancelled_when_original_principal_authorization_is_revoked_and_slot_is_released() {
    let fixture = retry_fixture(
        "retry-revoked",
        None,
        parallel_policy(1, 2, 5),
        Map::new(),
        None,
    );
    let blocked = fixture
        .service
        .submit(SubmitRequest::new(&fixture.reg, Principal::user("alice")))
        .unwrap();
    assert_eq!(blocked.outcome, RequestOutcome::Skipped);

    // Only bob is allowed now: the retry must be denied using the original
    // principal alice captured at admission, not a fresh/other identity.
    fixture.authorizer.allow_only(&["bob"]);
    assert_retry_invalidated(&fixture, "authorization_changed");

    // Concurrency slot is free again (new trigger needs current permission).
    fixture.authorizer.allow_all();
    let next = fixture
        .service
        .submit(SubmitRequest::new(&fixture.reg, Principal::user("alice")))
        .unwrap();
    assert_eq!(next.outcome, RequestOutcome::Started);
    let next_exec = next.execution_id.clone().unwrap();
    let final_snap = wait_for_execution(&fixture.service, &next_exec, |s| s.status.is_terminal());
    assert_eq!(final_snap.status, ExecutionState::Succeeded);
}

#[test]
fn retry_is_cancelled_on_package_generation_removal_or_unavailability() {
    for (label, sql, expected_reason) in [
            (
                "retry-gen",
                "UPDATE registered_scripts SET package_generation = package_generation + 1 WHERE id = ?1",
                "package_changed",
            ),
            (
                "retry-unavailable",
                "UPDATE registered_scripts SET available = 0 WHERE id = ?1",
                "package_changed",
            ),
            (
                "retry-removed",
                "UPDATE registered_scripts SET removed_at = '2026-01-01T00:00:00.000Z' WHERE id = ?1",
                "package_changed",
            ),
        ] {
            let fixture = retry_fixture(label, None, policy(OverlapPolicy::Skip, 2, 5), Map::new(), None);
            let reg = fixture.reg.clone();
            fixture
                .env
                .db
                .with_write_txn(|tx| {
                    tx.execute(sql, params![reg])?;
                    Ok(())
                })
                .unwrap();
            assert_retry_invalidated(&fixture, expected_reason);
        }
}

#[test]
fn retry_is_cancelled_on_authorization_revision_or_trust_change() {
    for (label, sql, expected_reason) in [
            (
                "retry-auth-rev",
                "UPDATE registered_scripts SET authorization_revision = authorization_revision + 1 WHERE id = ?1",
                "authorization_changed",
            ),
            (
                "retry-untrusted",
                "UPDATE registered_scripts SET trusted = 0 WHERE id = ?1",
                "authorization_changed",
            ),
        ] {
            let fixture = retry_fixture(label, None, policy(OverlapPolicy::Skip, 2, 5), Map::new(), None);
            let reg = fixture.reg.clone();
            fixture
                .env
                .db
                .with_write_txn(|tx| {
                    tx.execute(sql, params![reg])?;
                    Ok(())
                })
                .unwrap();
            assert_retry_invalidated(&fixture, expected_reason);
        }
}

#[test]
fn retry_is_cancelled_when_frozen_input_path_or_package_executable_is_gone() {
    // Input file path removed while waiting for retry.
    let source = std::env::temp_dir().join(format!("pm-retry-source-{}.txt", Uuid::new_v4()));
    fs::write(&source, "retry input").unwrap();
    let fixture = retry_fixture(
        "retry-input-path",
        Some(manifest_with_file_input("pm.test.retry-input-path")),
        policy(OverlapPolicy::Skip, 2, 5),
        {
            let mut inputs = Map::new();
            inputs.insert("source".into(), json!(source.to_string_lossy()));
            inputs
        },
        None,
    );
    fs::remove_file(&source).unwrap();
    assert_retry_invalidated(&fixture, "validation_failed");

    // Package executable removed while waiting for retry.
    let fixture = retry_fixture(
        "retry-exe-path",
        None,
        policy(OverlapPolicy::Skip, 2, 5),
        Map::new(),
        None,
    );
    fs::remove_file(fixture.pkg.root.join("run.exe")).unwrap();
    assert_retry_invalidated(&fixture, "validation_failed");

    // Stored manifest snapshot no longer validates on retry.
    let fixture = retry_fixture(
        "retry-manifest-invalid",
        None,
        policy(OverlapPolicy::Skip, 2, 5),
        Map::new(),
        None,
    );
    let reg = fixture.reg.clone();
    fixture
            .env
            .db
            .with_write_txn(|tx| {
                tx.execute(
                    "UPDATE registered_scripts SET manifest_json = '{\"manifestVersion\":1}' WHERE id = ?1",
                    params![reg],
                )?;
                Ok(())
            })
            .unwrap();
    assert_retry_invalidated(&fixture, "validation_failed");
}

#[test]
fn invalid_retry_releases_queue_one_slot_to_queued_request() {
    // A's frozen input path disappears while A waits for retry; B (queued
    // without that optional path) must still dequeue once A is finalized,
    // proving the concurrency slot/frozen snapshot were released.
    let source = std::env::temp_dir().join(format!("pm-retry-queue-{}.txt", Uuid::new_v4()));
    fs::write(&source, "retry queue input").unwrap();
    let fixture = retry_fixture(
        "retry-queue-release",
        Some(manifest_with_file_input("pm.test.retry-queue-release")),
        policy(OverlapPolicy::QueueOne, 2, 5),
        {
            let mut inputs = Map::new();
            inputs.insert("source".into(), json!(source.to_string_lossy()));
            inputs
        },
        None,
    );
    let queued = fixture
        .service
        .submit(SubmitRequest::new(&fixture.reg, Principal::user("alice")))
        .unwrap();
    assert_eq!(queued.outcome, RequestOutcome::Queued);
    assert!(fixture.service.has_frozen_input(&queued.request_id));

    fs::remove_file(&source).unwrap();
    fixture.clock.advance_secs(5);
    assert_eq!(fixture.service.process_due_retries().unwrap(), 0);
    let cancelled = wait_for_execution(&fixture.service, &fixture.exec_id, |s| {
        s.status.is_terminal()
    });
    assert_eq!(cancelled.status, ExecutionState::Cancelled);
    assert!(cancellation_reasons(&fixture.env.db)
        .iter()
        .any(|r| r == "validation_failed"));
    assert!(!fixture.service.has_frozen_input(&fixture.exec_id));

    let dequeued = wait_for_request(&fixture.service, &queued.request_id, |v| {
        v.status == RequestStatus::Started && v.execution_id.is_some()
    });
    let queued_exec = dequeued.execution_id.clone().unwrap();
    let final_snap = wait_for_execution(&fixture.service, &queued_exec, |s| s.status.is_terminal());
    assert_eq!(final_snap.status, ExecutionState::Succeeded);
    assert_eq!(count(&fixture.env.db, "attempts"), 2);
    assert_eq!(count(&fixture.env.db, "executions"), 2);
    assert_eq!(fixture.service.frozen_input_count(), 0);
}

#[test]
fn revoked_idempotent_replay_is_forbidden_then_replays_original_receipt_after_reauthorization() {
    let mut inputs = Map::new();
    inputs.insert("name".into(), json!("idem-revoked"));
    let fixture = retry_fixture(
        "idem-revoked",
        None,
        policy(OverlapPolicy::Skip, 2, 5),
        inputs.clone(),
        Some("revoked-key"),
    );
    let original_receipt = RequestReceipt::started(&fixture.request_id, &fixture.exec_id);
    assert_eq!(count(&fixture.env.db, "task_requests"), 1);
    assert_eq!(count(&fixture.env.db, "request_dedup"), 1);

    // Re-authorization precedes key replay (doc/03 §28.2).
    fixture.authorizer.allow_only(&["bob"]);
    let denied = fixture
        .service
        .submit(
            SubmitRequest::new(&fixture.reg, Principal::user("alice"))
                .with_inputs(inputs.clone())
                .with_idempotency_key("revoked-key"),
        )
        .unwrap_err();
    assert_eq!(denied.code, TaskErrorCode::Forbidden);
    assert_eq!(count(&fixture.env.db, "task_requests"), 1);
    assert_eq!(fixture.executor.calls(), 1);

    // The waiting retry is invalidated while revoked; the replay stays forbidden.
    fixture.clock.advance_secs(5);
    assert_eq!(fixture.service.process_due_retries().unwrap(), 0);
    let cancelled = wait_for_execution(&fixture.service, &fixture.exec_id, |s| {
        s.status.is_terminal()
    });
    assert_eq!(cancelled.status, ExecutionState::Cancelled);
    assert_eq!(
        cancelled.failure_reason(),
        Some(FailureReason::UserCancelled)
    );
    assert!(cancellation_reasons(&fixture.env.db)
        .iter()
        .any(|r| r == "authorization_changed"));
    assert!(!fixture.service.has_frozen_input(&fixture.exec_id));

    let denied_again = fixture
        .service
        .submit(
            SubmitRequest::new(&fixture.reg, Principal::user("alice"))
                .with_inputs(inputs.clone())
                .with_idempotency_key("revoked-key"),
        )
        .unwrap_err();
    assert_eq!(denied_again.code, TaskErrorCode::Forbidden);

    // Once authorized again, the original receipt is replayed without rerun.
    fixture.authorizer.allow_all();
    let replay = fixture
        .service
        .submit(
            SubmitRequest::new(&fixture.reg, Principal::user("alice"))
                .with_inputs(inputs)
                .with_idempotency_key("revoked-key"),
        )
        .unwrap();
    assert_eq!(replay, original_receipt);
    assert_eq!(count(&fixture.env.db, "task_requests"), 1);
    assert_eq!(count(&fixture.env.db, "request_dedup"), 1);
    assert_eq!(count(&fixture.env.db, "attempts"), 1);
    assert_eq!(fixture.executor.calls(), 1);
    assert!(!fixture.service.has_frozen_input(&fixture.exec_id));
    assert_eq!(fixture.service.frozen_input_count(), 0);
}

#[test]
fn terminal_cancel_before_retry_tick_leaves_no_frozen_or_grant_residue() {
    let fixture = retry_fixture(
        "retry-cancel-wins",
        None,
        policy(OverlapPolicy::Skip, 3, 5),
        Map::new(),
        None,
    );
    assert_eq!(fixture.service.frozen_input_count(), 1);
    let snap = fixture.service.stop_execution(&fixture.exec_id).unwrap();
    assert_eq!(snap.status, ExecutionState::Cancelled);
    assert!(!fixture.service.has_frozen_input(&fixture.exec_id));
    assert_eq!(fixture.service.frozen_input_count(), 0);

    fixture.clock.advance_secs(5);
    for _ in 0..3 {
        assert_eq!(fixture.service.process_due_retries().unwrap(), 0);
    }
    let final_snap = wait_for_execution(&fixture.service, &fixture.exec_id, |s| {
        s.status.is_terminal()
    });
    assert_eq!(final_snap.status, ExecutionState::Cancelled);
    assert_eq!(count(&fixture.env.db, "attempts"), 1);
    assert_eq!(fixture.executor.calls(), 1);
    assert_eq!(fixture.service.frozen_input_count(), 0);
    let view = fixture
        .service
        .get_request(&fixture.request_id)
        .unwrap()
        .unwrap();
    assert_eq!(view.status, RequestStatus::Started);
    assert_eq!(view.execution_id.as_deref(), Some(fixture.exec_id.as_str()));
}

#[test]
fn concurrent_retry_ticks_start_once_and_never_clear_an_active_retry_snapshot() {
    let env = TempEnv::new("retry-concurrent-tick");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![
        Step::Immediate(ExecutorOutcome::Exited { exit_code: 2 }),
        Step::Block,
    ]));
    let (_pkg, reg) = register_task(
        &env,
        "retry-concurrent-tick",
        policy(OverlapPolicy::Skip, 2, 5),
    );
    let service = env.service(components(clock.clone(), authorizer, executor.clone()));
    let receipt = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    let exec_id = receipt.execution_id.clone().unwrap();
    wait_for_execution(&service, &exec_id, |s| {
        s.status == ExecutionState::WaitingRetry && s.attempt == 1
    });
    assert!(service.has_frozen_input(&exec_id));

    clock.advance_secs(5);
    let barrier = Arc::new(Barrier::new(4));
    let started_total: usize = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..4 {
            let barrier = barrier.clone();
            let service = &service;
            handles.push(scope.spawn(move || {
                barrier.wait();
                service.process_due_retries().unwrap()
            }));
        }
        handles.into_iter().map(|h| h.join().unwrap()).sum()
    });
    assert_eq!(started_total, 1, "concurrent ticks must start one attempt");
    executor.wait_entered(1);
    let active = wait_for_execution(&service, &exec_id, |s| {
        s.status == ExecutionState::Running && s.attempt == 2
    });
    assert_eq!(active.attempt, 2);
    assert_eq!(count(&env.db, "attempts"), 2);
    assert!(
        service.has_frozen_input(&exec_id),
        "active retry snapshot must stay"
    );
    assert_eq!(service.frozen_input_count(), 1);

    // Extra ticks while the retry runs must not clear or replace its snapshot.
    assert_eq!(service.process_due_retries().unwrap(), 0);
    assert_eq!(service.process_due_retries().unwrap(), 0);
    assert!(service.has_frozen_input(&exec_id));
    assert_eq!(service.frozen_input_count(), 1);
    assert_eq!(count(&env.db, "attempts"), 2);

    executor.release(&exec_id, 2, ExecutorOutcome::Exited { exit_code: 0 });
    let finished = wait_for_execution(&service, &exec_id, |s| {
        s.status == ExecutionState::Succeeded
    });
    assert_eq!(finished.attempt, 2);
    assert!(!service.has_frozen_input(&exec_id));
    assert_eq!(service.frozen_input_count(), 0);
}

struct DbReentrantAuthorizer {
    db: Arc<Database>,
    calls: AtomicUsize,
}

impl TaskAuthorizer for DbReentrantAuthorizer {
    fn authorize(&self, _principal: &Principal, _registration_id: &str) -> Result<(), TaskError> {
        // Must never run while the service holds the database mutex.
        self.db
            .current_revision()
            .map_err(|error| TaskError::new(TaskErrorCode::Storage, error.to_string()))?;
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[test]
fn authorizer_may_reenter_database_on_dequeue_and_retry_without_deadlock() {
    // Dequeue path.
    let env = TempEnv::new("auth-reenter-dequeue");
    let clock = Arc::new(TestClock::new(t0()));
    let db_authorizer = Arc::new(DbReentrantAuthorizer {
        db: env.db.clone(),
        calls: AtomicUsize::new(0),
    });
    let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block, started_success()]));
    let (_pkg, reg) = register_task(
        &env,
        "auth-reenter-dequeue",
        policy(OverlapPolicy::QueueOne, 0, 30),
    );
    let service = env.service(
        TaskComponents::new()
            .with_clock(clock)
            .with_authorizer(db_authorizer.clone())
            .with_executor(executor.clone()),
    );
    let first = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    let first_exec = first.execution_id.clone().unwrap();
    executor.wait_entered(1);
    let queued = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    assert_eq!(queued.outcome, RequestOutcome::Queued);
    executor.release(&first_exec, 1, ExecutorOutcome::Exited { exit_code: 0 });
    // Poll from a helper thread so a database-lock deadlock cannot block
    // this test thread's timeout path.
    let (poll_tx, poll_rx) = std::sync::mpsc::channel();
    let poll_service = service.clone();
    let poll_request_id = queued.request_id.clone();
    std::thread::spawn(move || {
        let deadline = Instant::now() + TestDuration::from_secs(3);
        loop {
            if let Ok(Some(view)) = poll_service.get_request(&poll_request_id) {
                if view.status == RequestStatus::Started && view.execution_id.is_some() {
                    let _ = poll_tx.send(true);
                    return;
                }
            }
            if Instant::now() >= deadline {
                let _ = poll_tx.send(false);
                return;
            }
            std::thread::sleep(TestDuration::from_millis(10));
        }
    });
    let dequeued = poll_rx
        .recv_timeout(TestDuration::from_secs(4))
        .unwrap_or(false);
    assert!(
        dequeued,
        "dequeue deadlocked or did not re-authorize outside the database lock"
    );
    let queued_exec = service
        .get_request(&queued.request_id)
        .unwrap()
        .unwrap()
        .execution_id
        .unwrap();
    wait_for_execution(&service, &queued_exec, |s| {
        s.status == ExecutionState::Succeeded
    });
    assert!(db_authorizer.calls.load(Ordering::SeqCst) >= 3);

    // Retry path.
    let env = TempEnv::new("auth-reenter-retry");
    let clock = Arc::new(TestClock::new(t0()));
    let db_authorizer = Arc::new(DbReentrantAuthorizer {
        db: env.db.clone(),
        calls: AtomicUsize::new(0),
    });
    let executor = Arc::new(ScriptedExecutor::new(vec![
        Step::Immediate(ExecutorOutcome::Exited { exit_code: 2 }),
        started_success(),
    ]));
    let (_pkg, reg) = register_task(
        &env,
        "auth-reenter-retry",
        policy(OverlapPolicy::Skip, 1, 5),
    );
    let service = env.service(
        TaskComponents::new()
            .with_clock(clock.clone())
            .with_authorizer(db_authorizer.clone())
            .with_executor(executor.clone()),
    );
    let receipt = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    let exec_id = receipt.execution_id.clone().unwrap();
    wait_for_execution(&service, &exec_id, |s| {
        s.status == ExecutionState::WaitingRetry
    });
    let calls_before_retry = db_authorizer.calls.load(Ordering::SeqCst);
    clock.advance_secs(5);
    assert_eq!(service.process_due_retries().unwrap(), 1);
    wait_for_execution(&service, &exec_id, |s| {
        s.status == ExecutionState::Succeeded
    });
    assert!(
        db_authorizer.calls.load(Ordering::SeqCst) > calls_before_retry,
        "retry must re-authorize the original principal"
    );
}
