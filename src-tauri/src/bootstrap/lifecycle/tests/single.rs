use crate::bootstrap::lifecycle::{Lifecycle, StartupOutcome};
use crate::platform::windows::notifications::NotificationActivation;
use crate::platform::windows::SingleInstance;
use std::sync::Arc;

use super::common::*;
// -- Single instance & activation ---------------------------------------

#[test]
fn single_instance_is_checked_before_database_open_and_forwards_activation() {
    let root = TempRoot::new("single-instance");
    let data_dir = root.data_dir();
    let bus = Arc::new(InstanceBus::default());
    let clock = Arc::new(TestClock::new(t0()));
    let sink = FakeSink::new();
    let executor = ScriptedExecutor::new();
    let factory = FakeServiceFactory::new();
    let primary_components = components(
        clock.clone(),
        Arc::new(FakeSingleInstance::new(bus.clone())),
        sink.clone(),
        executor.clone(),
        factory.clone(),
        &data_dir,
    );
    let primary = Lifecycle::start(quiet_config(&data_dir), primary_components, None).unwrap();
    let lifecycle = match primary {
        StartupOutcome::Started(lifecycle) => lifecycle,
        other => panic!("expected primary start, got {other:?}"),
    };

    let secondary_root = TempRoot::new("single-instance-secondary");
    let secondary_dir = secondary_root.data_dir();
    let activation = NotificationActivation::task("exec-42", Some("run-42".to_string()));
    let secondary_components = components(
        clock.clone(),
        Arc::new(FakeSingleInstance::new(bus.clone())),
        sink.clone(),
        executor.clone(),
        factory.clone(),
        &secondary_dir,
    );
    let outcome = Lifecycle::start(
        quiet_config(&secondary_dir),
        secondary_components,
        Some(activation.clone()),
    )
    .unwrap();
    match outcome {
        StartupOutcome::AlreadyRunning {
            activation_forwarded,
        } => assert!(activation_forwarded),
        other => panic!("expected secondary instance outcome, got {other:?}"),
    }
    assert!(
        !secondary_dir.exists(),
        "secondary instance must not open the database or initialize startup state"
    );
    assert_eq!(
        bus.forwarded.lock().unwrap().as_slice(),
        &[activation.to_argument()]
    );

    let targets = lifecycle.poll_activations();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].route, "/tasks/exec-42");
    assert_eq!(lifecycle.last_navigation().unwrap().activation, activation);
    lifecycle.shutdown().unwrap();
}

#[test]
fn real_windows_single_instance_lock_forwards_activation() {
    let root = TempRoot::new("real-single-instance");
    let dir = root.data_dir();
    let first = crate::platform::windows::WindowsSingleInstance::new(&dir);
    assert!(first.try_acquire_primary().unwrap());
    let second = crate::platform::windows::WindowsSingleInstance::new(&dir);
    assert!(!second.try_acquire_primary().unwrap());
    let activation = NotificationActivation::service("svc-real", None);
    second.forward_activation(&activation).unwrap();
    let pending = first.take_forwarded_activations();
    assert_eq!(pending, vec![activation.to_argument()]);
    drop(second);
    drop(first);
    let third = crate::platform::windows::WindowsSingleInstance::new(&dir);
    assert!(third.try_acquire_primary().unwrap());
}
