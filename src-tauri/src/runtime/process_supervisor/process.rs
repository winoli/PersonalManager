use super::spawn::raw_handle;
use super::streams::{join_reader, ReaderTracker};
use super::types::{
    os_error, CancelReason, DrainStats, NATURAL_EXIT_DRAIN_TIMEOUT, ProcessOutcome, StopMode,
};
use crate::platform::windows::job::JobControl;
use crate::runtime::log_writer::LogWriter;
use std::io;
use std::os::windows::io::OwnedHandle;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};

/// Handle to a supervised process tree. Dropping it closes the Job Object,
/// which terminates the whole tree via `KILL_ON_JOB_CLOSE`.
pub struct ManagedProcess {
    pub(super) job: Box<dyn JobControl>,
    pub(super) process: OwnedHandle,
    pub(super) pid: u32,
    pub(super) cancel_file: PathBuf,
    pub(super) grace_period: Duration,
    pub(super) cancel_reason: Option<CancelReason>,
    /// Set when the cancel marker is created; the single deadline covers the
    /// main process and the whole managed tree (including output drain).
    pub(super) cancel_deadline: Option<Instant>,
    pub(super) reader_tracker: Arc<ReaderTracker>,
    pub(super) stdout_thread: Option<JoinHandle<DrainStats>>,
    pub(super) stderr_thread: Option<JoinHandle<DrainStats>>,
    pub(super) log: Option<Arc<Mutex<LogWriter>>>,
}

impl ManagedProcess {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn cancel_reason(&self) -> Option<CancelReason> {
        self.cancel_reason
    }

    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn grace_period(&self) -> Duration {
        self.grace_period
    }

    /// Wait up to `timeout` for the main process to exit; `None` on timeout.
    pub fn wait_for_exit(&self, timeout: Duration) -> io::Result<Option<u32>> {
        let timeout_ms = if timeout.as_millis() >= INFINITE as u128 {
            INFINITE - 1
        } else {
            timeout.as_millis() as u32
        };
        let result = unsafe { WaitForSingleObject(raw_handle(&self.process), timeout_ms) };
        if result == WAIT_OBJECT_0 {
            Ok(Some(self.exit_code()?))
        } else if result == WAIT_TIMEOUT {
            Ok(None)
        } else {
            Err(io::Error::last_os_error())
        }
    }

    pub(super) fn exit_code(&self) -> io::Result<u32> {
        let mut code = 0u32;
        unsafe { GetExitCodeProcess(raw_handle(&self.process), &mut code) }
            .map_err(|error| os_error("GetExitCodeProcess", error))?;
        Ok(code)
    }

    /// Wait for the main process to exit and for output to reach EOF, then
    /// report the outcome. A natural exit waits for drainers only up to
    /// [`NATURAL_EXIT_DRAIN_TIMEOUT`] before terminating lingering descendants;
    /// a wait after [`request_cancel`](Self::request_cancel) is bounded by the
    /// same grace deadline as [`stop`](Self::stop).
    pub fn wait(self) -> io::Result<ProcessOutcome> {
        if let Some(deadline) = self.cancel_deadline {
            return self.finish_cancelled(deadline);
        }
        let result = unsafe { WaitForSingleObject(raw_handle(&self.process), INFINITE) };
        if result != WAIT_OBJECT_0 {
            return Err(io::Error::last_os_error());
        }
        let exit_code = self.exit_code()?;
        // Bounded cleanup: descendants may keep the inherited pipes open after
        // the main process exited. Wait for EOF within the window; if they are
        // still alive, terminate only this job's tree, then join the readers.
        let drain_deadline = Instant::now() + NATURAL_EXIT_DRAIN_TIMEOUT;
        let _forced = self.drain_or_terminate(drain_deadline)?;
        self.finish_with_exit_code(exit_code, StopMode::Natural)
    }

    /// Wait for both readers to reach EOF, flush the log, and build the outcome.
    pub(super) fn finish_with_exit_code(
        mut self,
        exit_code: u32,
        stop_mode: StopMode,
    ) -> io::Result<ProcessOutcome> {
        let stdout_thread = self.stdout_thread.take();
        let stderr_thread = self.stderr_thread.take();
        let stdout = join_reader(stdout_thread, "stdout")?;
        let stderr = join_reader(stderr_thread, "stderr")?;
        let mut logging_degraded = false;
        let mut log_truncated = false;
        if let Some(log) = &self.log {
            let mut guard = log.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let _ = guard.flush();
            let status = guard.status();
            logging_degraded = status.degraded;
            log_truncated = status.truncated;
        }
        let cancel_reason = self.cancel_reason;
        Ok(ProcessOutcome {
            pid: self.pid,
            exit_code,
            stop_mode,
            cancel_reason,
            stdout,
            stderr,
            logging_degraded,
            log_truncated,
        })
    }
}
