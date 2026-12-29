use crate::protocol::framer::{FramedLine, Stream};
use crate::runtime::log_writer::{LogQuota, LogWriter, LOG_TRUNCATION_MARKER};
use crate::runtime::process_supervisor::test_support::{
    fixture_launch, lock_process_tests, LineCollector, TempRoot,
};
use crate::runtime::process_supervisor::{spawn, StopMode};
use std::fs;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[test]
fn drains_stdout_and_stderr_in_parallel_with_independent_framers_and_logs() {
    let _lock = lock_process_tests();
    let root = TempRoot::new("drain");
    let spec = fixture_launch(root.path(), "burst", Duration::from_secs(5), &[]);
    let log_path = root.path().join("logs").join("run.log");
    let log = Arc::new(Mutex::new(
        LogWriter::open(&log_path, LogQuota::default()).unwrap(),
    ));
    let collector = LineCollector::default();
    let started = Instant::now();
    let process = spawn(spec, Some(log.clone()), Some(collector.observer())).unwrap();
    let outcome = process.wait().unwrap();
    assert!(started.elapsed() < Duration::from_secs(30));
    assert_eq!(outcome.stop_mode, StopMode::Natural);
    assert_eq!(outcome.exit_code, 0);
    assert!(!outcome.logging_degraded);
    assert!(!outcome.log_truncated);

    let lines = collector.snapshot();
    let stdout: Vec<&FramedLine> = lines.iter().filter(|l| l.stream == Stream::Stdout).collect();
    let stderr: Vec<&FramedLine> = lines.iter().filter(|l| l.stream == Stream::Stderr).collect();
    let out_marked: Vec<&FramedLine> = stdout
        .iter()
        .copied()
        .filter(|l| l.text.starts_with("out:") || l.is_event)
        .collect();
    let err_marked: Vec<&FramedLine> = stderr
        .iter()
        .copied()
        .filter(|l| l.text.starts_with("err:") || l.text.starts_with("@@PM_EVENT"))
        .collect();
    // Split line + 1200 padded lines (~140 KiB per stream, interleaved) + one event line.
    assert_eq!(out_marked.len(), 1202);
    assert_eq!(err_marked.len(), 1202);
    assert_eq!(out_marked[0].text, "out:split-complete");
    assert_eq!(err_marked[0].text, "err:part-split-complete");
    assert_eq!(out_marked[1].text, format!("out:0:{}", "x".repeat(96)));
    let event_line = out_marked.last().unwrap();
    assert!(event_line.is_event && event_line.event_within_limit());
    let err_event = err_marked.last().unwrap();
    assert_eq!(
        err_event.text,
        "@@PM_EVENT {\"type\":\"status\",\"message\":\"not-event\"}"
    );
    assert!(!err_event.is_event, "stderr lines are never protocol events");
    assert_eq!(outcome.stdout.lines, stdout.len());
    assert_eq!(outcome.stderr.lines, stderr.len());
    assert!(stdout.len() >= 1202 && stderr.len() >= 1202);

    let log_text = fs::read_to_string(&log_path).unwrap();
    assert!(log_text.contains("[stdout] out:split-complete\n"));
    assert!(log_text.contains("[stderr] err:part-split-complete\n"));
    assert!(log_text.contains("[stdout] out:1199:"));
    assert!(log_text.contains("[stderr] err:1199:"));
    assert!(log_text
        .contains("[stdout] @@PM_EVENT {\"type\":\"status\",\"message\":\"fixture\"}\n"));
    assert!(log_text.contains(
        "[stderr] @@PM_EVENT {\"type\":\"status\",\"message\":\"not-event\"}\n"
    ));
}

#[test]
fn log_truncation_does_not_stop_process_supervision() {
    let _lock = lock_process_tests();
    let root = TempRoot::new("log-trunc");
    let spec = fixture_launch(root.path(), "burst", Duration::from_secs(5), &[]);
    let log_path = root.path().join("logs").join("run.log");
    let quota = 512u64;
    let log = Arc::new(Mutex::new(
        LogWriter::open(&log_path, LogQuota { max_bytes: quota }).unwrap(),
    ));
    let collector = LineCollector::default();
    let outcome = spawn(spec, Some(log.clone()), Some(collector.observer()))
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(outcome.stop_mode, StopMode::Natural);
    assert_eq!(outcome.exit_code, 0);
    assert!(outcome.log_truncated);
    assert!(!outcome.logging_degraded);
    assert!(fs::metadata(&log_path).unwrap().len() <= quota);
    let content = fs::read_to_string(&log_path).unwrap();
    assert!(content.ends_with(LOG_TRUNCATION_MARKER));
    let lines = collector.snapshot();
    let padded = "x".repeat(96);
    assert!(lines
        .iter()
        .any(|l| l.stream == Stream::Stdout && l.text == format!("out:1199:{padded}")));
    assert!(lines
        .iter()
        .any(|l| l.stream == Stream::Stderr && l.text == format!("err:1199:{padded}")));
}

struct FailAfter {
    allowed: usize,
    seen: usize,
}

impl Write for FailAfter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.seen >= self.allowed {
            return Err(io::Error::other("simulated disk write failure"));
        }
        let take = buf.len().min(self.allowed - self.seen);
        self.seen += take;
        Ok(take)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn log_write_failure_marks_degraded_without_losing_process_control() {
    let _lock = lock_process_tests();
    let root = TempRoot::new("log-fail");
    let spec = fixture_launch(root.path(), "burst", Duration::from_secs(5), &[]);
    let log = Arc::new(Mutex::new(LogWriter::with_sink_for_tests(
        root.path().join("run.log"),
        Box::new(FailAfter {
            allowed: 0,
            seen: 0,
        }),
        LogQuota::default(),
    )));
    let collector = LineCollector::default();
    let outcome = spawn(spec, Some(log.clone()), Some(collector.observer()))
        .unwrap()
        .wait()
        .unwrap();
    assert_eq!(outcome.stop_mode, StopMode::Natural);
    assert_eq!(outcome.exit_code, 0);
    assert!(outcome.logging_degraded);
    assert!(!outcome.log_truncated);
    let lines = collector.snapshot();
    assert_eq!(
        lines
            .iter()
            .filter(|l| l.stream == Stream::Stdout && l.text.starts_with("out:"))
            .count(),
        1201
    );
    assert_eq!(
        lines
            .iter()
            .filter(|l| l.stream == Stream::Stderr && l.text.starts_with("err:"))
            .count(),
        1201
    );
}
