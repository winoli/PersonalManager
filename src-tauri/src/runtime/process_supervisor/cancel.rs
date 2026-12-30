use super::process::ManagedProcess;
use super::spawn::raw_handle;
use super::streams::join_reader;
use super::types::{
    CancelReason, CancelRequest, DrainStats, ProcessOutcome, StopMode,
    JOB_TERMINATED_EXIT_CODE,
};
use chrono::{SecondsFormat, Utc};
use serde::Serialize;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::System::Threading::{TerminateProcess, WaitForSingleObject, INFINITE};

#[derive(Serialize)]
struct CancelMarker<'a> {
    #[serde(rename = "requestedAt")]
    requested_at: &'a str,
    reason: &'a str,
}

fn write_cancel_file(path: &Path, reason: CancelReason) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let requested_at = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let payload = serde_json::to_vec(&CancelMarker {
        requested_at: &requested_at,
        reason: reason.as_str(),
    })
    .map_err(|error| {
        io::Error::other(format!("serialize cancel marker: {error}"))
    })?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    if let Err(error) = file.write_all(&payload).and_then(|_| file.flush()) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(error);
    }
    Ok(())
}

impl ManagedProcess {
    /// Create the UTF-8 JSON cancel marker atomically (first request wins) and
    /// start the grace deadline that covers the whole managed tree.
    pub fn request_cancel(&mut self, reason: CancelReason) -> io::Result<CancelRequest> {
        if let Some(existing) = self.cancel_reason {
            return Ok(CancelRequest::AlreadyRequested(existing));
        }
        write_cancel_file(&self.cancel_file, reason)?;
        self.cancel_reason = Some(reason);
        self.cancel_deadline = Some(Instant::now() + self.grace_period);
        Ok(CancelRequest::Created(reason))
    }

    /// Forcibly terminate only the owned Job Object, independent of any cancel
    /// marker. Bounded: waits at most `drain_timeout` for the main process (with
    /// a fallback termination of only the owned main process handle), then
    /// waits at most `drain_timeout` for output EOF before detaching any reader
    /// still holding an escaped pipe. Never mutates or requires the cancel
    /// marker, so it works when marker creation failed.
    pub fn force_terminate(mut self, drain_timeout: Duration) -> io::Result<ProcessOutcome> {
        // Terminate only the job this supervisor owns (breakaway is disabled).
        self.job.terminate(JOB_TERMINATED_EXIT_CODE)?;
        let wait_ms = if drain_timeout.as_millis() >= INFINITE as u128 {
            INFINITE - 1
        } else {
            drain_timeout.as_millis() as u32
        };
        let mut result = unsafe { WaitForSingleObject(raw_handle(&self.process), wait_ms) };
        if result != WAIT_OBJECT_0 {
            // Fallback for the single owned main-process handle only.
            unsafe {
                let _ = TerminateProcess(raw_handle(&self.process), JOB_TERMINATED_EXIT_CODE);
            }
            result = unsafe { WaitForSingleObject(raw_handle(&self.process), 1_000) };
        }
        let exit_code = if result == WAIT_OBJECT_0 {
            self.exit_code().unwrap_or(JOB_TERMINATED_EXIT_CODE)
        } else {
            JOB_TERMINATED_EXIT_CODE
        };
        let drain_deadline = Instant::now() + drain_timeout;
        let readers_done = self.reader_tracker.wait_until(drain_deadline);
        if !readers_done {
            let _ = self.job.terminate(JOB_TERMINATED_EXIT_CODE);
        }
        let stdout_thread = self.stdout_thread.take();
        let stderr_thread = self.stderr_thread.take();
        let (stdout, stderr) = if readers_done {
            (
                join_reader(stdout_thread, "stdout")?,
                join_reader(stderr_thread, "stderr")?,
            )
        } else {
            // Bounded-force path: detach readers after the drain window elapsed
            // so a stuck pipe can never hang the actor or Drop.
            drop(stdout_thread);
            drop(stderr_thread);
            (DrainStats::default(), DrainStats::default())
        };
        let mut logging_degraded = false;
        let mut log_truncated = false;
        if let Some(log) = &self.log {
            let mut guard = log.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let _ = guard.flush();
            let status = guard.status();
            logging_degraded = status.degraded;
            log_truncated = status.truncated;
        }
        Ok(ProcessOutcome {
            pid: self.pid,
            exit_code,
            stop_mode: StopMode::Terminated,
            cancel_reason: self.cancel_reason,
            stdout,
            stderr,
            logging_degraded,
            log_truncated,
        })
    }

    /// Ask the script to stop, wait the grace period for the whole managed tree
    /// (main process plus descendants holding the output pipes), then terminate
    /// only the owned Job Object if the deadline elapsed.
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn stop(mut self, reason: CancelReason) -> io::Result<ProcessOutcome> {
        self.request_cancel(reason)?;
        let deadline = match self.cancel_deadline {
            Some(deadline) => deadline,
            None => {
                return Err(io::Error::other("cancel deadline missing after request_cancel"))
            }
        };
        self.finish_cancelled(deadline)
    }

    /// Wait for process exit and reader EOF until `deadline`. When the main
    /// process is still alive at the deadline, or readers have not reached EOF
    /// because a descendant holds the pipes, terminate the owned Job Object and
    /// then join both readers. The main process exit code is preserved whenever
    /// it exited before termination.
    pub(super) fn finish_cancelled(self, deadline: Instant) -> io::Result<ProcessOutcome> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let (exit_code, forced) = match self.wait_for_exit(remaining)? {
            Some(code) => {
                // Parent exited within grace; the same deadline still covers
                // draining the rest of the managed tree.
                let forced = self.drain_or_terminate(deadline)?;
                (code, forced)
            }
            None => {
                // Grace elapsed: terminate only this job, then reap main.
                self.job.terminate(JOB_TERMINATED_EXIT_CODE)?;
                let result = unsafe { WaitForSingleObject(raw_handle(&self.process), INFINITE) };
                if result != WAIT_OBJECT_0 {
                    return Err(io::Error::last_os_error());
                }
                (self.exit_code()?, true)
            }
        };
        let stop_mode = if forced {
            StopMode::Terminated
        } else {
            StopMode::Graceful
        };
        self.finish_with_exit_code(exit_code, stop_mode)
    }

    /// Block (no busy polling) until both readers reach EOF or `deadline`.
    /// When the deadline elapses first, terminate only the owned Job Object and
    /// return `true`; pipes then close so the caller's join cannot hang.
    pub(super) fn drain_or_terminate(&self, deadline: Instant) -> io::Result<bool> {
        if self.reader_tracker.wait_until(deadline) {
            return Ok(false);
        }
        self.job.terminate(JOB_TERMINATED_EXIT_CODE)?;
        Ok(true)
    }
}
