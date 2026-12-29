use super::*;

// -- Quality-review fixes: memory snapshot publication races -------------

fn install_submit_gate(service: &TaskService) -> (Receiver<()>, Sender<()>) {
    let (at_tx, at_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let _ = at_tx.send(());
        let _ = release_rx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .recv();
    });
    *service
        .inner
        .hooks
        .submit_after_commit
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(hook);
    (at_rx, release_tx)
}

fn install_dequeue_gate(service: &TaskService) -> (Receiver<()>, Sender<()>) {
    let (at_tx, at_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let _ = at_tx.send(());
        let _ = release_rx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .recv();
    });
    *service
        .inner
        .hooks
        .dequeue_after_commit
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(hook);
    (at_rx, release_tx)
}

#[test]
fn queued_cancel_during_submit_commit_cannot_republish_a_stale_snapshot() {
    let env = TempEnv::new("race-submit-cancel");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block]));
    let (_pkg, reg) = register_task(
        &env,
        "race-submit-cancel",
        policy(OverlapPolicy::QueueOne, 0, 30),
    );
    let service = env.service(components(clock, authorizer, executor.clone()));
    let active = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    let active_exec = active.execution_id.clone().unwrap();
    executor.wait_entered(1);

    let (at_rx, release_tx) = install_submit_gate(&service);
    let submit_service = service.clone();
    let submit_reg = reg.clone();
    let submit_handle = std::thread::spawn(move || {
        submit_service.submit(
            SubmitRequest::new(&submit_reg, Principal::user("alice"))
                .with_input("name", json!("queued-race")),
        )
    });
    at_rx
        .recv_timeout(TestDuration::from_secs(5))
        .expect("submit reached commit gate");
    let queued_id: String = env
        .db
        .read_json("SELECT id FROM task_requests WHERE status = 'queued'", &[])
        .unwrap()[0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let cancel_service = service.clone();
    let cancel_id = queued_id.clone();
    let (cancel_done_tx, cancel_done_rx) = std::sync::mpsc::channel::<()>();
    let cancel_handle = std::thread::spawn(move || {
        let result = cancel_service.cancel_request(&cancel_id);
        let _ = cancel_done_tx.send(());
        result
    });
    // On the buggy order the target lock was already released, so the
    // cancellation completes while submit is paused before publication.
    // Fixed order keeps the target lock through publication, so the cancel
    // thread waits and clears the snapshot after publication instead.
    let _completed_before_release = cancel_done_rx
        .recv_timeout(TestDuration::from_millis(250))
        .is_ok();
    release_tx.send(()).unwrap();

    let receipt = submit_handle.join().unwrap().unwrap();
    let cancel_result = cancel_handle.join().unwrap().unwrap();
    assert_eq!(receipt.request_id, queued_id);
    assert_eq!(cancel_result.status, RequestStatus::Cancelled);
    let view = service.get_request(&receipt.request_id).unwrap().unwrap();
    assert_eq!(view.status, RequestStatus::Cancelled);
    assert!(
        !service.has_frozen_input(&receipt.request_id),
        "cancelled queued request must not regain a frozen snapshot"
    );
    assert!(
        !service
            .inner
            .queued
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(&receipt.request_id),
        "cancelled queued request must not regain a queued snapshot"
    );

    executor.release(&active_exec, 1, ExecutorOutcome::Exited { exit_code: 0 });
    wait_for_execution(&service, &active_exec, |s| {
        s.status == ExecutionState::Succeeded
    });
    assert_eq!(count(&env.db, "executions"), 1);
    assert_eq!(count(&env.db, "attempts"), 1);
    assert_eq!(service.frozen_input_count(), 0);
    assert!(service
        .inner
        .queued
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .is_empty());
}

