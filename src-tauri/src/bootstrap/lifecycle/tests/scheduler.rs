use crate::bootstrap::lifecycle::{Lifecycle, StartupOutcome};
use crate::domain::schedule::ScheduleSpec;
use crate::infrastructure::db::Database;
use std::fs;
use std::sync::Arc;

use super::common::*;
#[test]
fn scheduler_computes_only_future_ticks_and_fires_after_clock_advance() {
    let root = TempRoot::new("schedule");
    let data_dir = root.data_dir();
    fs::create_dir_all(&data_dir).unwrap();
    let task_pkg = TempPackage::task("scheduled");
    let task_registration;
    let task_id;
    {
        let db = Database::open_file(&data_dir.join("app.db")).unwrap();
        let (reg, def) = register_task(&db, &task_pkg, task_policy("skip", 0, 30));
        task_registration = reg;
        task_id = def;
        let spec = ScheduleSpec::Interval {
            anchor_at: t0(),
            period_secs: 3600,
        };
        let spec_json = serde_json::to_string(&spec).unwrap();
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO schedules
                     (id, task_id, spec_json, enabled, last_occurrence_utc,
                      next_occurrence_utc, last_scheduled_at, created_at, updated_at)
                 VALUES ('sched-1', ?1, ?2, 1, NULL, '2025-12-31T00:00:00.000Z',
                         NULL, ?3, ?3)",
                rusqlite::params![task_id, spec_json, "2026-01-01T00:00:00.000Z"],
            )?;
            Ok(())
        })
        .unwrap();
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
        executor.clone(),
        factory,
        &data_dir,
    );
    let outcome = Lifecycle::start(quiet_config(&data_dir), comps, None).unwrap();
    let lifecycle = match outcome {
        StartupOutcome::Started(lifecycle) => lifecycle,
        other => panic!("expected started, got {other:?}"),
    };
    assert_eq!(lifecycle.startup_report().schedules_planned, 1);
    let db = lifecycle.database();
    let schedule = rows(&db, "SELECT * FROM schedules WHERE id = 'sched-1'");
    assert_eq!(
        text(&schedule[0], "next_occurrence_utc"),
        "2026-01-01T01:00:00.000Z",
        "startup must compute the next strictly future occurrence"
    );
    let report = lifecycle.run_scheduler_tick().unwrap();
    assert_eq!(report.fired, 0, "a missed past occurrence must not fire");
    assert_eq!(count(&db, "task_requests"), 0);

    clock.advance_secs(3600);
    let report = lifecycle.run_scheduler_tick().unwrap();
    assert_eq!(report.fired, 1);
    let _ = task_registration;
    let requests = rows(&db, "SELECT * FROM task_requests ORDER BY rowid");
    assert_eq!(requests.len(), 1);
    assert_eq!(text(&requests[0], "trigger_type"), "schedule");
    assert_eq!(
        text(&requests[0], "scheduled_at"),
        "2026-01-01T01:00:00.000Z"
    );
    assert!(!rows(&db, "SELECT * FROM executions").is_empty());
    let _ = task_id;
    lifecycle.shutdown().unwrap();
}
