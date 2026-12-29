use crate::application::registration_service::{
    RegisterRequest, RegistrationService, ServicePolicy,
};
use crate::application::request_repository::Principal;
use crate::application::task_service::SubmitRequest;
use crate::bootstrap::lifecycle::{Lifecycle, StartupOutcome};
use crate::domain::schedule::ScheduleSpec;
use crate::infrastructure::db::Database;
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, Instant};

use super::common::*;
// -- Shutdown ------------------------------------------------------------

#[test]
fn shutdown_refuses_new_tasks_stops_scheduler_cancels_queue_and_waiting_retry() {
    let root = TempRoot::new("shutdown");
    let data_dir = root.data_dir();
    fs::create_dir_all(&data_dir).unwrap();
    let task_a_pkg = TempPackage::task("shutdown-running");
    let task_b_pkg = TempPackage::task("shutdown-retry");
    let reg_a;
    let task_a;
    let reg_b;
    let task_b;
    {
        let db = Database::open_file(&data_dir.join("app.db")).unwrap();
        let (reg, id) = register_task(&db, &task_a_pkg, task_policy("queue_one", 0, 30));
        reg_a = reg;
        task_a = id;
        let (reg, id) = register_task(&db, &task_b_pkg, task_policy("skip", 1, 60));
        reg_b = reg;
        task_b = id;
    }
    let clock = Arc::new(TestClock::new(t0()));
    let sink = FakeSink::new();
    let executor = ScriptedExecutor::new();
    let (a_started_tx, a_started_rx) = mpsc::channel();
    executor.set_behavior(
        &task_a,
        TaskBehavior::WaitCancel {
            started: a_started_tx,
        },
    );
    executor.set_behavior(&task_b, TaskBehavior::ImmediateFailure);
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
    // Schedule a future tick to prove shutdown stops the scheduler.
    let spec = ScheduleSpec::Interval {
        anchor_at: t0(),
        period_secs: 60,
    };
    lifecycle
        .scheduler()
        .put_schedule(&reg_a, &spec, true)
        .unwrap();

    let first = lifecycle
        .submit_task(SubmitRequest::new(&reg_a, Principal::user("alice")))
        .unwrap();
    let queued = lifecycle
        .submit_task(SubmitRequest::new(&reg_a, Principal::user("alice")))
        .unwrap();
    let _ = first;
    a_started_rx
        .recv_timeout(StdDuration::from_secs(2))
        .expect("running task started");
    let retry = lifecycle
        .submit_task(SubmitRequest::new(&reg_b, Principal::user("alice")))
        .unwrap();
    wait_until("waiting retry execution", || {
        let rows = rows(
            &lifecycle.database(),
            "SELECT state FROM executions ORDER BY rowid",
        );
        rows.iter()
            .any(|row| row["state"].as_str() == Some("waiting_retry"))
            .then_some(())
    });

    let started = Instant::now();
    let report = lifecycle.shutdown().unwrap();
    assert!(
        !report.forced,
        "cooperative executor should stop within the deadline"
    );
    assert!(started.elapsed() < StdDuration::from_secs(3));
    assert!(report.tasks_cancelled >= 2);
    let db = lifecycle.database();
    // The queued request is cancelled with shutdown reason and keeps history.
    let queued_rows = rows(
        &db,
        &format!(
            "SELECT * FROM task_requests WHERE id = '{}'",
            queued.request_id
        ),
    );
    assert_eq!(text(&queued_rows[0], "status"), "cancelled");
    assert_eq!(text(&queued_rows[0], "reason"), "shutdown");
    // Waiting retry is cancelled, not resumed later.
    let retry_exec = rows(
        &db,
        &format!(
            "SELECT * FROM executions WHERE request_id = '{}'",
            retry.request_id
        ),
    );
    assert_eq!(text(&retry_exec[0], "state"), "cancelled");
    // Running task is cancelled and its context scrubbed.
    let exec_rows = rows(&db, "SELECT * FROM executions");
    assert!(exec_rows.iter().all(|row| !matches!(
        text(row, "state").as_str(),
        "starting" | "running" | "waiting_retry" | "stopping"
    )));
    let runs = data_dir.join("runs");
    if runs.exists() {
        for entry in fs::read_dir(&runs).unwrap() {
            let entry = entry.unwrap();
            assert!(!entry.path().join("context.json").exists());
        }
    }
    // New tasks are refused after shutdown begins.
    let refused = lifecycle.submit_task(SubmitRequest::new(&reg_a, Principal::user("alice")));
    assert!(refused.is_err());
    // Scheduler is stopped: advancing the clock cannot fire the plan.
    clock.advance_secs(600);
    let tick = lifecycle.run_scheduler_tick().unwrap();
    assert_eq!(tick.fired, 0);
    assert_eq!(count(&db, "task_requests"), 3);
    let scheduled = rows(
        &db,
        "SELECT COUNT(*) AS n FROM task_requests WHERE trigger_type = 'schedule'",
    );
    assert_eq!(scheduled[0]["n"].as_i64(), Some(0));
    assert!(report.notifications_stopped);
}

