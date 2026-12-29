use std::fmt;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

/// Exit code reported for processes terminated by `TerminateJobObject`
/// (`STATUS_CONTROL_C_EXIT`, also used for forced shutdown).
pub const JOB_TERMINATED_EXIT_CODE: u32 = 0xC000_013A;
/// Exit code used when a still-suspended process is torn down after a failed
/// job assignment or resume; it never executes script code.
pub const LAUNCH_FAILURE_EXIT_CODE: u32 = 1;
/// After a natural main-process exit, the output drainers wait at most this
/// long for descendants to close the inherited stdout/stderr pipes before the
/// owned Job Object is terminated and the readers are joined. The window must
/// stay comfortably above the 600 ms late-output fixture.
pub const NATURAL_EXIT_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) const MAX_COMMAND_LINE_UTF16: usize = 32_767;
pub(super) const MAX_LAUNCH_ARGS: usize = 128;
pub(super) const READ_CHUNK_BYTES: usize = 16 * 1024;

/// Stop reasons allowed by the cooperative cancellation protocol (doc/03 §8.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CancelReason {
    User,
    Timeout,
    Shutdown,
    Restart,
}

impl CancelReason {
    pub const ALL: [CancelReason; 4] = [
        CancelReason::User,
        CancelReason::Timeout,
        CancelReason::Shutdown,
        CancelReason::Restart,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            CancelReason::User => "user",
            CancelReason::Timeout => "timeout",
            CancelReason::Shutdown => "shutdown",
            CancelReason::Restart => "restart",
        }
    }
}

impl fmt::Display for CancelReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Result of asking a running process to stop cooperatively.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelRequest {
    /// The cancel marker was created and the reason is now locked.
    Created(CancelReason),
    /// A stop was already requested; the first accepted reason stays locked.
    AlreadyRequested(CancelReason),
}

/// How the supervised process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopMode {
    /// Exited on its own without any cancel request.
    Natural,
    /// Exited after the cancel marker was created, within the grace period.
    Graceful,
    /// Grace period elapsed and the owned Job Object was terminated.
    Terminated,
}

/// Reader statistics for one drained pipe.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DrainStats {
    pub lines: usize,
    pub truncated_lines: usize,
    pub invalid_utf8_lines: usize,
}

/// Final result after the process exited and both readers reached EOF.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessOutcome {
    pub pid: u32,
    pub exit_code: u32,
    pub stop_mode: StopMode,
    pub cancel_reason: Option<CancelReason>,
    pub stdout: DrainStats,
    pub stderr: DrainStats,
    pub logging_degraded: bool,
    pub log_truncated: bool,
}

/// Errors from preparing or launching a confirmed launch specification.
#[derive(Debug)]
pub enum LaunchError {
    InvalidInput { field: &'static str, message: String },
    CancelFileAlreadyExists(PathBuf),
    JobCreate(io::Error),
    PipeCreate(io::Error),
    ThreadAttribute(io::Error),
    EnvironmentBlock(String),
    ProcessCreate(io::Error),
    JobAssign(io::Error),
    Resume(io::Error),
    ReaderThread(io::Error),
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LaunchError::InvalidInput { field, message } => {
                write!(f, "invalid launch {field}: {message}")
            }
            LaunchError::CancelFileAlreadyExists(path) => {
                write!(f, "cancel file already exists: {}", path.display())
            }
            LaunchError::JobCreate(e) => write!(f, "create job object: {e}"),
            LaunchError::PipeCreate(e) => write!(f, "create pipe: {e}"),
            LaunchError::ThreadAttribute(e) => write!(f, "prepare process attributes: {e}"),
            LaunchError::EnvironmentBlock(message) => {
                write!(f, "build environment block: {message}")
            }
            LaunchError::ProcessCreate(e) => write!(f, "create process: {e}"),
            LaunchError::JobAssign(e) => write!(f, "assign process to job: {e}"),
            LaunchError::Resume(e) => write!(f, "resume process: {e}"),
            LaunchError::ReaderThread(e) => write!(f, "start output reader: {e}"),
        }
    }
}

impl std::error::Error for LaunchError {}

pub(super) fn invalid(field: &'static str, message: impl Into<String>) -> LaunchError {
    LaunchError::InvalidInput {
        field,
        message: message.into(),
    }
}

pub(super) fn os_error(operation: &str, error: windows::core::Error) -> io::Error {
    io::Error::other(format!("{operation} failed: {error}"))
}
