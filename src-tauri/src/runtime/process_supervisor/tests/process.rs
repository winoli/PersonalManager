use crate::protocol::framer::Stream;
use crate::runtime::process_supervisor::test_support::{
    current_handle_count, fixture_launch, lock_process_tests, process_alive, wait_until,
    LineCollector, TempRoot,
};
use crate::runtime::process_supervisor::{
    spawn, CancelReason, StopMode, NATURAL_EXIT_DRAIN_TIMEOUT,
};
use std::fs;
use std::time::{Duration, Instant};

#[test]
fn natural_exit_reports_code_and_flushes_unterminated_tail_lines_at_eof() {
    let _lock = lock_process_tests();
    let root = TempRoot::new("echo");
    let spec = fixture_launch(root.path(), "echo", Duration::from_secs(1), &[]);
    let collector = LineCollector::default();
    let outcome = spawn(spec, None, Some(collector.observer()))
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(outcome.stop_mode, StopMode::Natural);
    assert_eq!(outcome.exit_code, 5);
    assert_eq!(outcome.cancel_reason, None);
    let lines = collector.snapshot();
    assert!(lines
        .iter()
        .any(|l| l.stream == Stream::Stdout && l.text == "out:hello"));
    assert!(lines
        .iter()
        .any(|l| l.stream == Stream::Stdout && l.text == "out:tail" && !l.truncated));
    assert!(lines
        .iter()
        .any(|l| l.stream == Stream::Stderr && l.text == "err:hello"));
    assert!(lines
        .iter()
        .any(|l| l.stream == Stream::Stderr && l.text == "err:tail"));
    let event = lines.iter().find(|l| l.is_event).unwrap();
    assert_eq!(event.stream, Stream::Stdout);
    let err_candidate = lines
        .iter()
        .find(|l| l.stream == Stream::Stderr && l.text.starts_with("@@PM_EVENT"))
        .unwrap();
    assert!(!err_candidate.is_event);
}

#[test]
fn natural_exit_waits_for_reader_eof_before_returning() {
    let _lock = lock_process_tests();
    let root = TempRoot::new("late");
    let spec = fixture_launch(root.path(), "late_parent", Duration::from_secs(2), &[]);
    let collector = LineCollector::default();
    let started = Instant::now();
    let outcome = spawn(spec, None, Some(collector.observer()))
        .unwrap()
        .wait()
        .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(outcome.stop_mode, StopMode::Natural);
    assert_eq!(outcome.exit_code, 0);
    assert!(
        elapsed >= Duration::from_millis(550),
        "wait must block until stdout/stderr reach EOF: {elapsed:?}"
    );
    assert!(
        elapsed < NATURAL_EXIT_DRAIN_TIMEOUT,
        "600 ms late output must finish inside the natural drain window: {elapsed:?}"
    );
    assert!(
        collector
            .snapshot()
            .iter()
            .any(|l| l.text == "out:late-line"),
        "EOF-delayed descendant output must be captured before the final state"
    );
}

#[test]
fn natural_wait_is_bounded_when_descendant_holds_pipes_open() {
    let _lock = lock_process_tests();
    let root = TempRoot::new("natural-lingering");
    let decoy_root = TempRoot::new("natural-lingering-decoy");
    let ready = root.path().join("ready.txt");
    let pid_file = root.path().join("grandchild.pid");
    let decoy_ready = decoy_root.path().join("ready.txt");
    let spec = fixture_launch(
        root.path(),
        "exit_with_lingering_descendant",
        Duration::from_secs(2),
        &[
            ("PM_FIXTURE_READY_FILE", ready.to_string_lossy().into_owned()),
            ("PM_FIXTURE_PID_FILE", pid_file.to_string_lossy().into_owned()),
        ],
    );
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
    let parent_pid = process.pid();
    assert!(wait_until(|| pid_file.exists(), Duration::from_secs(10)));
    let grandchild_pid: u32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(process_alive(grandchild_pid));
    assert!(
        wait_until(|| !process_alive(parent_pid), Duration::from_secs(5)),
        "parent should exit on its own before the drain window closes"
    );
    let started = Instant::now();
    let outcome = process.wait().unwrap();
    let elapsed = started.elapsed();
    assert_eq!(outcome.stop_mode, StopMode::Natural);
    assert_eq!(outcome.exit_code, 0, "main exit code must be preserved");
    assert!(
        elapsed >= NATURAL_EXIT_DRAIN_TIMEOUT - Duration::from_millis(250),
        "natural drain window must still allow late output: {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(4),
        "natural wait must be bounded by the drain timeout: {elapsed:?}"
    );
    assert!(
        wait_until(|| !process_alive(grandchild_pid), Duration::from_secs(3)),
        "lingering descendant must be terminated when the drain window expires"
    );
    assert!(process_alive(decoy_pid), "another job must not be terminated");
    let after = current_handle_count();
    assert!(
        after <= baseline + 8,
        "handles should be released after bounded cleanup: baseline {baseline}, after {after}"
    );
    let decoy_outcome = decoy.stop(CancelReason::User).unwrap();
    assert_eq!(decoy_outcome.stop_mode, StopMode::Graceful);
}

#[test]
fn dropping_managed_process_kills_job_tree_via_kill_on_job_close() {
    let _lock = lock_process_tests();
    let root = TempRoot::new("drop-kill");
    let ready = root.path().join("ready.txt");
    let pid_file = root.path().join("grandchild.pid");
    let spec = fixture_launch(
        root.path(),
        "ignore",
        Duration::from_secs(2),
        &[
            (
                "PM_FIXTURE_READY_FILE",
                ready.to_string_lossy().into_owned(),
            ),
            (
                "PM_FIXTURE_PID_FILE",
                pid_file.to_string_lossy().into_owned(),
            ),
        ],
    );
    let process = spawn(spec, None, None).unwrap();
    let pid = process.pid();
    assert!(wait_until(
        || ready.exists() && pid_file.exists(),
        Duration::from_secs(10)
    ));
    let grandchild_pid: u32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(process_alive(pid) && process_alive(grandchild_pid));
    drop(process);
    assert!(
        wait_until(|| !process_alive(pid), Duration::from_secs(5)),
        "KILL_ON_JOB_CLOSE must terminate the main process"
    );
    assert!(
        wait_until(|| !process_alive(grandchild_pid), Duration::from_secs(5)),
        "KILL_ON_JOB_CLOSE must terminate descendants in the job"
    );
}
