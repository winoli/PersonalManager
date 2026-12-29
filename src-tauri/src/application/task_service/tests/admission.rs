use super::*;

// -- Admission / queue / overlap ----------------------------------------

#[test]
fn admission_creates_request_execution_activity_and_revision_atomically() {
    let env = TempEnv::new("admit");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![started_success()]));
    let (_pkg, reg) = register_task(&env, "admit", TaskPolicy::default());
    let service = env.service(components(clock, authorizer, executor.clone()));

    let before = env.db.current_revision().unwrap();
    let receipt = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    assert_eq!(receipt.outcome, RequestOutcome::Started);
    let execution_id = receipt.execution_id.clone().expect("started has execution");
    assert!(env.db.current_revision().unwrap() > before);

    let view = service.get_request(&receipt.request_id).unwrap().unwrap();
    assert_eq!(view.status, RequestStatus::Started);
    assert_eq!(view.registration_id, reg);
    assert_eq!(view.execution_id.as_deref(), Some(execution_id.as_str()));
    assert_eq!(view.reason, None);

    let linked = env
        .db
        .read_json(
            "SELECT COUNT(*) AS n FROM task_requests r
                 JOIN executions e ON e.request_id = r.id
                 WHERE r.id = ?1 AND r.execution_id = e.id",
            &[&receipt.request_id],
        )
        .unwrap();
    assert_eq!(linked[0]["n"].as_i64(), Some(1));

    let snapshot = wait_for_execution(&service, &execution_id, |s| s.status.is_terminal());
    assert_eq!(snapshot.status, ExecutionState::Succeeded);
    assert_eq!(snapshot.attempt, 1);
    assert_eq!(snapshot.exit_code, Some(0));
    assert_eq!(snapshot.request_id, receipt.request_id);
    assert!(snapshot.revision > 1);
    assert!(snapshot.started_at.is_some());
    assert!(snapshot.finished_at.is_some());
    assert!(snapshot.run_id.is_some());
    assert_eq!(executor.calls(), 1);

    let kinds = activity_kinds(&env.db);
    for kind in [
        "request_admitted",
        "execution_created",
        "attempt_started",
        "attempt_running",
        "execution_succeeded",
    ] {
        assert!(
            kinds.iter().any(|k| k == kind),
            "missing activity `{kind}` in {kinds:?}"
        );
    }

    let attempts = env
        .db
        .read_json("SELECT attempt_no, state, exit_code FROM attempts", &[])
        .unwrap();
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0]["attempt_no"].as_i64(), Some(1));
    assert_eq!(attempts[0]["state"].as_str(), Some("succeeded"));
    assert_eq!(attempts[0]["exit_code"].as_i64(), Some(0));

    let jobs = executor.jobs();
    assert_eq!(jobs.len(), 1);
    assert!(!jobs[0].context_file.exists());
    assert!(!jobs[0].run_dir.exists());
    assert!(!service.has_frozen_input(&execution_id));
    assert_eq!(service.frozen_input_count(), 0);
}

#[test]
fn overlap_skip_records_skipped_request_without_execution() {
    let env = TempEnv::new("skip");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block]));
    let (_pkg, reg) = register_task(&env, "skip", TaskPolicy::default());
    let service = env.service(components(clock, authorizer, executor.clone()));

    let first = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    let first_exec = first.execution_id.clone().unwrap();
    executor.wait_entered(1);

    let skipped = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    assert_eq!(skipped.outcome, RequestOutcome::Skipped);
    assert_eq!(skipped.execution_id, None);
    let view = service.get_request(&skipped.request_id).unwrap().unwrap();
    assert_eq!(view.status, RequestStatus::Skipped);
    assert_eq!(view.reason, Some(RequestReason::Overlap));
    assert_eq!(view.execution_id, None);
    assert!(!service.has_frozen_input(&skipped.request_id));
    assert_eq!(count(&env.db, "task_requests"), 2);
    assert_eq!(count(&env.db, "executions"), 1);
    assert_eq!(count(&env.db, "attempts"), 1);
    assert_eq!(executor.calls(), 1);
    assert!(activity_kinds(&env.db)
        .iter()
        .any(|k| k == "request_skipped"));

    executor.release(&first_exec, 1, ExecutorOutcome::Exited { exit_code: 0 });
    wait_for_execution(&service, &first_exec, |s| {
        s.status == ExecutionState::Succeeded
    });
}