#[test]
fn shutdown_enforces_global_deadline_then_forces_and_scrubs_contexts() {
    let root = TempRoot::new("shutdown-deadline");
    let data_dir = root.data_dir();
    fs::create_dir_all(&data_dir).unwrap();
    let task_pkg = TempPackage::task("deadline-task");
    let reg;
    let task_id;
    {
        let db = Database::open_file(&data_dir.join("app.db")).unwrap();
        let (r, id) = register_task(&db, &task_pkg, task_policy("skip", 0, 30));
        reg = r;
        task_id = id;
    }
    let clock = Arc::new(TestClock::new(t0()));
    let sink = FakeSink::new();
    let executor = ScriptedExecutor::new();
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    executor.set_behavior(
        &task_id,
        TaskBehavior::BlockIgnoreCancel {
            started: started_tx,
            release: Mutex::new(release_rx),
        },
    );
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
    let config = quiet_config(&data_dir).with_shutdown_deadline(StdDuration::from_millis(200));
    let outcome = Lifecycle::start(config, comps, None).unwrap();
    let lifecycle = match outcome {
        StartupOutcome::Started(lifecycle) => lifecycle,
        other => panic!("expected started, got {other:?}"),
    };
    lifecycle
        .submit_task(SubmitRequest::new(&reg, Principal::user("alice")))
        .unwrap();
    started_rx
        .recv_timeout(StdDuration::from_secs(2))
        .expect("task started");
    wait_until("context exists", || {
        let runs = data_dir.join("runs");
        if !runs.exists() {
            return None;
        }
        let has_context = fs::read_dir(&runs)
            .ok()?
            .filter_map(|entry| entry.ok())
            .any(|entry| entry.path().join("context.json").exists());
        has_context.then_some(())
    });
    let started = Instant::now();
    let report = lifecycle.shutdown().unwrap();
    let elapsed = started.elapsed();
    assert!(
        elapsed < StdDuration::from_secs(2),
        "global shutdown deadline must be enforced; took {elapsed:?}"
    );
    assert!(
        report.forced,
        "uncooperative task must mark forced shutdown"
    );
    assert!(report.notifications_stopped);
    assert!(
        report.scrubbed_runs >= 1,
        "late context directories must be scrubbed"
    );
    let runs = data_dir.join("runs");
    if runs.exists() {
        for entry in fs::read_dir(&runs).unwrap() {
            let entry = entry.unwrap();
            assert!(
                !entry.path().join("context.json").exists(),
                "context must be gone after forced cleanup"
            );
        }
    }
    // Release the blocked fixture so the worker can finish and clean up.
    release_tx.send(()).unwrap();
    wait_until("execution reaches terminal after release", || {
        let rows = rows(&lifecycle.database(), "SELECT state FROM executions");
        rows.iter()
            .all(|row| {
                matches!(
                    row["state"].as_str(),
                    Some("succeeded")
                        | Some("failed")
                        | Some("timed_out")
                        | Some("cancelled")
                        | Some("interrupted")
                )
            })
            .then_some(())
    });
    assert!(lifecycle
        .submit_task(SubmitRequest::new(&reg, Principal::user("alice")))
        .is_err());
}

