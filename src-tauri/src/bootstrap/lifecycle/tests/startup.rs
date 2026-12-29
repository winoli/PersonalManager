use crate::application::registration_service::ServicePolicy;
use crate::bootstrap::lifecycle::{Lifecycle, StartupOutcome};
use crate::infrastructure::db::Database;
use std::fs;
use std::sync::Arc;

use super::common::*;
// -- Startup recovery ----------------------------------------------------

#[test]
fn startup_repairs_interrupted_tasks_services_queues_and_scrubs_contexts() {
    let root = TempRoot::new("recovery");
    let data_dir = root.data_dir();
    fs::create_dir_all(&data_dir).unwrap();
    let task_pkg = TempPackage::task("recovery-task");
    let service_pkg = TempPackage::service("recovery-service");
    let (task_registration, task_id, service_def_id);
    {
        let db = Database::open_file(&data_dir.join("app.db")).unwrap();
        let (reg, def) = register_task(&db, &task_pkg, task_policy("queue_one", 0, 30));
        task_registration = reg;
        task_id = def;
        register_service(&db, &service_pkg, ServicePolicy::default());
        service_def_id = rows(&db, "SELECT id FROM service_definitions LIMIT 1")[0]["id"]
            .as_str()
            .unwrap()
            .to_string();
    }
    // Build the interrupted fixture in one write transaction.
    {
        let db = Database::open_file(&data_dir.join("app.db")).unwrap();
        let now = "2026-01-01T00:00:00.000Z";
        db.with_write_txn(|tx| {
            // queued request
            tx.execute(
                "INSERT INTO task_requests
                     (id, registration_id, trigger_type, principal_type, principal_id,
                      package_generation, scheduled_at, inputs_digest, outcome, status,
                      reason, execution_id, created_at, updated_at)
                 VALUES ('req-queued', ?1, 'manual', 'user', 'alice', 1, NULL, NULL,
                         'queued', 'queued', NULL, NULL, ?2, ?2)",
                rusqlite::params![task_registration, now],
            )?;
            // running execution + starting attempt + request link
            tx.execute(
                "INSERT INTO task_requests
                     (id, registration_id, trigger_type, principal_type, principal_id,
                      package_generation, scheduled_at, inputs_digest, outcome, status,
                      reason, execution_id, created_at, updated_at)
                 VALUES ('req-run', ?1, 'manual', 'user', 'alice', 1, NULL, NULL,
                         'started', 'started', NULL, NULL, ?2, ?2)",
                rusqlite::params![task_registration, now],
            )?;
            tx.execute(
                "INSERT INTO executions
                     (id, task_id, request_id, state, attempt_count, started_at,
                      finished_at, next_retry_at, exit_code, failure_reason, summary,
                      created_at, updated_at)
                 VALUES ('exec-run', ?1, 'req-run', 'running', 1, ?2, NULL, NULL,
                         NULL, NULL, NULL, ?2, ?2)",
                rusqlite::params![task_id, now],
            )?;
            tx.execute(
                "UPDATE task_requests SET execution_id = 'exec-run' WHERE id = 'req-run'",
                [],
            )?;
            tx.execute(
                "INSERT INTO attempts
                     (id, execution_id, attempt_no, state, exit_code, failure_reason,
                      started_at, finished_at, log_path, summary, created_at, updated_at)
                 VALUES ('attempt-1', 'exec-run', 1, 'running', NULL, NULL, ?1,
                         NULL, NULL, NULL, ?1, ?1)",
                rusqlite::params![now],
            )?;
            // waiting retry execution
            tx.execute(
                "INSERT INTO task_requests
                     (id, registration_id, trigger_type, principal_type, principal_id,
                      package_generation, scheduled_at, inputs_digest, outcome, status,
                      reason, execution_id, created_at, updated_at)
                 VALUES ('req-retry', ?1, 'manual', 'user', 'alice', 1, NULL, NULL,
                         'started', 'started', NULL, NULL, ?2, ?2)",
                rusqlite::params![task_registration, now],
            )?;
            tx.execute(
                "INSERT INTO executions
                     (id, task_id, request_id, state, attempt_count, started_at,
                      finished_at, next_retry_at, exit_code, failure_reason, summary,
                      created_at, updated_at)
                 VALUES ('exec-retry', ?1, 'req-retry', 'waiting_retry', 1, ?2, NULL,
                         '2026-01-01T00:01:00.000Z', 1, 'non_zero_exit', NULL, ?2, ?2)",
                rusqlite::params![task_id, now],
            )?;
            tx.execute(
                "UPDATE task_requests SET execution_id = 'exec-retry'
                 WHERE id = 'req-retry'",
                [],
            )?;
            // waiting_restart service session + chain
            tx.execute(
                "INSERT INTO recovery_chains
                     (id, service_id, restart_attempt, restart_budget_used,
                      next_restart_at, state, created_at, updated_at)
                 VALUES ('chain-wait', ?1, 1, 1, '2026-01-01T00:05:00.000Z',
                         'waiting_restart', ?2, ?2)",
                rusqlite::params![service_def_id, now],
            )?;
            tx.execute(
                "INSERT INTO service_sessions
                     (id, service_id, recovery_chain_id, trigger_type, caller_id, state,
                      pid, started_at, ready_at, finished_at, exit_code,
                      ready_addresses_json, log_path, summary, created_at, updated_at)
                 VALUES ('sess-wait', ?1, 'chain-wait', 'manual', NULL, 'waiting_restart',
                         999, ?2, NULL, NULL, 1, NULL, NULL, NULL, ?2, ?2)",
                rusqlite::params![service_def_id, now],
            )?;
            Ok(())
        })
        .unwrap();
    }
    // Run directories with context files (active + orphan).
    for id in ["exec-run", "exec-retry", "orphan"] {
        let run_dir = data_dir.join("runs").join(id);
        fs::create_dir_all(&run_dir).unwrap();
        fs::write(run_dir.join("context.json"), b"secret-context-bytes").unwrap();
    }

    let clock = Arc::new(TestClock::new(t0()));
    let sink = FakeSink::new();
    let executor = ScriptedExecutor::new();
    let factory = FakeServiceFactory::new();
    let bus = Arc::new(InstanceBus::default());
    let comps = components(
        clock.clone(),
        Arc::new(FakeSingleInstance::new(bus)),
        sink,
        executor,
        factory,
        &data_dir,
    );
    let outcome = Lifecycle::start(quiet_config(&data_dir), comps, None).unwrap();
    let lifecycle = match outcome {
        StartupOutcome::Started(lifecycle) => lifecycle,
        other => panic!("expected started, got {other:?}"),
    };
    let report = lifecycle.startup_report();
    assert_eq!(report.repaired_executions, 2);
    assert_eq!(report.repaired_attempts, 1);
    assert_eq!(report.cancelled_queued_requests, 1);
    assert_eq!(report.repaired_service_sessions, 1);
    assert_eq!(report.cancelled_recovery_chains, 1);
    assert_eq!(report.scrubbed_runs, 3);

    let db = lifecycle.database();
    let executions = rows(&db, "SELECT * FROM executions ORDER BY id");
    for row in &executions {
        assert_eq!(text(row, "state"), "interrupted");
        assert_eq!(text(row, "failure_reason"), "client_interrupted");
        assert!(row["finished_at"].as_str().is_some());
        assert!(row["next_retry_at"].is_null());
    }
    let attempts = rows(&db, "SELECT * FROM attempts");
    assert_eq!(text(&attempts[0], "state"), "interrupted");
    assert_eq!(text(&attempts[0], "failure_reason"), "client_interrupted");
    assert!(attempts[0]["finished_at"].as_str().is_some());
    let queued = rows(&db, "SELECT * FROM task_requests WHERE id = 'req-queued'");
    assert_eq!(text(&queued[0], "status"), "cancelled");
    assert_eq!(text(&queued[0], "reason"), "recovery");
    assert_eq!(text(&queued[0], "outcome"), "queued");
    assert!(queued[0]["execution_id"].is_null());
    let sessions = rows(&db, "SELECT * FROM service_sessions");
    assert_eq!(text(&sessions[0], "state"), "stopped");
    assert_eq!(text(&sessions[0], "summary"), "client_interrupted");
    assert!(sessions[0]["finished_at"].as_str().is_some());
    let chains = rows(&db, "SELECT * FROM recovery_chains");
    assert_eq!(text(&chains[0], "state"), "cancelled");
    assert!(chains[0]["next_restart_at"].is_null());
    let kinds = activity_kinds(&db);
    assert!(kinds.contains(&"execution_interrupted".to_string()));
    assert!(kinds.contains(&"request_cancelled".to_string()));
    assert!(kinds.contains(&"service_interrupted".to_string()));
    assert!(kinds.contains(&"recovery_chain_cancelled".to_string()));
    for id in ["exec-run", "exec-retry", "orphan"] {
        assert!(
            !data_dir.join("runs").join(id).exists(),
            "run directory {id} must be scrubbed"
        );
    }
    assert_eq!(count(&db, "service_sessions"), 1);
    // service_id is preserved in the interrupted session row
    assert_eq!(text(&sessions[0], "service_id"), service_def_id);
    lifecycle.shutdown().unwrap();
}