#[test]
fn queue_one_replaces_old_request_and_cancel_request_is_scoped_and_idempotent() {
    let env = TempEnv::new("queue-replace");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block]));
    let (_pkg, reg) = register_task(
        &env,
        "queue-replace",
        policy(OverlapPolicy::QueueOne, 0, 30),
    );
    let service = env.service(components(clock, authorizer, executor.clone()));

    let first = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    let first_exec = first.execution_id.clone().unwrap();
    executor.wait_entered(1);

    let second = service
        .submit(
            SubmitRequest::new(&reg, Principal::user("alice")).with_input("name", json!("second")),
        )
        .unwrap();
    assert_eq!(second.outcome, RequestOutcome::Queued);
    assert!(service.has_frozen_input(&second.request_id));
    let second_view = service.get_request(&second.request_id).unwrap().unwrap();
    assert_eq!(second_view.status, RequestStatus::Queued);
    assert_eq!(second_view.execution_id, None);

    let third = service
        .submit(
            SubmitRequest::new(&reg, Principal::user("alice")).with_input("name", json!("third")),
        )
        .unwrap();
    assert_eq!(third.outcome, RequestOutcome::Queued);
    assert_eq!(count(&env.db, "task_requests"), 3);
    assert_eq!(count(&env.db, "executions"), 1);
    assert_eq!(executor.calls(), 1);

    let replaced = service.get_request(&second.request_id).unwrap().unwrap();
    assert_eq!(replaced.status, RequestStatus::Replaced);
    assert_eq!(replaced.reason, None);
    assert_eq!(replaced.execution_id, None);
    assert!(!service.has_frozen_input(&second.request_id));
    assert!(service.has_frozen_input(&third.request_id));
    let third_view = service.get_request(&third.request_id).unwrap().unwrap();
    assert_eq!(third_view.status, RequestStatus::Queued);

    let cancelled = service.cancel_request(&third.request_id).unwrap();
    assert_eq!(cancelled.status, RequestStatus::Cancelled);
    assert_eq!(cancelled.reason, Some(RequestReason::User));
    assert_eq!(cancelled.execution_id, None);
    let again = service.cancel_request(&third.request_id).unwrap();
    assert_eq!(again, cancelled);
    assert!(!service.has_frozen_input(&third.request_id));

    // cancelRequest never cancels an Execution and conflicts with non-queued states.
    let conflict_first = service.cancel_request(&first.request_id).unwrap_err();
    assert_eq!(conflict_first.code, TaskErrorCode::Conflict);
    assert_eq!(
        service
            .get_request(&first.request_id)
            .unwrap()
            .unwrap()
            .status,
        RequestStatus::Started
    );
    let still_running = service.get_execution(&first_exec).unwrap().unwrap();
    assert_eq!(still_running.status, ExecutionState::Running);
    let conflict_replaced = service.cancel_request(&second.request_id).unwrap_err();
    assert_eq!(conflict_replaced.code, TaskErrorCode::Conflict);

    let stopping = service.stop_execution(&first_exec).unwrap();
    assert_eq!(stopping.status, ExecutionState::Stopping);
    let stopped = wait_for_execution(&service, &first_exec, |s| s.status.is_terminal());
    assert_eq!(stopped.status, ExecutionState::Cancelled);
    assert_eq!(stopped.failure_reason(), Some(FailureReason::UserCancelled));
    assert_eq!(executor.calls(), 1);
    assert_eq!(count(&env.db, "executions"), 1);
    assert!(!service.has_frozen_input(&first_exec));
    let kinds = activity_kinds(&env.db);
    for kind in ["request_queued", "request_replaced", "request_cancelled"] {
        assert!(kinds.iter().any(|k| k == kind), "missing {kind}");
    }
}

