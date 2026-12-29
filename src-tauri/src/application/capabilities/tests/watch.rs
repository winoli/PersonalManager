use super::wait_until;
use crate::application::ai_gateway::GatewayEntryType;
use crate::application::capabilities::test_support::Harness;
use crate::application::capabilities::{CapabilityError, CapabilityErrorCode};
use crate::application::request_watch::{WatchErrorCode, WatchFrame};
use crate::domain::types::ExecutionState;
use crate::protocol::event_parser::{EventKind, ProgressEvent};
use std::time::Duration as StdDuration;

    #[test]
    fn watch_subscriptions_are_isolated_by_caller_and_mount_and_clean_on_disconnect() {
        let h = Harness::new("cap-watch");
        let caller_a = h
            .capabilities
            .authenticate(&h.caller_token, GatewayEntryType::HttpApi)
            .unwrap();
        let _caller_b = h
            .capabilities
            .authenticate(&h.second_caller_token, GatewayEntryType::HttpApi)
            .unwrap();
        h.grant(&h.caller_id, &h.task_registration, true, true, false);
        h.grant(&h.second_caller_id, &h.task_registration, true, true, false);

        let (started_rx, release_tx) = h.executor.hold_next();
        let receipt = h
            .capabilities
            .run_task(&caller_a, &h.task_registration, None, None)
            .unwrap();
        let execution_id = receipt.execution_id.clone().unwrap();
        started_rx
            .recv_timeout(StdDuration::from_secs(5))
            .expect("executor started");
        wait_until("execution running", || {
            let snapshot = h.tasks.get_execution(&execution_id).unwrap()?;
            (snapshot.status == ExecutionState::Running).then_some(())
        });

        // Unauthorized caller cannot subscribe.
        let (bad_cb, _bad_rx) = Harness::channel_watch();
        assert!(matches!(
            h.capabilities.watch_execution(
                "missing-caller",
                "mount-bad",
                &execution_id,
                bad_cb
            ),
            Err(CapabilityError {
                code: CapabilityErrorCode::Unauthorized,
                ..
            })
        ));

        // Two callers/mounts subscribe to the same execution independently.
        let (cb_a, rx_a) = Harness::channel_watch();
        let handle_a = h
            .capabilities
            .watch_execution(&h.caller_id, "mount-a", &execution_id, cb_a)
            .unwrap();
        let (cb_b, rx_b) = Harness::channel_watch();
        let handle_b = h
            .capabilities
            .watch_execution(&h.second_caller_id, "mount-b", &execution_id, cb_b)
            .unwrap();
        assert_eq!(h.capabilities.active_watch_subscriptions(), 2);
        assert_eq!(h.capabilities.active_watch_subscriptions_for_mount("mount-a"), 1);
        let first_a = rx_a.recv_timeout(StdDuration::from_secs(2)).unwrap();
        let first_b = rx_b.recv_timeout(StdDuration::from_secs(2)).unwrap();
        assert!(matches!(first_a, WatchFrame::Snapshot { .. }));
        assert!(matches!(first_b, WatchFrame::Snapshot { .. }));

        // Contract progress updates reach both subscriptions.
        assert!(h
            .tasks
            .record_attempt_event(
                &execution_id,
                1,
                &EventKind::Progress(ProgressEvent {
                    current: 1.0,
                    total: 3.0,
                    message: Some("step 1".into()),
                })
            )
            .unwrap());
        let _ = rx_a.recv_timeout(StdDuration::from_secs(2));
        let _ = rx_b.recv_timeout(StdDuration::from_secs(2));

        // Disconnect mount A only: its subscription is released, B keeps working.
        assert_eq!(h.capabilities.release_mount("mount-a"), 1);
        assert_eq!(h.capabilities.active_watch_subscriptions_for_mount("mount-a"), 0);
        assert_eq!(h.capabilities.active_watch_subscriptions_for_mount("mount-b"), 1);
        assert!(h
            .tasks
            .record_attempt_event(
                &execution_id,
                1,
                &EventKind::Progress(ProgressEvent {
                    current: 2.0,
                    total: 3.0,
                    message: Some("step 2".into()),
                })
            )
            .unwrap());
        assert!(rx_a.recv_timeout(StdDuration::from_millis(80)).is_err());
        let _ = rx_b.recv_timeout(StdDuration::from_secs(2));

        // Cancelling mount B sends `cancelled` and releases the subscription.
        assert_eq!(h.capabilities.cancel_mount("mount-b", "disconnected"), 1);
        match rx_b.recv_timeout(StdDuration::from_secs(2)).unwrap() {
            WatchFrame::Error { code, .. } => assert_eq!(code, WatchErrorCode::Cancelled),
            other => panic!("expected cancelled frame, got {other:?}"),
        }
        assert_eq!(h.capabilities.active_watch_subscriptions(), 0);

        // Connection cleanup also aborts every stream bound to the mount.
        let stream_one = h.capabilities.begin_stream("mount-conn");
        let _stream_two = h.capabilities.begin_stream("mount-conn");
        assert_eq!(h.capabilities.active_streams(), 2);
        h.capabilities.end_stream("mount-conn", &stream_one);
        assert_eq!(h.capabilities.active_streams(), 1);
        let (_watches, streams) = h.capabilities.connection_closed("mount-conn");
        assert_eq!(streams, 1);
        assert_eq!(h.capabilities.active_streams(), 0);
        assert!(!h.capabilities.unsubscribe(&handle_a));
        assert!(!h.capabilities.unsubscribe(&handle_b));

        release_tx.send(()).unwrap();
        h.wait_execution_terminal(&receipt.request_id);
        h.capabilities.release_all_mounts();
        assert_eq!(h.capabilities.active_watch_subscriptions(), 0);
    }
