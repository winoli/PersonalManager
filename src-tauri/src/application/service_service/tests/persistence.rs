use super::*;

#[test]
fn session_chain_and_activity_rollback_together_on_persist_failure() {
    let harness = Harness::new("rollback", base_policy());
    harness
        .env
        .db
        .with_write_txn(|tx| {
            tx.execute_batch(
                "CREATE TRIGGER fail_service_activity
                 BEFORE INSERT ON activities
                 WHEN NEW.kind = 'service_starting'
                 BEGIN SELECT RAISE(ABORT, 'activity failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();
    let before_revision = harness.env.db.current_revision().unwrap();
    let before_activities = count(&harness.env.db, "activities");
    let result = harness
        .service
        .start(&harness.registration_id, ServiceTrigger::Manual);
    assert!(
        result.is_err(),
        "start must fail when Activity cannot commit"
    );
    assert_eq!(count(&harness.env.db, "service_sessions"), 0);
    assert_eq!(count(&harness.env.db, "recovery_chains"), 0);
    assert_eq!(count(&harness.env.db, "activities"), before_activities);
    assert_eq!(harness.env.db.current_revision().unwrap(), before_revision);
    assert_eq!(harness.factory.launch_count(), 0);
    assert_eq!(harness.snapshot().state, ServiceState::Stopped);

    harness
        .env
        .db
        .with_write_txn(|tx| {
            tx.execute_batch("DROP TRIGGER fail_service_activity;")?;
            Ok(())
        })
        .unwrap();
    let started = harness
        .service
        .start(&harness.registration_id, ServiceTrigger::Manual)
        .unwrap();
    assert_eq!(started.state, ServiceState::Starting);
    assert_eq!(count(&harness.env.db, "service_sessions"), 1);
    assert_eq!(count(&harness.env.db, "recovery_chains"), 1);
    assert_eq!(
        count(&harness.env.db, "activities"),
        before_activities + 1,
        "only the service_starting Activity is added"
    );
}

#[test]
fn running_service_never_holds_a_write_transaction_or_database_lock() {
    let harness = Harness::new("no-tx-wait", base_policy());
    let start = harness
        .service
        .start(&harness.registration_id, ServiceTrigger::Manual)
        .unwrap();
    let session_id = start.session_id.unwrap();
    let db = harness.env.db.clone();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let result = db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO settings (key, value_json) VALUES ('probe', '\"ok\"')",
                [],
            )?;
            Ok(())
        });
        let _ = tx.send(result.is_ok());
    });
    assert!(
        rx.recv_timeout(StdDuration::from_secs(2)).unwrap(),
        "database writes must proceed while the process is alive"
    );
    assert!(harness.factory.alive(&session_id));
    harness.service.stop(&harness.registration_id).unwrap();
    harness.factory.exit(&session_id, 0);
    harness.wait_state(ServiceState::Stopped);
}