#[test]
fn queued_request_dequeues_after_active_ends_with_frozen_inputs() {
    let env = TempEnv::new("dequeue");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block, Step::Block]));
    let (_pkg, reg) = register_task(&env, "dequeue", policy(OverlapPolicy::QueueOne, 0, 30));
    let service = env.service(components(clock, authorizer, executor.clone()));

    let first = service
        .submit(
            SubmitRequest::new(&reg, Principal::user("alice")).with_input("name", json!("first")),
        )
        .unwrap();
    let first_exec = first.execution_id.clone().unwrap();
    executor.wait_entered(1);

    let queued = service
        .submit(
            SubmitRequest::new(&reg, Principal::user("alice"))
                .with_input("name", json!("queued-value"))
                .with_input("count", json!(7)),
        )
        .unwrap();
    assert_eq!(queued.outcome, RequestOutcome::Queued);
    assert!(service.has_frozen_input(&queued.request_id));

    executor.release(&first_exec, 1, ExecutorOutcome::Exited { exit_code: 0 });
    let started = wait_for_request(&service, &queued.request_id, |view| {
        view.status == RequestStatus::Started && view.execution_id.is_some()
    });
    let second_exec = started.execution_id.clone().unwrap();
    executor.wait_entered(2);
    let snapshot = wait_for_execution(&service, &second_exec, |s| {
        s.status == ExecutionState::Running && s.attempt == 1
    });
    assert_eq!(snapshot.request_id, queued.request_id);
    assert_eq!(count(&env.db, "executions"), 2);
    assert!(!service.has_frozen_input(&queued.request_id));
    assert!(service.has_frozen_input(&second_exec));

    let jobs = executor.jobs();
    assert_eq!(jobs.len(), 2);
    assert!(jobs[1].context_json.contains("queued-value"));
    assert!(jobs[1].context_json.contains('7'));

    executor.release(&second_exec, 1, ExecutorOutcome::Exited { exit_code: 0 });
    wait_for_execution(&service, &second_exec, |s| {
        s.status == ExecutionState::Succeeded
    });
    assert!(!service.has_frozen_input(&second_exec));
    assert_eq!(service.frozen_input_count(), 0);
    let kinds = activity_kinds(&env.db);
    assert!(kinds.iter().any(|k| k == "request_dequeued"));
}

#[test]
fn dequeue_rechecks_package_generation() {
    let env = TempEnv::new("dequeue-gen");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block]));
    let (_pkg, reg) = register_task(&env, "dequeue-gen", policy(OverlapPolicy::QueueOne, 0, 30));
    let service = env.service(components(clock, authorizer, executor.clone()));

    let first = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    let first_exec = first.execution_id.clone().unwrap();
    executor.wait_entered(1);
    let queued = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")).with_input("name", json!("q")))
        .unwrap();
    assert_eq!(queued.outcome, RequestOutcome::Queued);

    env.db
        .with_write_txn(|tx| {
            tx.execute(
                "UPDATE registered_scripts
                     SET package_generation = package_generation + 1
                     WHERE id = ?1",
                params![reg],
            )?;
            Ok(())
        })
        .unwrap();

    executor.release(&first_exec, 1, ExecutorOutcome::Exited { exit_code: 0 });
    let view = wait_for_request(&service, &queued.request_id, |v| v.status.is_terminal());
    assert_eq!(view.status, RequestStatus::Cancelled);
    assert_eq!(view.reason, Some(RequestReason::PackageChanged));
    assert_eq!(view.execution_id, None);
    assert_eq!(count(&env.db, "executions"), 1);
    assert_eq!(executor.calls(), 1);
    assert!(!service.has_frozen_input(&queued.request_id));
    assert_eq!(service.frozen_input_count(), 0);
}