#[test]
fn lifecycle_shutdown_covers_service_pending_exit_race_fix() {
    let root = TempRoot::new("service-pending-exit");
    let data_dir = root.data_dir();
    fs::create_dir_all(&data_dir).unwrap();
    let service_pkg = TempPackage::service("pending-exit");
    let registration_id;
    {
        let db = Database::open_file(&data_dir.join("app.db")).unwrap();
        registration_id = register_service(
            &db,
            &service_pkg,
            ServicePolicy {
                auto_start: true,
                stop_grace_seconds: 300,
                ..ServicePolicy::default()
            },
        );
    }
    let clock = Arc::new(TestClock::new(t0()));
    let sink = FakeSink::new();
    let executor = ScriptedExecutor::new();
    let factory = FakeServiceFactory::new();
    let bus = Arc::new(InstanceBus::default());
    let comps = components(
        clock,
        Arc::new(FakeSingleInstance::new(bus)),
        sink,
        executor,
        factory.clone(),
        &data_dir,
    );
    let config = quiet_config(&data_dir).with_shutdown_deadline(StdDuration::from_millis(150));
    let outcome = Lifecycle::start(config, comps, None).unwrap();
    let lifecycle = match outcome {
        StartupOutcome::Started(lifecycle) => lifecycle,
        other => panic!("expected started, got {other:?}"),
    };
    let db = lifecycle.database();
    let sessions = rows(&db, "SELECT * FROM service_sessions ORDER BY rowid");
    assert_eq!(sessions.len(), 1);
    let session_id = text(&sessions[0], "id");
    let run_dir = data_dir.join("runs").join(&session_id);
    assert!(run_dir.join("context.json").is_file());
    let process = factory.process_for_session(&session_id);
    let (finish_entered_tx, finish_entered_rx) = mpsc::channel();
    let (finish_release_tx, finish_release_rx) = mpsc::channel();
    *process.finish_barrier.lock().unwrap() = Some((finish_entered_tx, finish_release_rx));
    {
        let mut state = process.state.lock().unwrap();
        state.exited = true;
        state.exit_code = 0;
    }
    finish_entered_rx
        .recv_timeout(StdDuration::from_secs(2))
        .expect("service actor blocked in finish");
    let report = lifecycle.shutdown().unwrap();
    assert!(report.forced);
    finish_release_tx.send(()).unwrap();
    wait_until("service pending exit consumed", || {
        let rows = rows(&db, "SELECT * FROM service_sessions ORDER BY rowid");
        let last = rows.last()?;
        let kinds = activity_kinds(&db);
        (text(last, "state") == "stopped"
            && last["exit_code"].as_i64() == Some(0)
            && kinds.iter().any(|kind| kind == "service_stopped"))
        .then_some(())
    });
    let final_row = rows(&db, "SELECT * FROM service_sessions ORDER BY rowid");
    assert_eq!(text(&final_row[0], "state"), "stopped");
    assert_eq!(final_row[0]["exit_code"].as_i64(), Some(0));
    assert!(!run_dir.exists(), "context must be scrubbed");
    assert_eq!(count(&db, "service_sessions"), 1);
    assert_eq!(count(&db, "recovery_chains"), 1);
    assert!(!activity_kinds(&db).contains(&"service_crashed".to_string()));
    let _ = registration_id;
}
struct CancelAwarePluginExecutor {
    started: Mutex<Option<mpsc::Sender<()>>>,
    observed_cancel: AtomicBool,
}

