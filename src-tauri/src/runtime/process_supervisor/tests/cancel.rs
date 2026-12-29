use crate::runtime::log_writer::{LogQuota, LogWriter};
use crate::runtime::process_supervisor::test_support::{
    current_exe_plain, current_handle_count, fixture_args, fixture_launch, lock_process_tests,
    process_alive, wait_until, LineCollector, TempRoot,
};
use crate::runtime::process_supervisor::{
    spawn, CancelReason, CancelRequest, StopMode, JOB_TERMINATED_EXIT_CODE,
};
use std::fs;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[test]
fn cancel_reason_vocabulary_matches_protocol() {
    assert_eq!(CancelReason::User.as_str(), "user");
    assert_eq!(CancelReason::Timeout.as_str(), "timeout");
    assert_eq!(CancelReason::Shutdown.as_str(), "shutdown");
    assert_eq!(CancelReason::Restart.as_str(), "restart");
    assert_eq!(CancelReason::ALL.len(), 4);
    for reason in CancelReason::ALL {
        assert_eq!(reason.to_string(), reason.as_str());
    }
}

#[test]
fn cooperative_cancel_writes_marker_and_waits_grace_before_finishing() {
    let _lock = lock_process_tests();
    let root = TempRoot::new("cooperate");
    let ready = root.path().join("ready.txt");
    let cleanup_marker = root.path().join("cleanup.json");
    let spec = fixture_launch(
        root.path(),
        "cooperate",
        Duration::from_secs(5),
        &[
            ("PM_FIXTURE_READY_FILE", ready.to_string_lossy().into_owned()),
            (
                "PM_FIXTURE_MARKER",
                cleanup_marker.to_string_lossy().into_owned(),
            ),
        ],
    );
    let cancel_path = spec.cancel_file().to_path_buf();
    assert!(!cancel_path.exists(), "cancel marker must not exist at launch");
    let collector = LineCollector::default();
    let mut process = spawn(spec, None, Some(collector.observer())).unwrap();
    assert!(wait_until(|| ready.exists(), Duration::from_secs(10)));
    assert!(wait_until(
        || collector.snapshot().iter().any(|l| l.text == "out:ready"),
        Duration::from_secs(10)
    ));
    assert_eq!(
        process.request_cancel(CancelReason::User).unwrap(),
        CancelRequest::Created(CancelReason::User)
    );
    let content = fs::read_to_string(&cancel_path).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
    assert_eq!(parsed["reason"], "user");
    let requested_at = parsed["requestedAt"].as_str().unwrap();
    let parsed_time = chrono::DateTime::parse_from_rfc3339(requested_at).unwrap();
    assert_eq!(parsed_time.offset().local_minus_utc(), 0);
    assert!(requested_at.ends_with('Z'));
    // Repeated stop is idempotent: the first accepted reason stays locked.
    assert_eq!(
        process.request_cancel(CancelReason::Timeout).unwrap(),
        CancelRequest::AlreadyRequested(CancelReason::User)
    );
    assert_eq!(fs::read_to_string(&cancel_path).unwrap(), content);

    let started = Instant::now();
    let outcome = process.stop(CancelReason::Timeout).unwrap();
    let elapsed = started.elapsed();
    assert_eq!(outcome.stop_mode, StopMode::Graceful);
    assert_eq!(outcome.exit_code, 23);
    assert_eq!(outcome.cancel_reason, Some(CancelReason::User));
    assert!(
        elapsed < Duration::from_secs(4),
        "cooperative exit must finish inside the grace period: {elapsed:?}"
    );
    assert!(cleanup_marker.exists());
    assert_eq!(fs::read_to_string(&cleanup_marker).unwrap(), content);
    assert!(cancel_path.exists(), "the marker is not deleted by script or host");
    assert!(collector
        .snapshot()
        .iter()
        .any(|l| l.text == "out:cleanup"));
}