#[test]
fn dequeue_rechecks_authorization_and_authorization_revision() {
    // (a) authorizer now denies.
    let env = TempEnv::new("dequeue-auth");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block]));
    let (_pkg, reg) = register_task(&env, "dequeue-auth", policy(OverlapPolicy::QueueOne, 0, 30));
    let service = env.service(components(clock, authorizer.clone(), executor.clone()));
    let first = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    let first_exec = first.execution_id.clone().unwrap();
    executor.wait_entered(1);
    let queued = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    authorizer.set_allowed(false);
    executor.release(&first_exec, 1, ExecutorOutcome::Exited { exit_code: 0 });
    let view = wait_for_request(&service, &queued.request_id, |v| v.status.is_terminal());
    assert_eq!(view.status, RequestStatus::Cancelled);
    assert_eq!(view.reason, Some(RequestReason::AuthorizationChanged));
    assert_eq!(count(&env.db, "executions"), 1);
    assert_eq!(executor.calls(), 1);

    // (b) authorization revision changed while queued.
    let env = TempEnv::new("dequeue-auth-rev");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block]));
    let (_pkg, reg) = register_task(
        &env,
        "dequeue-auth-rev",
        policy(OverlapPolicy::QueueOne, 0, 30),
    );
    let service = env.service(components(clock, authorizer, executor.clone()));
    let first = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    let first_exec = first.execution_id.clone().unwrap();
    executor.wait_entered(1);
    let queued = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    env.db
        .with_write_txn(|tx| {
            tx.execute(
                "UPDATE registered_scripts
                     SET authorization_revision = authorization_revision + 1
                     WHERE id = ?1",
                params![reg],
            )?;
            Ok(())
        })
        .unwrap();
    executor.release(&first_exec, 1, ExecutorOutcome::Exited { exit_code: 0 });
    let view = wait_for_request(&service, &queued.request_id, |v| v.status.is_terminal());
    assert_eq!(view.status, RequestStatus::Cancelled);
    assert_eq!(view.reason, Some(RequestReason::AuthorizationChanged));
    assert_eq!(count(&env.db, "executions"), 1);
    assert_eq!(executor.calls(), 1);
}

#[test]
fn dequeue_revalidates_path_inputs_and_cancels_validation_failed() {
    let env = TempEnv::new("dequeue-path");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block]));
    let (_pkg, reg) = register_package(
        &env,
        "dequeue-path",
        manifest_with_file_input("pm.test.dequeue-path"),
        policy(OverlapPolicy::QueueOne, 0, 30),
    );
    let service = env.service(components(clock, authorizer, executor.clone()));
    let first = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    let first_exec = first.execution_id.clone().unwrap();
    executor.wait_entered(1);
    let input_path = env.root.join("source.txt");
    fs::write(&input_path, "data").unwrap();
    let queued = service
        .submit(
            SubmitRequest::new(&reg, Principal::user("alice"))
                .with_input("source", json!(input_path.to_string_lossy())),
        )
        .unwrap();
    assert_eq!(queued.outcome, RequestOutcome::Queued);
    fs::remove_file(&input_path).unwrap();
    executor.release(&first_exec, 1, ExecutorOutcome::Exited { exit_code: 0 });
    let view = wait_for_request(&service, &queued.request_id, |v| v.status.is_terminal());
    assert_eq!(view.status, RequestStatus::Cancelled);
    assert_eq!(view.reason, Some(RequestReason::ValidationFailed));
    assert_eq!(count(&env.db, "executions"), 1);
    assert_eq!(executor.calls(), 1);
    assert!(!service.has_frozen_input(&queued.request_id));
}

#[test]
fn admission_denies_unauthorized_without_request_dedup_or_revision() {
    let env = TempEnv::new("denied");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    authorizer.set_allowed(false);
    let executor = Arc::new(ScriptedExecutor::new(vec![]));
    let (_pkg, reg) = register_task(&env, "denied", TaskPolicy::default());
    let service = env.service(components(clock, authorizer, executor.clone()));
    let before = env.db.current_revision().unwrap();
    let error = service
        .submit(
            SubmitRequest::new(&reg, Principal::user("alice")).with_idempotency_key("denied_key"),
        )
        .unwrap_err();
    assert_eq!(error.code, TaskErrorCode::Forbidden);
    assert_eq!(count(&env.db, "task_requests"), 0);
    assert_eq!(count(&env.db, "request_dedup"), 0);
    assert_eq!(count(&env.db, "executions"), 0);
    assert_eq!(executor.calls(), 0);
    assert_eq!(env.db.current_revision().unwrap(), before);
    assert!(!env.key_path.exists());

    assert_eq!(service.get_request("missing").unwrap(), None);
    assert_eq!(
        service.cancel_request("missing").unwrap_err().code,
        TaskErrorCode::NotFound
    );
    assert_eq!(
        service.stop_execution("missing").unwrap_err().code,
        TaskErrorCode::NotFound
    );
}

// -- Idempotency ---------------------------------------------------------