impl crate::application::plugins::PluginActionExecutor for CancelAwarePluginExecutor {
    fn execute(
        &self,
        _job: crate::application::plugins::PluginActionJob,
        control: Arc<crate::application::plugins::PluginActionControl>,
    ) -> Result<
        crate::application::plugins::PluginActionOutcome,
        crate::application::plugins::PluginActionExecError,
    > {
        if let Some(sender) = self.started.lock().unwrap().as_ref() {
            let _ = sender.send(());
        }
        loop {
            if control.is_cancelled() {
                self.observed_cancel.store(true, Ordering::SeqCst);
                return Ok(crate::application::plugins::PluginActionOutcome::exited(0));
            }
            std::thread::sleep(StdDuration::from_millis(5));
        }
    }
}

#[test]
fn shutdown_requests_plugin_action_cancel_before_run_scrubbing() {
    let root = TempRoot::new("plugin-shutdown");
    let data_dir = root.data_dir();
    fs::create_dir_all(&data_dir).unwrap();
    let plugin_pkg = TempPackage::with_manifest(
        "shutdown-plugin",
        serde_json::json!({
            "manifestVersion": 1,
            "protocolVersion": "1.2",
            "id": "pm.test.lifecycle.shutdown-plugin",
            "name": "Shutdown Plugin",
            "version": "1.0.0",
            "kind": "plugin",
            "permissions": ["actions"],
            "actions": [{"id": "act", "label": "Act", "executable": "./run.exe"}],
            "contributions": {
                "sidebarPages": [{
                    "id": "main",
                    "title": "Main",
                    "renderer": "declarative",
                    "actionId": "act"
                }]
            }
        }),
    );
    let plugin_id;
    {
        let db = Database::open_file(&data_dir.join("app.db")).unwrap();
        plugin_id = RegistrationService::new(&db)
            .register(RegisterRequest::new(&plugin_pkg.root).with_trust_confirmed(true))
            .unwrap()
            .id;
    }
    let clock = Arc::new(TestClock::new(t0()));
    let sink = FakeSink::new();
    let executor = ScriptedExecutor::new();
    let factory = FakeServiceFactory::new();
    let bus = Arc::new(InstanceBus::default());
    let (started_tx, started_rx) = mpsc::channel();
    let plugin_executor = Arc::new(CancelAwarePluginExecutor {
        started: Mutex::new(Some(started_tx)),
        observed_cancel: AtomicBool::new(false),
    });
    let comps = components(
        clock,
        Arc::new(FakeSingleInstance::new(bus)),
        sink,
        executor,
        factory,
        &data_dir,
    )
    .with_plugin_action_executor(plugin_executor.clone());
    let lifecycle = match Lifecycle::start(quiet_config(&data_dir), comps, None).unwrap() {
        StartupOutcome::Started(lifecycle) => lifecycle,
        other => panic!("expected started, got {other:?}"),
    };
    let manager = lifecycle.plugin_actions();
    let run = manager
        .start(crate::application::plugins::StartPluginActionRequest::new(
            &plugin_id,
            "act",
            "sidebarPage:main",
        ))
        .unwrap();
    started_rx
        .recv_timeout(StdDuration::from_secs(2))
        .expect("plugin action started");
    let _ = lifecycle.shutdown().unwrap();
    wait_until("plugin action cooperative cancel observed", || {
        plugin_executor
            .observed_cancel
            .load(Ordering::SeqCst)
            .then_some(())
    });
    wait_until("plugin action run cancelled after shutdown", || {
        let view = manager.get_run(&run.id).ok()?;
        (view.state != crate::application::plugins::PluginActionState::Running).then_some(view)
    });
}

