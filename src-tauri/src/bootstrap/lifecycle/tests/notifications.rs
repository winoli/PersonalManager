use crate::bootstrap::lifecycle::{Lifecycle, NotificationDisposition, StartupOutcome};
use crate::platform::windows::notifications::{
    NotificationActivation, NotificationEvent, NotificationLevel, NotificationSource,
};
use std::sync::Arc;
use std::time::{Duration as StdDuration, Instant};

use super::common::*;
// -- Notifications -------------------------------------------------------

fn notification_event(source: &str, entity_id: &str) -> NotificationEvent {
    NotificationEvent {
        source: NotificationSource::Registration(source.to_string()),
        level: NotificationLevel::Warning,
        title: format!("title-{entity_id}"),
        message: format!("message-{entity_id}"),
        activation: NotificationActivation::task(entity_id, Some("run-1".to_string())),
    }
}

#[test]
fn notify_persists_activity_and_rate_limits_each_source_without_losing_history() {
    let root = TempRoot::new("notify-limit");
    let data_dir = root.data_dir();
    let clock = Arc::new(TestClock::new(t0()));
    let sink = FakeSink::new();
    let executor = ScriptedExecutor::new();
    let factory = FakeServiceFactory::new();
    let bus = Arc::new(InstanceBus::default());
    let comps = components(
        clock.clone(),
        Arc::new(FakeSingleInstance::new(bus)),
        sink.clone(),
        executor,
        factory,
        &data_dir,
    );
    let config =
        quiet_config(&data_dir).with_notification_rate_limit(5, StdDuration::from_secs(60));
    let outcome = Lifecycle::start(config, comps, None).unwrap();
    let lifecycle = match outcome {
        StartupOutcome::Started(lifecycle) => lifecycle,
        other => panic!("expected started, got {other:?}"),
    };
    for index in 0..7 {
        let disposition = lifecycle
            .publish_notification(notification_event("reg-a", &format!("exec-{index}")))
            .unwrap();
        if index < 5 {
            assert_eq!(disposition, NotificationDisposition::Delivered);
        } else {
            assert_eq!(disposition, NotificationDisposition::SuppressedRateLimit);
        }
    }
    wait_until("five delivered notifications", || {
        (sink.shown().len() == 5).then_some(())
    });
    let db = lifecycle.database();
    let activities = rows(&db, "SELECT * FROM activities WHERE entity_type = 'notify'");
    assert_eq!(
        activities.len(),
        7,
        "rate limit must not drop Activity rows"
    );
    assert_eq!(sink.shown().len(), 5);

    // Independent buckets for other sources.
    assert_eq!(
        lifecycle
            .publish_notification(notification_event("reg-b", "exec-b"))
            .unwrap(),
        NotificationDisposition::Delivered
    );
    wait_until("source b delivered", || {
        (sink.shown().len() == 6).then_some(())
    });

    // Sliding window re-opens after 60 seconds.
    clock.advance_secs(61);
    assert_eq!(
        lifecycle
            .publish_notification(notification_event("reg-a", "exec-late"))
            .unwrap(),
        NotificationDisposition::Delivered
    );
    wait_until("late notification delivered", || {
        (sink.shown().len() == 7).then_some(())
    });
    assert_eq!(
        rows(&db, "SELECT * FROM activities WHERE entity_type = 'notify'").len(),
        9
    );
    lifecycle.shutdown().unwrap();
}

#[test]
fn notification_delivery_is_non_blocking_and_click_routes_navigation() {
    let root = TempRoot::new("notify-nonblocking");
    let data_dir = root.data_dir();
    let clock = Arc::new(TestClock::new(t0()));
    let sink = FakeSink::new();
    let executor = ScriptedExecutor::new();
    let factory = FakeServiceFactory::new();
    let bus = Arc::new(InstanceBus::default());
    let comps = components(
        clock,
        Arc::new(FakeSingleInstance::new(bus)),
        sink.clone(),
        executor,
        factory,
        &data_dir,
    );
    let outcome = Lifecycle::start(quiet_config(&data_dir), comps, None).unwrap();
    let lifecycle = match outcome {
        StartupOutcome::Started(lifecycle) => lifecycle,
        other => panic!("expected started, got {other:?}"),
    };
    let (entered_rx, release_tx) = sink.install_gate();
    assert_eq!(
        lifecycle
            .publish_notification(notification_event("reg-a", "exec-slow"))
            .unwrap(),
        NotificationDisposition::Delivered
    );
    entered_rx
        .recv_timeout(StdDuration::from_secs(2))
        .expect("worker blocked in sink");
    let started = Instant::now();
    assert_eq!(
        lifecycle
            .publish_notification(notification_event("reg-a", "exec-fast"))
            .unwrap(),
        NotificationDisposition::Delivered
    );
    assert!(
        started.elapsed() < StdDuration::from_millis(300),
        "dispatch must not block on the sink; took {:?}",
        started.elapsed()
    );
    let db = lifecycle.database();
    assert_eq!(
        rows(&db, "SELECT * FROM activities WHERE entity_type = 'notify'").len(),
        2,
        "Activity commits before/independent of slow delivery"
    );
    release_tx.send(()).unwrap();
    wait_until("both delivered", || (sink.shown().len() == 2).then_some(()));
    let shown = sink.shown();
    let argument = shown[0].activation_argument();
    let target = lifecycle
        .handle_activation_argument(&argument)
        .expect("click argument parses");
    assert_eq!(target.route, "/tasks/exec-slow");
    assert_eq!(
        lifecycle.last_navigation().unwrap().route,
        "/tasks/exec-slow"
    );
    let gateway = NotificationActivation::gateway();
    let target = lifecycle
        .handle_activation_argument(&gateway.to_argument())
        .expect("gateway activation");
    assert_eq!(target.route, "/gateway");
    lifecycle.shutdown().unwrap();
}