#[test]
fn idempotency_equivalent_inputs_return_original_receipt_and_conflict_on_different() {
    let env = TempEnv::new("idem");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block, Step::Block]));
    let (_pkg, reg) = register_task(&env, "idem", policy(OverlapPolicy::QueueOne, 0, 30));
    let service = env.service(components(clock, authorizer, executor.clone()));
    let principal = Principal::user("alice");

    let mut inputs_a = Map::new();
    inputs_a.insert("name".into(), json!("alpha"));
    inputs_a.insert("count".into(), json!(3));
    let mut inputs_b = Map::new();
    inputs_b.insert("count".into(), json!(3));
    inputs_b.insert("name".into(), json!("alpha"));

    let first = service
        .submit(
            SubmitRequest::new(&reg, principal.clone())
                .with_inputs(inputs_a.clone())
                .with_idempotency_key("same-key"),
        )
        .unwrap();
    let first_exec = first.execution_id.clone().unwrap();
    executor.wait_entered(1);

    let replay = service
        .submit(
            SubmitRequest::new(&reg, principal.clone())
                .with_inputs(inputs_b)
                .with_idempotency_key("same-key"),
        )
        .unwrap();
    assert_eq!(replay, first);
    assert_eq!(count(&env.db, "task_requests"), 1);
    assert_eq!(count(&env.db, "request_dedup"), 1);
    assert_eq!(count(&env.db, "executions"), 1);
    assert_eq!(executor.calls(), 1);

    let conflict = service
        .submit(
            SubmitRequest::new(&reg, principal.clone())
                .with_input("name", json!("different"))
                .with_idempotency_key("same-key"),
        )
        .unwrap_err();
    assert_eq!(conflict.code, TaskErrorCode::Conflict);
    assert_eq!(count(&env.db, "task_requests"), 1);

    let dedup_rows = env
        .db
        .read_json("SELECT input_hmac, receipt_json FROM request_dedup", &[])
        .unwrap();
    let hmac = dedup_rows[0]["input_hmac"].as_str().unwrap();
    assert_eq!(hmac.len(), 64);
    assert!(hmac.chars().all(|c| c.is_ascii_hexdigit()));
    assert!(!hmac.contains("alpha"));
    let receipt_json = dedup_rows[0]["receipt_json"].as_str().unwrap();
    assert!(receipt_json.contains(&first.request_id));
    assert!(!receipt_json.contains("alpha"));

    // Original queued receipt is replayed even after the request was replaced.
    let queued = service
        .submit(
            SubmitRequest::new(&reg, principal.clone())
                .with_input("name", json!("queued-keyed"))
                .with_idempotency_key("queued-key"),
        )
        .unwrap();
    assert_eq!(queued.outcome, RequestOutcome::Queued);
    let replacement = service
        .submit(SubmitRequest::new(&reg, principal.clone()))
        .unwrap();
    assert_eq!(replacement.outcome, RequestOutcome::Queued);
    let replaced_view = service.get_request(&queued.request_id).unwrap().unwrap();
    assert_eq!(replaced_view.status, RequestStatus::Replaced);

    let replay_after_replace = service
        .submit(
            SubmitRequest::new(&reg, principal.clone())
                .with_input("name", json!("queued-keyed"))
                .with_idempotency_key("queued-key"),
        )
        .unwrap();
    assert_eq!(replay_after_replace, queued);
    let still_replaced = service.get_request(&queued.request_id).unwrap().unwrap();
    assert_eq!(still_replaced.status, RequestStatus::Replaced);
    assert_eq!(count(&env.db, "task_requests"), 3);
    assert_eq!(count(&env.db, "request_dedup"), 2);

    // Same key in a different scope (principal) is independent.
    let other_scope = service
        .submit(
            SubmitRequest::new(&reg, Principal::user("bob"))
                .with_input("name", json!("alpha"))
                .with_idempotency_key("same-key"),
        )
        .unwrap();
    assert_eq!(other_scope.outcome, RequestOutcome::Queued);
    assert_ne!(other_scope.request_id, first.request_id);
    assert_eq!(count(&env.db, "task_requests"), 4);
    assert_eq!(count(&env.db, "request_dedup"), 3);

    executor.release(&first_exec, 1, ExecutorOutcome::Exited { exit_code: 0 });
    wait_for_execution(&service, &first_exec, |s| {
        s.status == ExecutionState::Succeeded
    });
}