fn plugin_package_for_shutdown(label: &str) -> TempPackage {
    TempPackage::with_manifest(
        label,
        serde_json::json!({
            "manifestVersion": 1,
            "protocolVersion": "1.2",
            "id": format!("pm.test.lifecycle.{label}"),
            "name": "Shutdown Plugin",
            "version": "1.0.0",
            "kind": "plugin",
            "permissions": ["actions"],
            "actions": [{"id": "act", "label": "Act", "executable": "./run.exe"}],
            "contributions": {
                "sidebarPages": [{
                    "id": "main",
                    "title": "Main",
                    "renderer": "declarative",
                    "actionId": "act"
                }]
            }
        }),
    )
}

fn start_plugin_lifecycle(
    label: &str,
    deadline: StdDuration,
    plugin_executor: Arc<dyn crate::application::plugins::PluginActionExecutor>,
) -> (TempRoot, TempPackage, Lifecycle, String) {
    let root = TempRoot::new(label);
    let data_dir = root.data_dir();
    fs::create_dir_all(&data_dir).unwrap();
    let plugin_pkg = plugin_package_for_shutdown(label);
    let plugin_id = {
        let db = Database::open_file(&data_dir.join("app.db")).unwrap();
        RegistrationService::new(&db)
            .register(RegisterRequest::new(&plugin_pkg.root).with_trust_confirmed(true))
            .unwrap()
            .id
    };
    let clock = Arc::new(TestClock::new(t0()));
    let sink = FakeSink::new();
    let executor = ScriptedExecutor::new();
    let factory = FakeServiceFactory::new();
    let bus = Arc::new(InstanceBus::default());
    let comps = components(
        clock,
        Arc::new(FakeSingleInstance::new(bus)),
        sink,
        executor,
        factory,
        &data_dir,
    )
    .with_plugin_action_executor(plugin_executor);
    let lifecycle = match Lifecycle::start(
        quiet_config(&data_dir).with_shutdown_deadline(deadline),
        comps,
        None,
    )
    .unwrap()
    {
        StartupOutcome::Started(lifecycle) => lifecycle,
        other => panic!("expected started, got {other:?}"),
    };
    (root, plugin_pkg, lifecycle, plugin_id)
}

struct BlockingPluginExecutor {
    started: Mutex<Option<mpsc::Sender<()>>>,
    release: Mutex<mpsc::Receiver<()>>,
}

impl crate::application::plugins::PluginActionExecutor for BlockingPluginExecutor {
    fn execute(
        &self,
        _job: crate::application::plugins::PluginActionJob,
        _control: Arc<crate::application::plugins::PluginActionControl>,
    ) -> Result<
        crate::application::plugins::PluginActionOutcome,
        crate::application::plugins::PluginActionExecError,
    > {
        if let Some(sender) = self.started.lock().unwrap().as_ref() {
            let _ = sender.send(());
        }
        let release = self.release.lock().unwrap();
        loop {
            match release.try_recv() {
                Ok(()) | Err(mpsc::TryRecvError::Disconnected) => {
                    return Ok(crate::application::plugins::PluginActionOutcome::exited(0));
                }
                Err(mpsc::TryRecvError::Empty) => {
                    std::thread::sleep(StdDuration::from_millis(5));
                }
            }
        }
    }
}