#[test]
fn grace_timeout_terminates_only_the_owned_job_tree() {
    let _lock = lock_process_tests();
    let root_a = TempRoot::new("timeout-a");
    let root_b = TempRoot::new("timeout-b");
    let ready_a = root_a.path().join("ready.txt");
    let ready_b = root_b.path().join("ready.txt");
    let pid_file_a = root_a.path().join("grandchild.pid");
    let spec_a = fixture_launch(
        root_a.path(),
        "ignore",
        Duration::from_millis(400),
        &[
            (
                "PM_FIXTURE_READY_FILE",
                ready_a.to_string_lossy().into_owned(),
            ),
            (
                "PM_FIXTURE_PID_FILE",
                pid_file_a.to_string_lossy().into_owned(),
            ),
        ],
    );
    let cancel_a = spec_a.cancel_file().to_path_buf();
    let spec_b = fixture_launch(
        root_b.path(),
        "cooperate",
        Duration::from_secs(5),
        &[(
            "PM_FIXTURE_READY_FILE",
            ready_b.to_string_lossy().into_owned(),
        )],
    );
    let process_b = spawn(spec_b, None, None).unwrap();
    assert!(wait_until(|| ready_b.exists(), Duration::from_secs(10)));
    let pid_b = process_b.pid();
    assert!(process_alive(pid_b));

    let process_a = spawn(spec_a, None, None).unwrap();
    let pid_a = process_a.pid();
    assert!(
        wait_until(|| ready_a.exists() && pid_file_a.exists(), Duration::from_secs(10)),
        "fixture did not start its descendant"
    );
    let grandchild_pid: u32 = fs::read_to_string(&pid_file_a)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(process_alive(pid_a));
    assert!(process_alive(grandchild_pid));

    let started = Instant::now();
    let outcome_a = process_a.stop(CancelReason::Timeout).unwrap();
    let elapsed = started.elapsed();
    assert_eq!(outcome_a.stop_mode, StopMode::Terminated);
    assert_eq!(outcome_a.exit_code, JOB_TERMINATED_EXIT_CODE);
    assert_eq!(outcome_a.cancel_reason, Some(CancelReason::Timeout));
    assert!(
        elapsed >= Duration::from_millis(350),
        "must wait the grace period before terminating: {elapsed:?}"
    );
    assert!(elapsed < Duration::from_secs(5));
    assert!(!process_alive(pid_a));
    assert!(
        wait_until(|| !process_alive(grandchild_pid), Duration::from_secs(5)),
        "descendant in the owned job must be terminated"
    );
    let parsed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cancel_a).unwrap()).unwrap();
    assert_eq!(parsed["reason"], "timeout");

    // The other supervised run (its own Job Object) is untouched.
    assert!(process_alive(pid_b));
    let outcome_b = process_b.stop(CancelReason::User).unwrap();
    assert_eq!(outcome_b.stop_mode, StopMode::Graceful);
    assert_eq!(outcome_b.exit_code, 23);
}

#[test]
fn stop_grace_deadline_covers_whole_tree_when_parent_exits_first() {
    let _lock = lock_process_tests();
    let root = TempRoot::new("stop-lingering");
    let decoy_root = TempRoot::new("stop-lingering-decoy");
    let ready = root.path().join("ready.txt");
    let pid_file = root.path().join("grandchild.pid");
    let cleanup_marker = root.path().join("cleanup.json");
    let decoy_ready = decoy_root.path().join("ready.txt");
    let grace = Duration::from_millis(600);
    let spec = fixture_launch(
        root.path(),
        "cancel_with_lingering_descendant",
        grace,
        &[
            ("PM_FIXTURE_READY_FILE", ready.to_string_lossy().into_owned()),
            ("PM_FIXTURE_PID_FILE", pid_file.to_string_lossy().into_owned()),
            (
                "PM_FIXTURE_MARKER",
                cleanup_marker.to_string_lossy().into_owned(),
            ),
        ],
    );
    let cancel_path = spec.cancel_file().to_path_buf();
    let decoy_spec = fixture_launch(
        decoy_root.path(),
        "cooperate",
        Duration::from_secs(5),
        &[(
            "PM_FIXTURE_READY_FILE",
            decoy_ready.to_string_lossy().into_owned(),
        )],
    );
    let decoy = spawn(decoy_spec, None, None).unwrap();
    assert!(wait_until(|| decoy_ready.exists(), Duration::from_secs(10)));
    let decoy_pid = decoy.pid();
    assert!(process_alive(decoy_pid));
    let baseline = current_handle_count();

    let process = spawn(spec, None, None).unwrap();
    assert!(wait_until(
        || ready.exists() && pid_file.exists(),
        Duration::from_secs(10)
    ));
    let grandchild_pid: u32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(process_alive(grandchild_pid));
    let started = Instant::now();
    let outcome = process.stop(CancelReason::User).unwrap();
    let elapsed = started.elapsed();
    assert_eq!(
        outcome.stop_mode,
        StopMode::Terminated,
        "the tree exceeded the grace period even though the parent exited"
    );
    assert_eq!(outcome.exit_code, 23, "main exit code must be preserved");
    assert_eq!(outcome.cancel_reason, Some(CancelReason::User));
    assert!(
        elapsed >= grace - Duration::from_millis(150),
        "grace deadline must cover the whole tree: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "stop must not wait for a lingering descendant: {elapsed:?}"
    );
    let marker: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cleanup_marker).unwrap()).unwrap();
    assert_eq!(marker["reason"], "user");
    assert!(cancel_path.exists());
    assert!(
        wait_until(|| !process_alive(grandchild_pid), Duration::from_secs(3)),
        "lingering descendant must be terminated when grace expires"
    );
    assert!(process_alive(decoy_pid), "another job must not be terminated");
    let after = current_handle_count();
    assert!(
        after <= baseline + 8,
        "handles should be released: baseline {baseline}, after {after}"
    );
    let decoy_outcome = decoy.stop(CancelReason::User).unwrap();
    assert_eq!(decoy_outcome.stop_mode, StopMode::Graceful);
}