#[test]
fn idempotency_key_expires_after_24_hours() {
    let env = TempEnv::new("idem-expiry");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![
        started_success(),
        started_success(),
    ]));
    let (_pkg, reg) = register_task(&env, "idem-expiry", TaskPolicy::default());
    let service = env.service(components(clock.clone(), authorizer, executor.clone()));
    let principal = Principal::user("alice");

    let first = service
        .submit(SubmitRequest::new(&reg, principal.clone()).with_idempotency_key("expire-key"))
        .unwrap();
    let first_exec = first.execution_id.clone().unwrap();
    wait_for_execution(&service, &first_exec, |s| {
        s.status == ExecutionState::Succeeded
    });
    let dedup = env
        .db
        .read_json(
            "SELECT created_at, created_at AS c, expires_at FROM request_dedup",
            &[],
        )
        .unwrap();
    assert_eq!(dedup[0]["created_at"].as_str(), Some(ts(t0()).as_str()));
    assert_eq!(
        dedup[0]["expires_at"].as_str(),
        Some(ts(t0() + Duration::hours(24)).as_str())
    );

    clock.advance_secs(23 * 3600);
    let replay = service
        .submit(SubmitRequest::new(&reg, principal.clone()).with_idempotency_key("expire-key"))
        .unwrap();
    assert_eq!(replay, first);
    assert_eq!(count(&env.db, "task_requests"), 1);

    clock.set(t0() + Duration::hours(24) + Duration::seconds(1));
    let fresh = service
        .submit(SubmitRequest::new(&reg, principal.clone()).with_idempotency_key("expire-key"))
        .unwrap();
    assert_eq!(fresh.outcome, RequestOutcome::Started);
    assert_ne!(fresh.request_id, first.request_id);
    assert_ne!(fresh.execution_id, first.execution_id);
    let fresh_exec = fresh.execution_id.clone().unwrap();
    wait_for_execution(&service, &fresh_exec, |s| {
        s.status == ExecutionState::Succeeded
    });
    assert_eq!(count(&env.db, "task_requests"), 2);
    assert_eq!(count(&env.db, "request_dedup"), 1);
    let dedup = env
        .db
        .read_json("SELECT request_id FROM request_dedup", &[])
        .unwrap();
    assert_eq!(
        dedup[0]["request_id"].as_str(),
        Some(fresh.request_id.as_str())
    );
    assert_eq!(executor.calls(), 2);
}

#[test]
fn idempotency_survives_restart_with_dpapi_protected_key() {
    let mut env = TempEnv::new("idem-restart");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor1 = Arc::new(ScriptedExecutor::new(vec![started_success()]));
    let (_pkg, reg) = register_task(&env, "idem-restart", TaskPolicy::default());
    let principal = Principal::user("alice");
    let receipt = {
        let service = env.service(components(
            clock.clone(),
            authorizer.clone(),
            executor1.clone(),
        ));
        let receipt = service
            .submit(
                SubmitRequest::new(&reg, principal.clone())
                    .with_input("name", json!("restart"))
                    .with_input("count", json!(2))
                    .with_idempotency_key("restart-key"),
            )
            .unwrap();
        let exec_id = receipt.execution_id.clone().unwrap();
        wait_for_execution(&service, &exec_id, |s| {
            s.status == ExecutionState::Succeeded
        });
        receipt
    };
    assert!(env.key_path.exists());
    drop(executor1);
    env.reopen_db();
    let executor2 = Arc::new(ScriptedExecutor::new(vec![]));
    let service2 = env.service(components(clock, authorizer, executor2.clone()));
    let mut equivalent = Map::new();
    equivalent.insert("count".into(), json!(2));
    equivalent.insert("name".into(), json!("restart"));
    let replay = service2
        .submit(
            SubmitRequest::new(&reg, principal.clone())
                .with_inputs(equivalent)
                .with_idempotency_key("restart-key"),
        )
        .unwrap();
    assert_eq!(replay, receipt);
    assert_eq!(count(&env.db, "task_requests"), 1);
    assert_eq!(count(&env.db, "request_dedup"), 1);
    assert_eq!(count(&env.db, "executions"), 1);
    assert_eq!(count(&env.db, "attempts"), 1);
    assert_eq!(executor2.calls(), 0);

    let conflict = service2
        .submit(
            SubmitRequest::new(&reg, principal)
                .with_input("name", json!("changed"))
                .with_idempotency_key("restart-key"),
        )
        .unwrap_err();
    assert_eq!(conflict.code, TaskErrorCode::Conflict);
    assert_eq!(count(&env.db, "task_requests"), 1);
}