#[test]
fn queued_replacement_and_stop_all_during_submit_commit_leave_no_snapshot() {
    let env = TempEnv::new("race-submit-replace");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block]));
    let (_pkg, reg) = register_task(
        &env,
        "race-submit-replace",
        policy(OverlapPolicy::QueueOne, 0, 30),
    );
    let service = env.service(components(clock, authorizer, executor.clone()));
    let active = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    let active_exec = active.execution_id.clone().unwrap();
    executor.wait_entered(1);
    let old = service
        .submit(
            SubmitRequest::new(&reg, Principal::user("alice"))
                .with_input("name", json!("old-queued")),
        )
        .unwrap();
    assert_eq!(old.outcome, RequestOutcome::Queued);
    assert!(service.has_frozen_input(&old.request_id));

    let (at_rx, release_tx) = install_submit_gate(&service);
    let submit_service = service.clone();
    let submit_reg = reg.clone();
    let submit_handle = std::thread::spawn(move || {
        submit_service.submit(
            SubmitRequest::new(&submit_reg, Principal::user("alice"))
                .with_input("name", json!("new-replacement")),
        )
    });
    at_rx
        .recv_timeout(TestDuration::from_secs(5))
        .expect("replacement submit reached commit gate");
    let new_id: String = env
        .db
        .read_json("SELECT id FROM task_requests WHERE status = 'queued'", &[])
        .unwrap()[0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let stop_service = service.clone();
    let stop_reg = reg.clone();
    let (stop_done_tx, stop_done_rx) = std::sync::mpsc::channel::<()>();
    let stop_handle = std::thread::spawn(move || {
        let result = stop_service.stop_all_for_registration(&stop_reg);
        let _ = stop_done_tx.send(());
        result
    });
    let _completed_before_release = stop_done_rx
        .recv_timeout(TestDuration::from_millis(300))
        .is_ok();
    release_tx.send(()).unwrap();

    let receipt = submit_handle.join().unwrap().unwrap();
    let stopped = stop_handle.join().unwrap().unwrap();
    assert_eq!(receipt.request_id, new_id);
    assert_eq!(stopped.len(), 1);
    assert_eq!(
        service
            .get_request(&old.request_id)
            .unwrap()
            .unwrap()
            .status,
        RequestStatus::Replaced
    );
    let new_view = service.get_request(&receipt.request_id).unwrap().unwrap();
    assert_eq!(new_view.status, RequestStatus::Cancelled);
    assert_eq!(new_view.reason, Some(RequestReason::User));
    assert!(!service.has_frozen_input(&old.request_id));
    assert!(!service.has_frozen_input(&receipt.request_id));
    assert!(service
        .inner
        .queued
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .is_empty());

    let active_final = wait_for_execution(&service, &active_exec, |s| s.status.is_terminal());
    assert_eq!(active_final.status, ExecutionState::Cancelled);
    assert_eq!(count(&env.db, "executions"), 1);
    assert_eq!(count(&env.db, "attempts"), 1);
    assert_eq!(executor.calls(), 1);
    assert_eq!(service.frozen_input_count(), 0);
}

#[test]
fn first_launch_stop_all_during_submit_commit_leaves_no_snapshot_or_orphan_attempt() {
    let env = TempEnv::new("race-first-launch");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block]));
    let (_pkg, reg) = register_task(&env, "race-first-launch", TaskPolicy::default());
    let service = env.service(components(clock, authorizer, executor.clone()));

    let (at_rx, release_tx) = install_submit_gate(&service);
    let submit_service = service.clone();
    let submit_reg = reg.clone();
    let submit_handle = std::thread::spawn(move || {
        submit_service.submit(SubmitRequest::new(&submit_reg, Principal::user("alice")))
    });
    at_rx
        .recv_timeout(TestDuration::from_secs(5))
        .expect("first submit reached commit gate");

    let stop_service = service.clone();
    let stop_reg = reg.clone();
    let (stop_done_tx, stop_done_rx) = std::sync::mpsc::channel::<()>();
    let stop_handle = std::thread::spawn(move || {
        let result = stop_service.stop_all_for_registration(&stop_reg);
        let _ = stop_done_tx.send(());
        result
    });
    let _completed_before_release = stop_done_rx
        .recv_timeout(TestDuration::from_millis(300))
        .is_ok();
    release_tx.send(()).unwrap();

    let receipt = submit_handle.join().unwrap().unwrap();
    let stopped = stop_handle.join().unwrap().unwrap();
    let exec_id = receipt.execution_id.clone().expect("started receipt");
    assert!(stopped.is_empty() || stopped[0].execution_id == exec_id);
    let final_snap = wait_for_execution(&service, &exec_id, |s| s.status.is_terminal());
    assert_eq!(final_snap.status, ExecutionState::Cancelled);
    assert!(
        !service.has_frozen_input(&exec_id),
        "terminal first execution must not retain a frozen snapshot"
    );
    assert!(service
        .inner
        .queued
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .is_empty());
    let attempts = env
        .db
        .read_json(
            "SELECT state FROM attempts WHERE execution_id = ?1",
            &[&exec_id],
        )
        .unwrap();
    assert!(
        attempts.len() <= 1,
        "at most the pre-stop attempt may exist"
    );
    for attempt in &attempts {
        assert!(
            matches!(
                attempt["state"].as_str(),
                Some("cancelled") | Some("interrupted")
            ),
            "no orphan running/succeeded attempt may survive a pre-stop: {attempts:?}"
        );
    }
    let request_view = service.get_request(&receipt.request_id).unwrap().unwrap();
    assert_eq!(request_view.status, RequestStatus::Started);
    assert_eq!(request_view.execution_id.as_deref(), Some(exec_id.as_str()));
    assert_eq!(service.frozen_input_count(), 0);
}