#[test]
fn wait_after_cancel_is_bounded_for_lingering_descendant_and_ignoring_parent() {
    let _lock = lock_process_tests();
    let baseline = current_handle_count();
    let grace = Duration::from_millis(600);

    // (a) Parent exits cooperatively after cancel, but its descendant keeps
    // the inherited stdout/stderr pipes open past the deadline.
    {
        let root = TempRoot::new("wait-cancel-lingering");
        let ready = root.path().join("ready.txt");
        let pid_file = root.path().join("grandchild.pid");
        let cleanup_marker = root.path().join("cleanup.json");
        let spec = fixture_launch(
            root.path(),
            "cancel_with_lingering_descendant",
            grace,
            &[
                ("PM_FIXTURE_READY_FILE", ready.to_string_lossy().into_owned()),
                ("PM_FIXTURE_PID_FILE", pid_file.to_string_lossy().into_owned()),
                (
                    "PM_FIXTURE_MARKER",
                    cleanup_marker.to_string_lossy().into_owned(),
                ),
            ],
        );
        let mut process = spawn(spec, None, None).unwrap();
        assert!(wait_until(
            || ready.exists() && pid_file.exists(),
            Duration::from_secs(10)
        ));
        let grandchild_pid: u32 = fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(process_alive(grandchild_pid));
        let started = Instant::now();
        assert_eq!(
            process.request_cancel(CancelReason::User).unwrap(),
            CancelRequest::Created(CancelReason::User)
        );
        let outcome = process.wait().unwrap();
        let elapsed = started.elapsed();
        assert_eq!(outcome.stop_mode, StopMode::Terminated);
        assert_eq!(outcome.exit_code, 23);
        assert_eq!(outcome.cancel_reason, Some(CancelReason::User));
        assert!(
            cleanup_marker.exists(),
            "parent must have exited cooperatively before the deadline"
        );
        assert!(elapsed >= grace - Duration::from_millis(150), "{elapsed:?}");
        assert!(
            elapsed < Duration::from_secs(3),
            "wait after cancel must be bounded: {elapsed:?}"
        );
        assert!(wait_until(
            || !process_alive(grandchild_pid),
            Duration::from_secs(3)
        ));
    }

    // (b) Parent ignores cancel and keeps the pipes open itself.
    {
        let root = TempRoot::new("wait-cancel-ignore");
        let ready = root.path().join("ready.txt");
        let pid_file = root.path().join("grandchild.pid");
        let spec = fixture_launch(
            root.path(),
            "ignore_cancel_with_lingering_descendant",
            grace,
            &[
                ("PM_FIXTURE_READY_FILE", ready.to_string_lossy().into_owned()),
                ("PM_FIXTURE_PID_FILE", pid_file.to_string_lossy().into_owned()),
            ],
        );
        let mut process = spawn(spec, None, None).unwrap();
        let parent_pid = process.pid();
        assert!(wait_until(
            || ready.exists() && pid_file.exists(),
            Duration::from_secs(10)
        ));
        let grandchild_pid: u32 = fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let started = Instant::now();
        assert_eq!(
            process.request_cancel(CancelReason::Timeout).unwrap(),
            CancelRequest::Created(CancelReason::Timeout)
        );
        let outcome = process.wait().unwrap();
        let elapsed = started.elapsed();
        assert_eq!(outcome.stop_mode, StopMode::Terminated);
        assert_eq!(outcome.exit_code, JOB_TERMINATED_EXIT_CODE);
        assert_eq!(outcome.cancel_reason, Some(CancelReason::Timeout));
        assert!(elapsed >= grace - Duration::from_millis(150), "{elapsed:?}");
        assert!(
            elapsed < Duration::from_secs(3),
            "wait after cancel must not block on an ignoring parent: {elapsed:?}"
        );
        assert!(!process_alive(parent_pid));
        assert!(wait_until(
            || !process_alive(grandchild_pid),
            Duration::from_secs(3)
        ));
    }

    let after = current_handle_count();
    assert!(
        after <= baseline + 8,
        "handles should be released after bounded waits: baseline {baseline}, after {after}"
    );
}