// -- Revalidation, auto-start and scheduler ------------------------------

#[test]
fn startup_revalidates_packages_and_auto_starts_only_trusted_services() {
    let root = TempRoot::new("revalidate");
    let data_dir = root.data_dir();
    fs::create_dir_all(&data_dir).unwrap();
    let valid_pkg = TempPackage::service("auto-valid");
    let invalid_pkg = TempPackage::service("auto-invalid");
    let valid_id;
    let invalid_id;
    {
        let db = Database::open_file(&data_dir.join("app.db")).unwrap();
        valid_id = register_service(&db, &valid_pkg, auto_start_service_policy());
        invalid_id = register_service(&db, &invalid_pkg, auto_start_service_policy());
    }
    invalid_pkg.corrupt_manifest();

    let clock = Arc::new(TestClock::new(t0()));
    let sink = FakeSink::new();
    let executor = ScriptedExecutor::new();
    let factory = FakeServiceFactory::new();
    let bus = Arc::new(InstanceBus::default());
    let comps = components(
        clock.clone(),
        Arc::new(FakeSingleInstance::new(bus)),
        sink,
        executor,
        factory.clone(),
        &data_dir,
    );
    let outcome = Lifecycle::start(quiet_config(&data_dir), comps, None).unwrap();
    let lifecycle = match outcome {
        StartupOutcome::Started(lifecycle) => lifecycle,
        other => panic!("expected started, got {other:?}"),
    };
    let report = lifecycle.startup_report();
    assert_eq!(report.revalidation.checked, 2);
    assert_eq!(report.revalidation.ok, 1);
    assert_eq!(report.revalidation.failed.len(), 1);
    assert_eq!(report.revalidation.failed[0].registration_id, invalid_id);
    assert_eq!(report.auto_started_services, vec![valid_id.clone()]);
    assert!(report.auto_start_failures.is_empty());

    let db = lifecycle.database();
    let invalid_row = rows(
        &db,
        &format!("SELECT available FROM registered_scripts WHERE id = '{invalid_id}'"),
    );
    assert_eq!(invalid_row[0]["available"].as_i64(), Some(0));
    assert!(activity_kinds(&db).contains(&"registration_validation_failed".to_string()));
    let sessions = rows(&db, "SELECT * FROM service_sessions ORDER BY rowid");
    assert_eq!(sessions.len(), 1);
    assert_eq!(text(&sessions[0], "trigger_type"), "auto-start");
    assert_eq!(text(&sessions[0], "state"), "starting");
    let chain = rows(&db, "SELECT * FROM recovery_chains");
    assert_eq!(chain.len(), 1);
    assert_eq!(text(&chain[0], "state"), "active");
    assert_eq!(chain[0]["restart_attempt"].as_i64(), Some(0));
    assert_eq!(factory.processes.lock().unwrap().len(), 1);
    lifecycle.shutdown().unwrap();
}