#[test]
fn dequeue_stop_race_never_leaves_snapshot_or_starts_after_terminal() {
    let env = TempEnv::new("race-dequeue-stop");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block]));
    let (_pkg, reg) = register_task(
        &env,
        "race-dequeue-stop",
        policy(OverlapPolicy::QueueOne, 0, 30),
    );
    let service = env.service(components(clock, authorizer, executor.clone()));
    let first = service
        .submit(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    let first_exec = first.execution_id.clone().unwrap();
    executor.wait_entered(1);
    let queued = service
        .submit(
            SubmitRequest::new(&reg, Principal::user("alice"))
                .with_input("name", json!("queued-dequeue-race")),
        )
        .unwrap();
    assert_eq!(queued.outcome, RequestOutcome::Queued);
    assert!(service.has_frozen_input(&queued.request_id));

    let (at_rx, release_tx) = install_dequeue_gate(&service);
    executor.release(&first_exec, 1, ExecutorOutcome::Exited { exit_code: 0 });
    at_rx
        .recv_timeout(TestDuration::from_secs(5))
        .expect("dequeue reached commit gate");

    // Dequeue committed queued -> started + created Execution, but has not
    // published the frozen snapshot yet. Stop that Execution first.
    let rows = env
        .db
        .read_json(
            "SELECT e.id AS id FROM executions e
                 JOIN task_definitions t ON t.id = e.task_id
                 WHERE t.registration_id = ?1 AND e.state = 'starting'",
            &[&reg],
        )
        .unwrap();
    assert_eq!(rows.len(), 1);
    let queued_exec = rows[0]["id"].as_str().unwrap().to_string();
    let stop_service = service.clone();
    let stop_exec = queued_exec.clone();
    let stop_handle = std::thread::spawn(move || stop_service.stop_execution(&stop_exec));

    let stopped_snap = wait_for_execution(&service, &queued_exec, |s| s.status.is_terminal());
    assert_eq!(stopped_snap.status, ExecutionState::Cancelled);
    assert_eq!(
        service
            .get_request(&queued.request_id)
            .unwrap()
            .unwrap()
            .status,
        RequestStatus::Started
    );
    release_tx.send(()).unwrap();

    let stop_result = stop_handle.join().unwrap().unwrap();
    assert_eq!(stop_result.status, ExecutionState::Cancelled);
    wait_until_condition(
        || {
            !service.has_frozen_input(&queued_exec)
                && !service.has_frozen_input(&queued.request_id)
                && service
                    .inner
                    .queued
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .is_empty()
        },
        "dequeue snapshot cleanup after stop",
        TestDuration::from_secs(3),
    );
    assert_eq!(count(&env.db, "attempts"), 1);
    assert_eq!(executor.calls(), 1);
    assert_eq!(count(&env.db, "executions"), 2);
    assert_eq!(service.frozen_input_count(), 0);
    let view = service.get_request(&queued.request_id).unwrap().unwrap();
    assert_eq!(view.status, RequestStatus::Started);
    assert_eq!(view.execution_id.as_deref(), Some(queued_exec.as_str()));
}