#[test]
fn force_terminate_is_bounded_without_cancel_marker_and_keeps_unrelated_process() {
    let _lock = lock_process_tests();
    let root = TempRoot::new("force-no-marker");
    let pid_file = root.path().join("fixture.pid");
    let ready_file = root.path().join("fixture.ready");
    let spec = fixture_launch(
        root.path(),
        "linger",
        Duration::from_millis(300),
        &[
            (
                "PM_FIXTURE_PID_FILE",
                pid_file.to_string_lossy().into_owned(),
            ),
            (
                "PM_FIXTURE_READY_FILE",
                ready_file.to_string_lossy().into_owned(),
            ),
            ("PM_FIXTURE_LINGER_MS", "7000".to_string()),
        ],
    );
    let cancel_file = spec.cancel_file().to_path_buf();
    let log_path = root.path().join("run.log");
    let log = Arc::new(Mutex::new(
        LogWriter::open(&log_path, LogQuota::default()).unwrap(),
    ));
    let collector = LineCollector::default();
    let mut process = spawn(spec, Some(log), Some(collector.observer())).unwrap();
    assert!(wait_until(
        || ready_file.exists(),
        Duration::from_secs(5)
    ));
    assert!(wait_until(
        || collector
            .snapshot()
            .iter()
            .any(|line| line.text == "out:linger"),
        Duration::from_secs(5)
    ));
    // Pre-create the marker so cooperative cancel creation fails after spawn.
    fs::write(&cancel_file, b"external-marker-blocker").unwrap();
    assert!(process.request_cancel(CancelReason::User).is_err());
    let pid = process.pid();

    let unrelated_pid_file = root.path().join("unrelated.pid");
    let mut unrelated_command = std::process::Command::new(current_exe_plain());
    unrelated_command
        .args(fixture_args())
        .env("PM_FIXTURE_MODE", "linger")
        .env("PM_FIXTURE_PID_FILE", &unrelated_pid_file)
        .env("PM_FIXTURE_LINGER_MS", "3000")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut unrelated = unrelated_command.spawn().expect("spawn unrelated fixture");
    assert!(wait_until(
        || unrelated_pid_file.exists(),
        Duration::from_secs(5)
    ));
    let unrelated_pid: u32 = fs::read_to_string(&unrelated_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(process_alive(unrelated_pid));

    let started = Instant::now();
    let outcome = process
        .force_terminate(Duration::from_millis(500))
        .expect("force terminate must not depend on cancel marker");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "force termination must be bounded; took {:?}",
        started.elapsed()
    );
    assert_eq!(outcome.stop_mode, StopMode::Terminated);
    assert_eq!(outcome.exit_code, JOB_TERMINATED_EXIT_CODE);
    assert!(wait_until(
        || !process_alive(pid),
        Duration::from_secs(2)
    ));
    assert!(
        process_alive(unrelated_pid),
        "only the owned Job Object may be terminated"
    );
    let _ = unrelated.kill();
    let _ = unrelated.wait();
    let log_text = fs::read_to_string(&log_path).unwrap_or_default();
    assert!(
        log_text.contains("out:linger"),
        "pipes must be drained and log flushed"
    );
}

#[test]
fn force_terminate_is_bounded_when_cooperative_cancel_is_ignored() {
    let _lock = lock_process_tests();
    let root = TempRoot::new("force-ignore");
    let pid_file = root.path().join("fixture.pid");
    let ready_file = root.path().join("fixture.ready");
    let spec = fixture_launch(
        root.path(),
        "linger",
        Duration::from_millis(300),
        &[
            (
                "PM_FIXTURE_PID_FILE",
                pid_file.to_string_lossy().into_owned(),
            ),
            (
                "PM_FIXTURE_READY_FILE",
                ready_file.to_string_lossy().into_owned(),
            ),
            ("PM_FIXTURE_LINGER_MS", "7000".to_string()),
        ],
    );
    let collector = LineCollector::default();
    let mut process = spawn(spec, None, Some(collector.observer())).unwrap();
    assert!(wait_until(
        || ready_file.exists(),
        Duration::from_secs(5)
    ));
    let pid = process.pid();
    assert!(process.request_cancel(CancelReason::User).is_ok());
    let started = Instant::now();
    let outcome = process
        .force_terminate(Duration::from_millis(500))
        .expect("force terminate uncooperative fixture");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "force termination must be bounded; took {:?}",
        started.elapsed()
    );
    assert_eq!(outcome.stop_mode, StopMode::Terminated);
    assert_eq!(outcome.exit_code, JOB_TERMINATED_EXIT_CODE);
    assert!(wait_until(
        || !process_alive(pid),
        Duration::from_secs(2)
    ));
}