#[test]
fn shutdown_waits_for_active_plugin_action_before_scrubbing_runs() {
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let plugin_executor = Arc::new(BlockingPluginExecutor {
        started: Mutex::new(Some(started_tx)),
        release: Mutex::new(release_rx),
    });
    let (root, _plugin_pkg, lifecycle, plugin_id) =
        start_plugin_lifecycle("plugin-drain", StdDuration::from_secs(5), plugin_executor);
    let manager = lifecycle.plugin_actions();
    let run = manager
        .start(crate::application::plugins::StartPluginActionRequest::new(
            &plugin_id,
            "act",
            "sidebarPage:main",
        ))
        .unwrap();
    started_rx
        .recv_timeout(StdDuration::from_secs(2))
        .expect("plugin action started");
    assert_eq!(manager.active_run_count(), 1);
    let run_context = root
        .data_dir()
        .join("runs")
        .join(&run.id)
        .join("context.json");
    assert!(run_context.is_file(), "run context must exist while active");

    let (done_tx, done_rx) = mpsc::channel();
    let shutdown_lifecycle = lifecycle.clone();
    let shutdown_thread = std::thread::spawn(move || {
        let report = shutdown_lifecycle.shutdown();
        let _ = done_tx.send(report);
    });
    assert!(
        done_rx.recv_timeout(StdDuration::from_millis(150)).is_err(),
        "shutdown must not complete while a plugin action is still active"
    );
    assert!(
        run_context.is_file(),
        "shutdown must not scrub run directories before active plugin actions drain"
    );
    release_tx.send(()).unwrap();
    let report = done_rx
        .recv_timeout(StdDuration::from_secs(5))
        .expect("shutdown completes after the plugin action exits")
        .unwrap();
    let _ = shutdown_thread.join();
    assert!(!report.forced, "cooperative drain must not be forced");
    assert_eq!(manager.active_run_count(), 0);
    assert!(
        !run_context.exists(),
        "run context must be scrubbed at exit"
    );
}

struct ForceAwarePluginExecutor {
    started: Mutex<Option<mpsc::Sender<()>>>,
    force_observed: AtomicBool,
}

impl crate::application::plugins::PluginActionExecutor for ForceAwarePluginExecutor {
    fn execute(
        &self,
        _job: crate::application::plugins::PluginActionJob,
        control: Arc<crate::application::plugins::PluginActionControl>,
    ) -> Result<
        crate::application::plugins::PluginActionOutcome,
        crate::application::plugins::PluginActionExecError,
    > {
        if let Some(sender) = self.started.lock().unwrap().as_ref() {
            let _ = sender.send(());
        }
        let give_up = Instant::now() + StdDuration::from_secs(5);
        loop {
            if control.force_terminate_requested() {
                self.force_observed.store(true, Ordering::SeqCst);
                return Ok(crate::application::plugins::PluginActionOutcome::exited(0));
            }
            if Instant::now() >= give_up {
                return Ok(crate::application::plugins::PluginActionOutcome::exited(0));
            }
            std::thread::sleep(StdDuration::from_millis(5));
        }
    }
}

#[test]
fn shutdown_force_terminates_uncooperative_plugin_action_after_deadline() {
    let (started_tx, started_rx) = mpsc::channel();
    let plugin_executor = Arc::new(ForceAwarePluginExecutor {
        started: Mutex::new(Some(started_tx)),
        force_observed: AtomicBool::new(false),
    });
    let (root, _plugin_pkg, lifecycle, plugin_id) = start_plugin_lifecycle(
        "plugin-force",
        StdDuration::from_millis(120),
        plugin_executor.clone(),
    );
    let manager = lifecycle.plugin_actions();
    let run = manager
        .start(crate::application::plugins::StartPluginActionRequest::new(
            &plugin_id,
            "act",
            "sidebarPage:main",
        ))
        .unwrap();
    started_rx
        .recv_timeout(StdDuration::from_secs(2))
        .expect("plugin action started");
    let run_dir = root.data_dir().join("runs").join(&run.id);
    assert!(run_dir.join("context.json").is_file());

    let started = Instant::now();
    let report = lifecycle.shutdown().unwrap();
    let elapsed = started.elapsed();
    assert!(
        elapsed < StdDuration::from_secs(3),
        "bounded shutdown deadline must be enforced; took {elapsed:?}"
    );
    assert!(
        report.forced,
        "uncooperative plugin action must mark forced shutdown"
    );
    assert!(
        plugin_executor.force_observed.load(Ordering::SeqCst),
        "force termination must be requested after the shutdown deadline"
    );
    assert_eq!(
        manager.active_run_count(),
        0,
        "forced shutdown must drain active plugin runs before scrubbing"
    );
    assert!(
        !run_dir.join("context.json").exists(),
        "forced plugin action run context must be scrubbed"
    );
}