struct FailingProtector;

impl SecretProtector for FailingProtector {
    fn protect(&self, _plaintext: &[u8]) -> Result<Vec<u8>, CredentialError> {
        Err(CredentialError::Protect("dpapi unavailable".into()))
    }

    fn unprotect(&self, _ciphertext: &[u8]) -> Result<Vec<u8>, CredentialError> {
        Err(CredentialError::Unprotect("dpapi unavailable".into()))
    }
}

#[test]
fn unavailable_key_store_rejects_keyed_admission_and_replay_without_bypassing_dedup() {
    let env = TempEnv::new("idem-unavailable");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![
        started_success(),
        started_success(),
    ]));
    let (_pkg, reg) = register_task(&env, "idem-unavailable", TaskPolicy::default());
    let principal = Principal::user("alice");

    // Key unavailable at first admission: keyed submit is rejected, no
    // request, execution or dedup row is created.
    let failing_store = Arc::new(RequestKeyStore::with_protector(
        &env.key_path,
        Arc::new(FailingProtector),
    ));
    let degraded = env.service_with_key_store(
        failing_store.clone(),
        components(clock.clone(), authorizer.clone(), executor.clone()),
    );
    let error = degraded
        .submit(SubmitRequest::new(&reg, principal.clone()).with_idempotency_key("unavailable-key"))
        .unwrap_err();
    assert_eq!(error.code, TaskErrorCode::IdempotencyUnavailable);
    assert_eq!(count(&env.db, "task_requests"), 0);
    assert_eq!(count(&env.db, "request_dedup"), 0);
    assert_eq!(executor.calls(), 0);
    assert!(!env.key_path.exists());

    // Unkeyed submissions do not depend on the key.
    let unkeyed = degraded
        .submit(SubmitRequest::new(&reg, principal.clone()))
        .unwrap();
    assert_eq!(unkeyed.outcome, RequestOutcome::Started);
    let unkeyed_exec = unkeyed.execution_id.clone().unwrap();
    wait_for_execution(&degraded, &unkeyed_exec, |s| {
        s.status == ExecutionState::Succeeded
    });

    // Admit with a working key store, then simulate a restart where DPAPI
    // is unavailable: replay must be rejected instead of bypassing dedup.
    let working = env.service(components(
        clock.clone(),
        authorizer.clone(),
        executor.clone(),
    ));
    let receipt = working
        .submit(SubmitRequest::new(&reg, principal.clone()).with_idempotency_key("replay-key"))
        .unwrap();
    let receipt_exec = receipt.execution_id.clone().unwrap();
    wait_for_execution(&working, &receipt_exec, |s| {
        s.status == ExecutionState::Succeeded
    });
    assert!(env.key_path.exists());
    let calls_before = executor.calls();
    let requests_before = count(&env.db, "task_requests");
    let dedup_before = count(&env.db, "request_dedup");

    let degraded_replay = env.service_with_key_store(
        failing_store,
        components(clock.clone(), authorizer.clone(), executor.clone()),
    );
    let error = degraded_replay
        .submit(SubmitRequest::new(&reg, principal.clone()).with_idempotency_key("replay-key"))
        .unwrap_err();
    assert_eq!(error.code, TaskErrorCode::IdempotencyUnavailable);
    assert_eq!(count(&env.db, "task_requests"), requests_before);
    assert_eq!(count(&env.db, "request_dedup"), dedup_before);
    assert_eq!(executor.calls(), calls_before);

    // Corrupting the protected key file also fails closed.
    fs::write(&env.key_path, b"corrupted-key-material").unwrap();
    let corrupt_service = env.service(components(clock, authorizer, executor.clone()));
    let error = corrupt_service
        .submit(SubmitRequest::new(&reg, principal).with_idempotency_key("replay-key"))
        .unwrap_err();
    assert_eq!(error.code, TaskErrorCode::IdempotencyUnavailable);
    assert_eq!(count(&env.db, "task_requests"), requests_before);
    assert_eq!(executor.calls(), calls_before);
}

