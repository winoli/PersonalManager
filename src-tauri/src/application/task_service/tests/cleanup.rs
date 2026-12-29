use super::*;

// -- Spec-review fixes B1: unconditional context scrub ------------------

enum FinishMode {
    Release(ExecutorOutcome),
    Stop,
}

fn assert_scrubbed(label: &str, step: Step, mode: FinishMode) {
    let env = TempEnv::new(label);
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![step]));
    let (_pkg, reg) = register_task(&env, label, TaskPolicy::default());
    let service = env.service(components(clock, authorizer, executor.clone()));
    let secret = format!("ScrubSecret-{label}-42");
    let receipt = service
        .submit(
            SubmitRequest::new(&reg, Principal::user("alice"))
                .with_input("secretToken", json!(secret)),
        )
        .unwrap();
    let exec_id = receipt.execution_id.clone().unwrap();
    executor.wait_entered(1);
    let job = executor.jobs().pop().unwrap();
    let original_len = job.context_json.len() as u64;
    assert!(original_len > secret.len() as u64);
    assert!(job.context_file.exists());

    // Observe the eventual overwrite through a hard link to the same file.
    let observe = env.root.join(format!("observe-{label}.bin"));
    fs::hard_link(&job.context_file, &observe).unwrap();

    match mode {
        FinishMode::Release(outcome) => executor.release(&exec_id, 1, outcome),
        FinishMode::Stop => {
            service.stop_execution(&exec_id).unwrap();
        }
    }
    let snapshot = wait_for_execution(&service, &exec_id, |s| s.status.is_terminal());
    assert!(snapshot.status.is_terminal());
    let observed = fs::read(&observe).unwrap();
    assert_eq!(
        observed.len() as u64,
        original_len,
        "{label}: overwrite must keep the original length"
    );
    assert!(
        observed.iter().all(|byte| *byte == 0),
        "{label}: context file was not overwritten with zeros"
    );
    let _ = fs::remove_file(&observe);

    assert!(
        !job.context_file.exists(),
        "{label}: context path must be deleted"
    );
    assert!(
        !job.run_dir.exists(),
        "{label}: run directory must be removed"
    );
    assert!(
        !service.has_frozen_input(&exec_id),
        "{label}: frozen snapshot cleared"
    );
    assert_eq!(service.frozen_input_count(), 0);
    assert!(
        !db_contains(&env.db, &secret),
        "{label}: secret leaked to DB"
    );
}

#[test]
fn context_file_is_overwritten_and_deleted_on_normal_drain() {
    assert_scrubbed(
        "scrub-normal",
        Step::Block,
        FinishMode::Release(ExecutorOutcome::Exited { exit_code: 0 }),
    );
}

#[test]
fn context_file_is_overwritten_and_deleted_on_cancel() {
    assert_scrubbed("scrub-cancel", Step::Block, FinishMode::Stop);
}

#[test]
fn context_file_is_overwritten_and_deleted_on_abnormal_exit_and_timeout() {
    assert_scrubbed(
        "scrub-failed",
        Step::Block,
        FinishMode::Release(ExecutorOutcome::Exited { exit_code: 7 }),
    );
    assert_scrubbed(
        "scrub-timeout",
        Step::Block,
        FinishMode::Release(ExecutorOutcome::TimedOut),
    );
}

#[test]
fn context_file_is_overwritten_and_deleted_on_spawn_failure_rollback() {
    assert_scrubbed(
        "scrub-spawn-fail",
        Step::Block,
        FinishMode::Release(ExecutorOutcome::SpawnFailed {
            message: "spawn failed after context creation".into(),
        }),
    );
}

#[test]
fn context_scrub_uses_original_handle_and_never_overwrites_a_replaced_link_target() {
    let env = TempEnv::new("scrub-link");
    let clock = Arc::new(TestClock::new(t0()));
    let authorizer = Arc::new(TestAuthorizer::new());
    let executor = Arc::new(ScriptedExecutor::new(vec![Step::Block]));
    let (_pkg, reg) = register_task(&env, "scrub-link", TaskPolicy::default());
    let service = env.service(components(clock, authorizer, executor.clone()));
    let secret = "OriginalContextSecret-77";
    let receipt = service
        .submit(
            SubmitRequest::new(&reg, Principal::user("alice"))
                .with_input("secretToken", json!(secret)),
        )
        .unwrap();
    let exec_id = receipt.execution_id.clone().unwrap();
    executor.wait_entered(1);
    let job = executor.jobs().pop().unwrap();
    let original_len = job.context_json.len() as u64;

    // Observe the original file through a hard link, then replace the
    // context path with a hard link to an unrelated victim file.
    let observe = env.root.join("observe-original.bin");
    fs::hard_link(&job.context_file, &observe).unwrap();
    let victim = env.root.join("victim.txt");
    let victim_content = b"VICTIM-DO-NOT-OVERWRITE";
    fs::write(&victim, victim_content).unwrap();
    fs::remove_file(&job.context_file).unwrap();
    fs::hard_link(&victim, &job.context_file).unwrap();

    executor.release(&exec_id, 1, ExecutorOutcome::Exited { exit_code: 0 });
    wait_for_execution(&service, &exec_id, |s| {
        s.status == ExecutionState::Succeeded
    });

    // The original file was overwritten through the retained handle and
    // the link at context.json was removed without touching the victim.
    let observed = fs::read(&observe).unwrap();
    assert_eq!(observed.len() as u64, original_len);
    assert!(observed.iter().all(|byte| *byte == 0));
    assert_eq!(fs::read(&victim).unwrap(), victim_content);
    assert!(!job.context_file.exists());
    assert!(!job.run_dir.exists());
    let _ = fs::remove_file(&observe);
    let _ = fs::remove_file(&victim);
}

#[test]
fn reusable_run_directory_cleanup_overwrites_context_and_reports_failures_without_secrets() {
    let root = std::env::temp_dir().join(format!("pm-scrub-shutdown-{}", Uuid::new_v4()));
    let run_dir = root.join("runs").join(Uuid::new_v4().to_string());
    fs::create_dir_all(&run_dir).unwrap();
    let context_path = run_dir.join("context.json");
    let secret = "ShutdownScrubSecret-9182";
    let content = format!("{{\"token\":\"{secret}\",\"pad\":\"0123456789\"}}");
    fs::write(&context_path, content.as_bytes()).unwrap();
    fs::write(run_dir.join("cancel.requested"), b"{}").unwrap();
    let observe = root.join("observe.bin");
    fs::hard_link(&context_path, &observe).unwrap();

    scrub_and_remove_run_directory(&run_dir).expect("scrub run directory");
    let observed = fs::read(&observe).unwrap();
    assert_eq!(observed.len(), content.len());
    assert!(observed.iter().all(|byte| *byte == 0));
    assert!(!context_path.exists());
    assert!(!run_dir.exists());

    // Uncleanable directory is reported, and the error carries no secret.
    let bad_run = root.join("bad-run");
    fs::create_dir_all(bad_run.join("context.json")).unwrap();
    let error = scrub_and_remove_run_directory(&bad_run).unwrap_err();
    assert!(!error.to_string().contains(secret));
    assert!(!error.message.contains(secret));
    let _ = fs::remove_dir_all(&root);
}