#[test]
fn concurrent_duplicate_submissions_commit_once() {
    let env = TempEnv::new("idem-concurrent");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![started_success()]));
    let (_pkg, reg) = register_task(&env, "idem-concurrent", TaskPolicy::default());
    let service = env.service(components(clock, authorizer, executor.clone()));
    let barrier = Arc::new(Barrier::new(8));

    let results: Vec<Result<RequestReceipt, TaskError>> = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..8 {
            let barrier = barrier.clone();
            let service = &service;
            let reg = reg.clone();
            handles.push(scope.spawn(move || {
                barrier.wait();
                service.submit(
                    SubmitRequest::new(&reg, Principal::user("alice"))
                        .with_input("name", json!("concurrent"))
                        .with_idempotency_key("concurrent-key"),
                )
            }));
        }
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });

    let first = results[0].clone().expect("first submit");
    assert_eq!(first.outcome, RequestOutcome::Started);
    for result in &results {
        assert_eq!(result.as_ref().unwrap(), &first);
    }
    assert_eq!(count(&env.db, "task_requests"), 1);
    assert_eq!(count(&env.db, "request_dedup"), 1);
    assert_eq!(count(&env.db, "executions"), 1);
    let exec_id = first.execution_id.clone().unwrap();
    wait_for_execution(&service, &exec_id, |s| {
        s.status == ExecutionState::Succeeded
    });
    assert_eq!(count(&env.db, "attempts"), 1);
    assert_eq!(executor.calls(), 1);
}

#[test]
fn secret_inputs_stay_in_memory_only_are_passed_in_context_and_cleared() {
    let env = TempEnv::new("secret");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block]));
    let (_pkg, reg) = register_task(&env, "secret", policy(OverlapPolicy::QueueOne, 0, 30));
    let service = env.service(components(clock, authorizer, executor.clone()));
    let secret = "TopSecret-Value-9f3a";
    let queued_secret = "QueuedSecret-Value-77b1";

    let first = service
        .submit(
            SubmitRequest::new(&reg, Principal::user("alice"))
                .with_input("name", json!("visible"))
                .with_input("secretToken", json!(secret)),
        )
        .unwrap();
    let first_exec = first.execution_id.clone().unwrap();
    executor.wait_entered(1);
    assert!(service.has_frozen_input(&first_exec));

    let jobs = executor.jobs();
    assert_eq!(jobs.len(), 1);
    assert!(jobs[0].context_json.contains(secret));
    assert!(jobs[0].context_file.exists());
    let context_text = fs::read_to_string(&jobs[0].context_file).unwrap();
    assert!(context_text.contains(secret));

    assert!(!db_contains(&env.db, secret));
    let digest_row = env
        .db
        .read_json(
            "SELECT inputs_digest FROM task_requests WHERE id = ?1",
            &[&first.request_id],
        )
        .unwrap();
    let digest = digest_row[0]["inputs_digest"].as_str().unwrap();
    assert!(digest.contains("secretToken"));
    assert!(!digest.contains(secret));
    assert!(!digest.contains("visible"));

    let queued = service
        .submit(
            SubmitRequest::new(&reg, Principal::user("alice"))
                .with_input("secretToken", json!(queued_secret)),
        )
        .unwrap();
    assert_eq!(queued.outcome, RequestOutcome::Queued);
    assert!(service.has_frozen_input(&queued.request_id));
    assert_eq!(executor.calls(), 1);
    assert!(!db_contains(&env.db, queued_secret));

    let cancelled = service.cancel_request(&queued.request_id).unwrap();
    assert_eq!(cancelled.status, RequestStatus::Cancelled);
    assert!(!service.has_frozen_input(&queued.request_id));
    assert!(!db_contains(&env.db, queued_secret));

    executor.release(&first_exec, 1, ExecutorOutcome::Exited { exit_code: 0 });
    wait_for_execution(&service, &first_exec, |s| {
        s.status == ExecutionState::Succeeded
    });
    assert!(!service.has_frozen_input(&first_exec));
    assert!(!jobs[0].context_file.exists());
    assert!(!jobs[0].run_dir.exists());
    assert_eq!(service.frozen_input_count(), 0);
    assert!(!db_contains(&env.db, secret));

    // Raw SQLite files never held either secret value.
    let db_files = [
        env.db_path.clone(),
        PathBuf::from(format!("{}-wal", env.db_path.display())),
        PathBuf::from(format!("{}-shm", env.db_path.display())),
    ];
    assert!(!raw_files_contain(&db_files, secret));
    assert!(!raw_files_contain(&db_files, queued_secret));
}
