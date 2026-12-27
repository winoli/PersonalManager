//! Windows process supervision: suspended creation, Job Object binding before
//! resume, independent stdout/stderr draining through [`LineFramer`],
//! cooperative cancellation files and grace-period Job Object termination
//! (doc/01 §6.4–6.7, doc/02 §9.2–9.4, doc/03 §5–9).
//!
//! The supervisor never accepts raw command strings: [`LaunchSpec`] can only be
//! built from a confirmed [`ResolvedExecutable`], its frozen argument array,
//! a canonical working directory and the injected `PM_*` environment from the
//! context builder. Arguments are quoted into a `CreateProcessW` command line
//! and are never interpreted by a shell.
#![allow(dead_code)]

use crate::platform::windows::job::{JobControl, JobObject};
use crate::protocol::framer::{FramedLine, LineFramer, Stream};
use crate::protocol::path_resolver::{validate_local_drive_absolute_path, ResolvedExecutable};
use crate::runtime::log_writer::LogWriter;
use chrono::{SecondsFormat, Utc};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    SetHandleInformation, HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
    InitializeProcThreadAttributeList, ResumeThread, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW, CREATE_SUSPENDED,
    CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, INFINITE,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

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

const MAX_COMMAND_LINE_UTF16: usize = 32_767;
const MAX_LAUNCH_ARGS: usize = 128;
const READ_CHUNK_BYTES: usize = 16 * 1024;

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

fn invalid(field: &'static str, message: impl Into<String>) -> LaunchError {
    LaunchError::InvalidInput {
        field,
        message: message.into(),
    }
}

fn os_error(operation: &str, error: windows::core::Error) -> io::Error {
    io::Error::other(format!("{operation} failed: {error}"))
}

/// Confirmed, frozen launch input for one run. Fields are private so callers
/// must go through [`LaunchSpec::from_resolved`], which re-validates the
/// resolved executable, canonical working directory, argv array and the
/// context builder's `PM_*` environment before anything can be spawned.
#[derive(Clone)]
pub struct LaunchSpec {
    executable: PathBuf,
    working_dir: PathBuf,
    environment: BTreeMap<String, String>,
    cancel_file: PathBuf,
    grace_period: Duration,
    command_line: String,
}

impl LaunchSpec {
    /// Validate and freeze a confirmed resolved entry and its runtime context.
    pub fn from_resolved(
        executable: &ResolvedExecutable,
        args: &[String],
        working_dir: &Path,
        environment: &BTreeMap<String, String>,
        grace_period: Duration,
    ) -> Result<Self, LaunchError> {
        let executable_path =
            normalize_canonical_local_path(&executable.resolved_path, false, "executable")?;
        if args.len() > MAX_LAUNCH_ARGS {
            return Err(invalid(
                "args",
                format!("too many arguments (max {MAX_LAUNCH_ARGS})"),
            ));
        }
        for arg in args {
            if arg.contains('\0') {
                return Err(invalid("args", "argument contains NUL"));
            }
        }
        let command_line = format_command_line(&executable_path, args)?;
        if command_line.encode_utf16().count() + 1 > MAX_COMMAND_LINE_UTF16 {
            return Err(invalid(
                "args",
                "command line exceeds 32767 UTF-16 code units",
            ));
        }
        let working_dir = normalize_canonical_local_path(working_dir, true, "workingDir")?;
        validate_environment(environment)?;
        let cancel_text = match environment.get("PM_CANCEL_FILE") {
            Some(value) if !value.is_empty() => value,
            _ => return Err(invalid("environment", "PM_CANCEL_FILE is missing")),
        };
        let cancel_file = PathBuf::from(cancel_text);
        validate_cancel_file_path(&cancel_file)?;
        Ok(Self {
            executable: executable_path,
            working_dir,
            environment: environment.clone(),
            cancel_file,
            grace_period,
            command_line,
        })
    }

    pub fn executable(&self) -> &Path {
        &self.executable
    }

    pub fn working_dir(&self) -> &Path {
        &self.working_dir
    }

    pub fn cancel_file(&self) -> &Path {
        &self.cancel_file
    }

    pub fn grace_period(&self) -> Duration {
        self.grace_period
    }

    pub fn command_line(&self) -> &str {
        &self.command_line
    }
}

const REQUIRED_ENV_KEYS: [&str; 6] = [
    "PM_PROTOCOL_VERSION",
    "PM_CONTEXT_FILE",
    "PM_PACKAGE_DIR",
    "PM_RUN_DIR",
    "PM_CANCEL_FILE",
    "PM_RUN_ID",
];

fn strip_verbatim_local(raw: &Path) -> Result<PathBuf, String> {
    let text = raw
        .to_str()
        .ok_or_else(|| "path is not valid Unicode".to_string())?;
    if text.contains('\0') {
        return Err("path contains NUL".to_string());
    }
    let stripped = text.strip_prefix("\\\\?\\").unwrap_or(text);
    validate_local_drive_absolute_path(stripped).map_err(|error| error.to_string())?;
    Ok(PathBuf::from(stripped))
}

fn normalize_canonical_local_path(
    path: &Path,
    want_dir: bool,
    field: &'static str,
) -> Result<PathBuf, LaunchError> {
    let normalized = strip_verbatim_local(path).map_err(|message| invalid(field, message))?;
    let metadata = fs::metadata(&normalized)
        .map_err(|error| invalid(field, format!("path is not accessible: {error}")))?;
    if want_dir {
        if !metadata.is_dir() {
            return Err(invalid(field, "path is not a directory"));
        }
    } else if !metadata.is_file() {
        return Err(invalid(field, "path is not a file"));
    }
    let canonical = fs::canonicalize(&normalized)
        .map_err(|error| invalid(field, format!("cannot canonicalize path: {error}")))?;
    let canonical = strip_verbatim_local(&canonical).map_err(|message| invalid(field, message))?;
    let left = normalized.to_string_lossy().to_ascii_lowercase();
    let right = canonical.to_string_lossy().to_ascii_lowercase();
    if left != right {
        return Err(invalid(field, "path is not canonical"));
    }
    Ok(normalized)
}

fn validate_environment(environment: &BTreeMap<String, String>) -> Result<(), LaunchError> {
    for (key, value) in environment {
        let key_ok = key.starts_with("PM_")
            && key
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
        if !key_ok {
            return Err(invalid(
                "environment",
                format!("environment key `{key}` is not an injected PM_* variable"),
            ));
        }
        if value.contains('\0') {
            return Err(invalid(
                "environment",
                format!("environment value for `{key}` contains NUL"),
            ));
        }
    }
    for key in REQUIRED_ENV_KEYS {
        if environment
            .get(key)
            .map(|value| value.is_empty())
            .unwrap_or(true)
        {
            return Err(invalid(
                "environment",
                format!("required environment variable `{key}` is missing or empty"),
            ));
        }
    }
    Ok(())
}

fn validate_cancel_file_path(path: &Path) -> Result<(), LaunchError> {
    let text = path
        .to_str()
        .ok_or_else(|| invalid("cancelFile", "cancel file path is not valid Unicode"))?;
    validate_local_drive_absolute_path(text)
        .map_err(|error| invalid("cancelFile", error.to_string()))?;
    if path
        .components()
        .any(|component| matches!(component, Component::CurDir | Component::ParentDir))
    {
        return Err(invalid(
            "cancelFile",
            "cancel file path must be normalized",
        ));
    }
    Ok(())
}

fn quote_arg(arg: &str) -> String {
    let needs_quotes = arg.is_empty() || arg.chars().any(|c| c == ' ' || c == '\t' || c == '"');
    if !needs_quotes {
        return arg.to_string();
    }
    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    quoted.push('\\');
                }
                quoted.push('"');
                backslashes = 0;
            }
            other => {
                for _ in 0..backslashes {
                    quoted.push('\\');
                }
                quoted.push(other);
                backslashes = 0;
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        quoted.push('\\');
    }
    quoted.push('"');
    quoted
}

/// Quote one argument using the MSVC `CommandLineToArgvW` rules; never shell
/// interpolation or concatenation.
pub fn format_command_line(executable: &Path, args: &[String]) -> Result<String, LaunchError> {
    let executable_text = executable
        .to_str()
        .ok_or_else(|| invalid("executable", "executable path is not valid Unicode"))?;
    if executable_text.contains('\0') {
        return Err(invalid("executable", "executable path contains NUL"));
    }
    let mut line = quote_arg(executable_text);
    for arg in args {
        if arg.contains('\0') {
            return Err(invalid("args", "argument contains NUL"));
        }
        line.push(' ');
        line.push_str(&quote_arg(arg));
    }
    Ok(line)
}

/// Observer receiving every framed line (after it was written to the disk log).
pub type LineObserver = Arc<dyn Fn(FramedLine) + Send + Sync>;

fn raw_handle(handle: &OwnedHandle) -> HANDLE {
    HANDLE(handle.as_raw_handle())
}

fn set_inheritable(handle: &OwnedHandle, inheritable: bool) -> io::Result<()> {
    let flags = if inheritable {
        HANDLE_FLAG_INHERIT
    } else {
        HANDLE_FLAGS(0)
    };
    unsafe { SetHandleInformation(raw_handle(handle), HANDLE_FLAG_INHERIT.0, flags) }
        .map_err(|error| os_error("SetHandleInformation", error))
}

fn create_pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    let mut read = HANDLE(std::ptr::null_mut());
    let mut write = HANDLE(std::ptr::null_mut());
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: std::ptr::null_mut(),
        bInheritHandle: windows::core::BOOL(1),
    };
    unsafe { CreatePipe(&mut read, &mut write, Some(&attributes), 0) }
        .map_err(|error| os_error("CreatePipe", error))?;
    Ok((
        unsafe { OwnedHandle::from_raw_handle(read.0) },
        unsafe { OwnedHandle::from_raw_handle(write.0) },
    ))
}

struct PipeSet {
    stdin_read: OwnedHandle,
    stdin_write: OwnedHandle,
    stdout_read: OwnedHandle,
    stdout_write: OwnedHandle,
    stderr_read: OwnedHandle,
    stderr_write: OwnedHandle,
}

impl PipeSet {
    fn create() -> io::Result<Self> {
        let (stdin_read, stdin_write) = create_pipe()?;
        let (stdout_read, stdout_write) = create_pipe()?;
        let (stderr_read, stderr_write) = create_pipe()?;
        // Child-side ends stay inheritable; parent-only ends never leak into
        // the child (further restricted by PROC_THREAD_ATTRIBUTE_HANDLE_LIST).
        set_inheritable(&stdin_write, false)?;
        set_inheritable(&stdout_read, false)?;
        set_inheritable(&stderr_read, false)?;
        Ok(Self {
            stdin_read,
            stdin_write,
            stdout_read,
            stdout_write,
            stderr_read,
            stderr_write,
        })
    }
}

struct AttributeList {
    _buffer: Vec<u64>,
    ptr: LPPROC_THREAD_ATTRIBUTE_LIST,
}

impl AttributeList {
    /// Build a process/thread attribute list limiting handle inheritance to
    /// exactly `handles` (stdin/stdout/stderr); the Job handle is never inherited.
    fn with_handle_list(handles: &[HANDLE]) -> io::Result<Self> {
        unsafe {
            let mut size = 0usize;
            let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
            if size == 0 {
                return Err(io::Error::other("InitializeProcThreadAttributeList returned zero size"));
            }
            let words = size.div_ceil(size_of::<u64>());
            let mut buffer = vec![0u64; words];
            let ptr = LPPROC_THREAD_ATTRIBUTE_LIST(buffer.as_mut_ptr() as *mut c_void);
            InitializeProcThreadAttributeList(Some(ptr), 1, None, &mut size)
                .map_err(|error| os_error("InitializeProcThreadAttributeList", error))?;
            let list = Self {
                _buffer: buffer,
                ptr,
            };
            UpdateProcThreadAttribute(
                list.ptr,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(handles.as_ptr() as *const c_void),
                std::mem::size_of_val(handles),
                None,
                None,
            )
            .map_err(|error| os_error("UpdateProcThreadAttribute", error))?;
            Ok(list)
        }
    }
}

impl Drop for AttributeList {
    fn drop(&mut self) {
        if !self.ptr.0.is_null() {
            unsafe { DeleteProcThreadAttributeList(self.ptr) };
        }
    }
}

fn build_environment_block(
    injected: &BTreeMap<String, String>,
) -> Result<Vec<u16>, LaunchError> {
    let mut entries: Vec<(String, Vec<u16>)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for (key, value) in std::env::vars_os() {
        let key_text = key.to_string_lossy();
        if key_text.is_empty() || key_text.starts_with('=') || key_text.contains('\0') {
            continue;
        }
        let mut unit: Vec<u16> = key.encode_wide().collect();
        unit.push(b'=' as u16);
        unit.extend(value.encode_wide());
        let upper = key_text.to_ascii_uppercase();
        match index.get(&upper) {
            Some(&position) => entries[position].1 = unit,
            None => {
                index.insert(upper.clone(), entries.len());
                entries.push((upper, unit));
            }
        }
    }
    for (key, value) in injected {
        if key.is_empty() || key.contains('=') || key.contains('\0') || value.contains('\0') {
            return Err(LaunchError::EnvironmentBlock(format!(
                "invalid environment entry `{key}`"
            )));
        }
        let mut unit: Vec<u16> = key.encode_utf16().collect();
        unit.push(b'=' as u16);
        unit.extend(value.encode_utf16());
        let upper = key.to_ascii_uppercase();
        match index.get(&upper) {
            Some(&position) => entries[position].1 = unit,
            None => {
                index.insert(upper.clone(), entries.len());
                entries.push((upper, unit));
            }
        }
    }
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    let mut block: Vec<u16> = Vec::new();
    for (_, unit) in entries {
        block.extend_from_slice(&unit);
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}

/// Coordinates bounded waiting for the two drain threads without busy polling.
struct ReaderTracker {
    finished: Mutex<usize>,
    done: Condvar,
    total: usize,
}

impl ReaderTracker {
    fn new(total: usize) -> Arc<Self> {
        Arc::new(Self {
            finished: Mutex::new(0),
            done: Condvar::new(),
            total,
        })
    }

    fn mark_finished(&self) {
        let mut finished = self
            .finished
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *finished += 1;
        self.done.notify_all();
    }

    /// Block until every reader reached EOF or `deadline` elapses. Returns
    /// `true` when all readers finished.
    fn wait_until(&self, deadline: Instant) -> bool {
        let mut finished = self
            .finished
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if *finished >= self.total {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            let (guard, timeout) = self
                .done
                .wait_timeout(finished, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            finished = guard;
            if timeout.timed_out() && *finished < self.total {
                return false;
            }
        }
    }
}

/// Marks the reader as finished even if its thread unwinds.
struct ReaderDoneGuard(Arc<ReaderTracker>);

impl Drop for ReaderDoneGuard {
    fn drop(&mut self) {
        self.0.mark_finished();
    }
}

fn spawn_reader(
    stream: Stream,
    file: File,
    log: Option<Arc<Mutex<LogWriter>>>,
    observer: Option<LineObserver>,
    tracker: Arc<ReaderTracker>,
) -> io::Result<JoinHandle<DrainStats>> {
    std::thread::Builder::new()
        .name(format!("pm-drain-{stream}"))
        .spawn(move || {
            let _done = ReaderDoneGuard(tracker);
            drain_stream(stream, file, log, observer)
        })
}

fn drain_stream(
    stream: Stream,
    file: File,
    log: Option<Arc<Mutex<LogWriter>>>,
    observer: Option<LineObserver>,
) -> DrainStats {
    let mut reader = io::BufReader::with_capacity(READ_CHUNK_BYTES, file);
    let mut framer = LineFramer::new();
    let mut stats = DrainStats::default();
    let mut buffer = vec![0u8; READ_CHUNK_BYTES];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                for line in framer.push(stream, &buffer[..read]) {
                    emit_line(line, &log, observer.as_ref(), &mut stats);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    if let Some(line) = framer.finish_stream(stream) {
        emit_line(line, &log, observer.as_ref(), &mut stats);
    }
    stats
}

fn emit_line(
    line: FramedLine,
    log: &Option<Arc<Mutex<LogWriter>>>,
    observer: Option<&LineObserver>,
    stats: &mut DrainStats,
) {
    stats.lines += 1;
    if line.truncated {
        stats.truncated_lines += 1;
    }
    if line.invalid_utf8 {
        stats.invalid_utf8_lines += 1;
    }
    if let Some(log) = log {
        let mut guard = log.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = guard.append_line(line.stream, &line.text);
    }
    if let Some(observer) = observer {
        observer(line);
    }
}

fn join_reader(handle: Option<JoinHandle<DrainStats>>, name: &str) -> io::Result<DrainStats> {
    match handle {
        Some(handle) => handle.join().map_err(|_| {
            io::Error::other(format!("{name} reader thread panicked"))
        }),
        None => Ok(DrainStats::default()),
    }
}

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

/// Spawn `spec` in its own Job Object: create suspended, assign, resume, then
/// start independent stdout/stderr drain threads.
pub fn spawn(
    spec: LaunchSpec,
    log: Option<Arc<Mutex<LogWriter>>>,
    observer: Option<LineObserver>,
) -> Result<ManagedProcess, LaunchError> {
    let backend = LaunchBackend {
        create_job: &real_create_job,
        resume_thread: &resume_main_thread,
        after_create_suspended: None,
    };
    spawn_with_backend(spec, log, observer, backend)
}

fn real_create_job() -> io::Result<Box<dyn JobControl>> {
    Ok(Box::new(JobObject::create()?))
}

fn resume_main_thread(thread: HANDLE) -> io::Result<()> {
    let previous = unsafe { ResumeThread(thread) };
    if previous == u32::MAX {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

struct LaunchBackend<'a> {
    create_job: &'a dyn Fn() -> io::Result<Box<dyn JobControl>>,
    resume_thread: &'a dyn Fn(HANDLE) -> io::Result<()>,
    after_create_suspended: Option<&'a dyn Fn(u32)>,
}

fn spawn_with_backend(
    spec: LaunchSpec,
    log: Option<Arc<Mutex<LogWriter>>>,
    observer: Option<LineObserver>,
    backend: LaunchBackend<'_>,
) -> Result<ManagedProcess, LaunchError> {
    // doc/03 §8.1: the cancel marker must not exist when the process starts.
    if spec.cancel_file.exists() {
        return Err(LaunchError::CancelFileAlreadyExists(
            spec.cancel_file.clone(),
        ));
    }
    // doc/02 §9.2 step 8: job first (KILL_ON_JOB_CLOSE), then suspended process.
    let job = (backend.create_job)().map_err(LaunchError::JobCreate)?;
    let PipeSet {
        stdin_read,
        stdin_write,
        stdout_read,
        stdout_write,
        stderr_read,
        stderr_write,
    } = PipeSet::create().map_err(LaunchError::PipeCreate)?;

    let exe_wide: Vec<u16> = spec
        .executable
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let cwd_wide: Vec<u16> = spec
        .working_dir
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut cmd_wide: Vec<u16> = spec
        .command_line
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut env_block = build_environment_block(&spec.environment)?;

    let stdin_handle = raw_handle(&stdin_read);
    let stdout_handle = raw_handle(&stdout_write);
    let stderr_handle = raw_handle(&stderr_write);
    let child_handles = [stdin_handle, stdout_handle, stderr_handle];
    let attributes =
        AttributeList::with_handle_list(&child_handles).map_err(LaunchError::ThreadAttribute)?;

    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = stdin_handle;
    startup.StartupInfo.hStdOutput = stdout_handle;
    startup.StartupInfo.hStdError = stderr_handle;
    startup.lpAttributeList = attributes.ptr;

    let mut process_info = PROCESS_INFORMATION::default();
    // doc/02 §9.2 step 9: CREATE_SUSPENDED | CREATE_NEW_PROCESS_GROUP; no
    // CREATE_BREAKAWAY_FROM_JOB, no shell, stdin/stdout/stderr piped.
    let creation_flags = CREATE_SUSPENDED
        | CREATE_NEW_PROCESS_GROUP
        | CREATE_UNICODE_ENVIRONMENT
        | EXTENDED_STARTUPINFO_PRESENT
        | CREATE_NO_WINDOW;
    let created = unsafe {
        CreateProcessW(
            PCWSTR(exe_wide.as_ptr()),
            Some(PWSTR(cmd_wide.as_mut_ptr())),
            None,
            None,
            true,
            creation_flags,
            Some(env_block.as_mut_ptr() as *const c_void),
            PCWSTR(cwd_wide.as_ptr()),
            &startup.StartupInfo,
            &mut process_info,
        )
    };
    if let Err(error) = created {
        return Err(LaunchError::ProcessCreate(os_error(
            "CreateProcessW",
            error,
        )));
    }

    // Every handle below is owned immediately so any later failure closes them.
    let process = unsafe { OwnedHandle::from_raw_handle(process_info.hProcess.0) };
    let thread = unsafe { OwnedHandle::from_raw_handle(process_info.hThread.0) };
    let pid = process_info.dwProcessId;
    drop(attributes);
    // Close parent copies of child-side ends; closing the stdin write end gives
    // the script immediate EOF (doc/03 §5.4).
    drop(stdin_read);
    drop(stdin_write);
    drop(stdout_write);
    drop(stderr_write);

    if let Some(hook) = backend.after_create_suspended {
        hook(pid);
    }

    // doc/02 §9.2 step 10 / doc/03 §8.4: bind while the main thread is still
    // suspended. On failure terminate the entry process before it can execute.
    if let Err(error) = job.assign(raw_handle(&process)) {
        unsafe {
            let _ = TerminateProcess(raw_handle(&process), LAUNCH_FAILURE_EXIT_CODE);
            let _ = WaitForSingleObject(raw_handle(&process), 5_000);
        }
        return Err(LaunchError::JobAssign(error));
    }

    // doc/02 §9.2 step 11: resume only after successful job assignment.
    if let Err(error) = (backend.resume_thread)(raw_handle(&thread)) {
        let _ = job.terminate(LAUNCH_FAILURE_EXIT_CODE);
        unsafe {
            let _ = TerminateProcess(raw_handle(&process), LAUNCH_FAILURE_EXIT_CODE);
            let _ = WaitForSingleObject(raw_handle(&process), 5_000);
        }
        return Err(LaunchError::Resume(error));
    }
    drop(thread);

    let cancel_file = spec.cancel_file.clone();
    let grace_period = spec.grace_period;
    let stdout_file = File::from(stdout_read);
    let stderr_file = File::from(stderr_read);
    let reader_tracker = ReaderTracker::new(2);
    let stdout_thread = match spawn_reader(
        Stream::Stdout,
        stdout_file,
        log.clone(),
        observer.clone(),
        reader_tracker.clone(),
    ) {
        Ok(thread) => thread,
        Err(error) => {
            let _ = job.terminate(LAUNCH_FAILURE_EXIT_CODE);
            unsafe {
                let _ = WaitForSingleObject(raw_handle(&process), 5_000);
            }
            return Err(LaunchError::ReaderThread(error));
        }
    };
    let stderr_thread = match spawn_reader(
        Stream::Stderr,
        stderr_file,
        log.clone(),
        observer,
        reader_tracker.clone(),
    ) {
        Ok(thread) => thread,
        Err(error) => {
            let _ = job.terminate(LAUNCH_FAILURE_EXIT_CODE);
            unsafe {
                let _ = WaitForSingleObject(raw_handle(&process), 5_000);
            }
            let _ = stdout_thread.join();
            return Err(LaunchError::ReaderThread(error));
        }
    };

    Ok(ManagedProcess {
        job,
        process,
        pid,
        cancel_file,
        grace_period,
        cancel_reason: None,
        cancel_deadline: None,
        reader_tracker,
        stdout_thread: Some(stdout_thread),
        stderr_thread: Some(stderr_thread),
        log,
    })
}

/// Handle to a supervised process tree. Dropping it closes the Job Object,
/// which terminates the whole tree via `KILL_ON_JOB_CLOSE`.
pub struct ManagedProcess {
    job: Box<dyn JobControl>,
    process: OwnedHandle,
    pid: u32,
    cancel_file: PathBuf,
    grace_period: Duration,
    cancel_reason: Option<CancelReason>,
    /// Set when the cancel marker is created; the single deadline covers the
    /// main process and the whole managed tree (including output drain).
    cancel_deadline: Option<Instant>,
    reader_tracker: Arc<ReaderTracker>,
    stdout_thread: Option<JoinHandle<DrainStats>>,
    stderr_thread: Option<JoinHandle<DrainStats>>,
    log: Option<Arc<Mutex<LogWriter>>>,
}

impl ManagedProcess {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn cancel_reason(&self) -> Option<CancelReason> {
        self.cancel_reason
    }

    pub fn grace_period(&self) -> Duration {
        self.grace_period
    }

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

    fn exit_code(&self) -> io::Result<u32> {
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
    fn finish_cancelled(self, deadline: Instant) -> io::Result<ProcessOutcome> {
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
    fn drain_or_terminate(&self, deadline: Instant) -> io::Result<bool> {
        if self.reader_tracker.wait_until(deadline) {
            return Ok(false);
        }
        self.job.terminate(JOB_TERMINATED_EXIT_CODE)?;
        Ok(true)
    }

    /// Wait for both readers to reach EOF, flush the log, and build the outcome.
    fn finish_with_exit_code(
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

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::protocol::path_resolver::{resolve_executable, WindowsPathEnv};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex as StdMutex;
    use std::time::Instant;
    use uuid::Uuid;

    pub(crate) const FIXTURE_TEST: &str = "runtime::process_supervisor::tests::fixture_entry";
    static PROCESS_TEST_LOCK: StdMutex<()> = StdMutex::new(());
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

    pub(crate) fn lock_process_tests() -> std::sync::MutexGuard<'static, ()> {
        PROCESS_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn canon_plain(path: &Path) -> PathBuf {
        let canonical = fs::canonicalize(path)
            .unwrap_or_else(|e| panic!("canonicalize {}: {e}", path.display()));
        let text = canonical.to_string_lossy();
        let stripped = text.strip_prefix("\\\\?\\").unwrap_or(&text);
        PathBuf::from(stripped)
    }

    pub(crate) fn current_exe_plain() -> PathBuf {
        canon_plain(&std::env::current_exe().unwrap())
    }

    pub(crate) struct TempRoot {
        path: PathBuf,
    }

    impl TempRoot {
        pub(crate) fn new(name: &str) -> Self {
            let raw = std::env::temp_dir()
                .join("personal-manager-tests")
                .join(format!(
                    "{name}-{}-{}",
                    std::process::id(),
                    NEXT_TEMP.fetch_add(1, Ordering::SeqCst)
                ));
            let _ = fs::remove_dir_all(&raw);
            fs::create_dir_all(&raw).unwrap();
            let path = canon_plain(&raw);
            Self { path }
        }

        pub(crate) fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    pub(crate) fn wait_until(mut condition: impl FnMut() -> bool, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if condition() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    pub(crate) fn process_alive(pid: u32) -> bool {
        use windows::Win32::Foundation::WAIT_TIMEOUT;
        use windows::Win32::System::Threading::{
            OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
        };
        let handle = match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
            Ok(handle) => handle,
            Err(_) => return false,
        };
        let owned = unsafe { OwnedHandle::from_raw_handle(handle.0) };
        let wait = unsafe { WaitForSingleObject(HANDLE(owned.as_raw_handle()), 0) };
        wait == WAIT_TIMEOUT
    }

    pub(crate) fn current_handle_count() -> u32 {
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessHandleCount};
        let mut count = 0u32;
        let result = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) };
        assert!(result.is_ok(), "GetProcessHandleCount failed");
        count
    }

    pub(crate) fn fixture_args() -> Vec<String> {
        vec![
            "--exact".into(),
            FIXTURE_TEST.into(),
            "--ignored".into(),
            "--nocapture".into(),
            "--test-threads=1".into(),
        ]
    }

    pub(crate) fn fixture_command(mode: &str) -> Command {
        let mut command = Command::new(current_exe_plain());
        command
            .args(fixture_args())
            .env("PM_FIXTURE_MODE", mode)
            .stdin(Stdio::null());
        command
    }

    pub(crate) fn fixture_launch(
        root: &Path,
        mode: &str,
        grace: Duration,
        extra_env: &[(&str, String)],
    ) -> LaunchSpec {
        let pkg_dir = root.join("pkg");
        let run_dir = root.join("run");
        fs::create_dir_all(&pkg_dir).unwrap();
        fs::create_dir_all(&run_dir).unwrap();
        let context_file = run_dir.join("context.json");
        fs::write(&context_file, b"{}").unwrap();
        let cancel_file = run_dir.join("cancel.requested");
        let _ = fs::remove_file(&cancel_file);
        let exe = current_exe_plain();
        let resolved = resolve_executable(
            &pkg_dir,
            &exe.to_string_lossy(),
            &WindowsPathEnv::from_vars(None, None),
        )
        .expect("resolve fixture executable");
        let mut environment = BTreeMap::new();
        environment.insert("PM_PROTOCOL_VERSION".to_string(), "1.0".to_string());
        environment.insert(
            "PM_CONTEXT_FILE".to_string(),
            context_file.to_string_lossy().into_owned(),
        );
        environment.insert(
            "PM_PACKAGE_DIR".to_string(),
            pkg_dir.to_string_lossy().into_owned(),
        );
        environment.insert(
            "PM_RUN_DIR".to_string(),
            run_dir.to_string_lossy().into_owned(),
        );
        environment.insert(
            "PM_CANCEL_FILE".to_string(),
            cancel_file.to_string_lossy().into_owned(),
        );
        environment.insert("PM_RUN_ID".to_string(), Uuid::new_v4().to_string());
        environment.insert("PM_FIXTURE_MODE".to_string(), mode.to_string());
        for (key, value) in extra_env {
            environment.insert((*key).to_string(), value.clone());
        }
        LaunchSpec::from_resolved(&resolved, &fixture_args(), root, &environment, grace)
            .expect("valid fixture launch spec")
    }

    #[derive(Clone, Default)]
    pub(crate) struct LineCollector {
        lines: Arc<StdMutex<Vec<FramedLine>>>,
    }

    impl LineCollector {
        pub(crate) fn observer(&self) -> LineObserver {
            let lines = self.lines.clone();
            Arc::new(move |line| {
                lines
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(line);
            })
        }

        pub(crate) fn snapshot(&self) -> Vec<FramedLine> {
            self.lines.lock().unwrap_or_else(|p| p.into_inner()).clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{
        current_exe_plain, current_handle_count, fixture_args, fixture_launch, lock_process_tests,
        process_alive, wait_until, LineCollector, TempRoot,
    };
    use super::*;
    use crate::protocol::path_resolver::{
        resolve_executable, ExecutableOrigin, WindowsPathEnv,
    };
    use crate::runtime::log_writer::{LogQuota, LOG_TRUNCATION_MARKER};
    use std::process::Stdio;
    use std::time::Instant;
    use uuid::Uuid;

    fn resolved_current_exe() -> ResolvedExecutable {
        let exe = current_exe_plain();
        resolve_executable(
            &std::env::temp_dir(),
            &exe.to_string_lossy(),
            &WindowsPathEnv::from_vars(None, None),
        )
        .expect("resolve current test executable")
    }

    fn minimal_env(root: &Path) -> BTreeMap<String, String> {
        let run_dir = root.join("run");
        let pkg_dir = root.join("pkg");
        fs::create_dir_all(&run_dir).unwrap();
        fs::create_dir_all(&pkg_dir).unwrap();
        let mut env = BTreeMap::new();
        env.insert("PM_PROTOCOL_VERSION".into(), "1.0".into());
        env.insert(
            "PM_CONTEXT_FILE".into(),
            run_dir.join("context.json").to_string_lossy().into_owned(),
        );
        env.insert(
            "PM_PACKAGE_DIR".into(),
            pkg_dir.to_string_lossy().into_owned(),
        );
        env.insert(
            "PM_RUN_DIR".into(),
            run_dir.to_string_lossy().into_owned(),
        );
        env.insert(
            "PM_CANCEL_FILE".into(),
            run_dir
                .join("cancel.requested")
                .to_string_lossy()
                .into_owned(),
        );
        env.insert("PM_RUN_ID".into(), Uuid::new_v4().to_string());
        env
    }

    fn expect_spawn_err(result: Result<ManagedProcess, LaunchError>) -> LaunchError {
        match result {
            Ok(_) => panic!("expected spawn to fail"),
            Err(error) => error,
        }
    }

    #[test]
    fn launch_spec_rejects_unresolved_or_unconfirmed_input() {
        let root = TempRoot::new("invalid");
        let exe = resolved_current_exe();
        let args = vec!["--exact".to_string(), "x".to_string()];
        let grace = Duration::from_millis(100);
        let env = minimal_env(root.path());
        assert!(LaunchSpec::from_resolved(&exe, &args, root.path(), &env, grace).is_ok());

        // Executable must be an existing, canonical, local-drive absolute file.
        for (label, bad_path) in [
            ("relative", PathBuf::from("relative\\tool.exe")),
            ("missing", root.path().join("missing.exe")),
            ("directory", root.path().to_path_buf()),
            ("unc", PathBuf::from(r"\\server\share\tool.exe")),
            ("verbatim-unc", PathBuf::from(r"\\?\UNC\server\share\tool.exe")),
            ("device", PathBuf::from(r"\\.\pipe\tool")),
        ] {
            let mut bad = exe.clone();
            bad.resolved_path = bad_path;
            let result = LaunchSpec::from_resolved(&bad, &args, root.path(), &env, grace);
            assert!(
                matches!(result, Err(LaunchError::InvalidInput { field: "executable", .. })),
                "case {label}"
            );
        }

        // Working directory must be an existing canonical directory.
        let file = root.path().join("file.txt");
        fs::write(&file, b"x").unwrap();
        assert!(matches!(
            LaunchSpec::from_resolved(&exe, &args, &file, &env, grace),
            Err(LaunchError::InvalidInput { field: "workingDir", .. })
        ));
        assert!(matches!(
            LaunchSpec::from_resolved(&exe, &args, Path::new("relative"), &env, grace),
            Err(LaunchError::InvalidInput { field: "workingDir", .. })
        ));
        assert!(matches!(
            LaunchSpec::from_resolved(
                &exe,
                &args,
                &root.path().join("missing-dir"),
                &env,
                grace
            ),
            Err(LaunchError::InvalidInput { field: "workingDir", .. })
        ));
        let non_canonical = root.path().join("pkg").join("..").join("pkg");
        assert!(matches!(
            LaunchSpec::from_resolved(&exe, &args, &non_canonical, &env, grace),
            Err(LaunchError::InvalidInput { field: "workingDir", .. })
        ));

        // Arguments stay an array: NUL, too many, or an over-long command line fail.
        assert!(matches!(
            LaunchSpec::from_resolved(&exe, &["bad\0arg".into()], root.path(), &env, grace),
            Err(LaunchError::InvalidInput { field: "args", .. })
        ));
        let too_many: Vec<String> = (0..200).map(|i| i.to_string()).collect();
        assert!(matches!(
            LaunchSpec::from_resolved(&exe, &too_many, root.path(), &env, grace),
            Err(LaunchError::InvalidInput { field: "args", .. })
        ));
        assert!(matches!(
            LaunchSpec::from_resolved(
                &exe,
                &["x".repeat(40_000)],
                root.path(),
                &env,
                grace
            ),
            Err(LaunchError::InvalidInput { field: "args", .. })
        ));

        // Only the complete PM_* context environment is accepted.
        let mut missing = env.clone();
        missing.remove("PM_RUN_ID");
        assert!(matches!(
            LaunchSpec::from_resolved(&exe, &args, root.path(), &missing, grace),
            Err(LaunchError::InvalidInput { field: "environment", .. })
        ));
        let mut empty = env.clone();
        empty.insert("PM_PROTOCOL_VERSION".into(), String::new());
        assert!(matches!(
            LaunchSpec::from_resolved(&exe, &args, root.path(), &empty, grace),
            Err(LaunchError::InvalidInput { field: "environment", .. })
        ));
        let mut foreign = env.clone();
        foreign.insert("PATH".into(), "C:\\evil".into());
        assert!(matches!(
            LaunchSpec::from_resolved(&exe, &args, root.path(), &foreign, grace),
            Err(LaunchError::InvalidInput { field: "environment", .. })
        ));
        let mut nul_value = env.clone();
        nul_value.insert("PM_FIXTURE_VALUE".into(), "a\0b".into());
        assert!(matches!(
            LaunchSpec::from_resolved(&exe, &args, root.path(), &nul_value, grace),
            Err(LaunchError::InvalidInput { field: "environment", .. })
        ));

        // Cancel marker path must be a normalized local-drive absolute path.
        let mut cancel = env.clone();
        cancel.insert("PM_CANCEL_FILE".into(), "relative\\cancel.requested".into());
        assert!(matches!(
            LaunchSpec::from_resolved(&exe, &args, root.path(), &cancel, grace),
            Err(LaunchError::InvalidInput { field: "cancelFile", .. })
        ));
        let mut cancel = env.clone();
        cancel.insert(
            "PM_CANCEL_FILE".into(),
            format!(
                "{}\\..\\other\\cancel.requested",
                root.path().join("run").display()
            ),
        );
        assert!(matches!(
            LaunchSpec::from_resolved(&exe, &args, root.path(), &cancel, grace),
            Err(LaunchError::InvalidInput { field: "cancelFile", .. })
        ));

        // A raw executable declaration with embedded arguments is not a file.
        let mut fake = exe.clone();
        fake.resolved_path = PathBuf::from(r"C:\Windows\System32\cmd.exe /c echo injected");
        fake.origin = ExecutableOrigin::LocalAbsolute;
        assert!(matches!(
            LaunchSpec::from_resolved(&fake, &args, root.path(), &env, grace),
            Err(LaunchError::InvalidInput { field: "executable", .. })
        ));
    }

    #[test]
    fn command_line_quoting_keeps_arguments_separate_and_never_invokes_a_shell() {
        let exe = Path::new(r"C:\Program Files\My Tool\tool.exe");
        let args: Vec<String> = [
            "plain",
            "two words",
            "",
            "a\"b",
            "a\\",
            "a\\\"b",
            "C:\\dir with space\\",
            "x & echo injected > marker.txt | more",
            "%PATH%",
            "tab\there",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        let line = format_command_line(exe, &args).unwrap();
        let expected = [
            r#""C:\Program Files\My Tool\tool.exe""#,
            "plain",
            r#""two words""#,
            r#""""#,
            r#""a\"b""#,
            r#"a\"#,
            r#""a\\\"b""#,
            r#""C:\dir with space\\""#,
            r#""x & echo injected > marker.txt | more""#,
            r#"%PATH%"#,
            "\"tab\there\"",
        ]
        .join(" ");
        assert_eq!(line, expected);
        let lower = line.to_ascii_lowercase();
        assert!(!lower.contains("cmd.exe /c"));
        assert!(!lower.contains("powershell"));
        assert!(format_command_line(exe, &["bad\0arg".into()]).is_err());
        assert_eq!(
            format_command_line(Path::new(r"C:\tool.exe"), &[]).unwrap(),
            r"C:\tool.exe"
        );
    }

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
    fn existing_cancel_file_refuses_launch_before_creating_a_process() {
        let _lock = lock_process_tests();
        let root = TempRoot::new("preexisting-cancel");
        let marker = root.path().join("marker.txt");
        let spec = fixture_launch(
            root.path(),
            "marker",
            Duration::from_secs(2),
            &[("PM_FIXTURE_MARKER", marker.to_string_lossy().into_owned())],
        );
        fs::write(spec.cancel_file(), b"stale").unwrap();
        let error = expect_spawn_err(spawn(spec, None, None));
        assert!(matches!(error, LaunchError::CancelFileAlreadyExists(_)));
        std::thread::sleep(Duration::from_millis(200));
        assert!(!marker.exists());
    }

    #[test]
    fn process_is_created_suspended_bound_to_job_then_resumed() {
        let _lock = lock_process_tests();
        let root = TempRoot::new("suspended");
        let marker = root.path().join("marker.txt");
        let spec = fixture_launch(
            root.path(),
            "marker",
            Duration::from_secs(2),
            &[("PM_FIXTURE_MARKER", marker.to_string_lossy().into_owned())],
        );
        let pid_slot = Arc::new(Mutex::new(None));
        let marker_slot = Arc::new(Mutex::new(None));
        let hook_pid = pid_slot.clone();
        let hook_marker = marker_slot.clone();
        let marker_for_hook = marker.clone();
        let hook = move |pid: u32| {
            std::thread::sleep(Duration::from_millis(350));
            *hook_pid.lock().unwrap() = Some(pid);
            *hook_marker.lock().unwrap() = Some(marker_for_hook.exists());
        };
        let backend = LaunchBackend {
            create_job: &real_create_job,
            resume_thread: &resume_main_thread,
            after_create_suspended: Some(&hook),
        };
        let process = spawn_with_backend(spec, None, None, backend).unwrap();
        let pid = process.pid();
        assert_eq!(*pid_slot.lock().unwrap(), Some(pid));
        assert_eq!(
            *marker_slot.lock().unwrap(),
            Some(false),
            "suspended process must not execute before job assignment and resume"
        );
        let outcome = process.wait().unwrap();
        assert_eq!(outcome.stop_mode, StopMode::Natural);
        assert_eq!(outcome.exit_code, 0);
        assert!(marker.exists(), "process runs only after resume");
    }

    struct FailingAssignJob {
        inner: JobObject,
    }

    impl JobControl for FailingAssignJob {
        fn assign(&self, _process: HANDLE) -> io::Result<()> {
            Err(io::Error::other("simulated assignment failure"))
        }

        fn terminate(&self, exit_code: u32) -> io::Result<()> {
            self.inner.terminate(exit_code)
        }
    }

    #[test]
    fn assignment_failure_terminates_suspended_process_and_closes_handles() {
        let _lock = lock_process_tests();
        let root = TempRoot::new("assign-fail");
        let marker = root.path().join("marker.txt");
        let factory = || -> io::Result<Box<dyn JobControl>> {
            Ok(Box::new(FailingAssignJob {
                inner: JobObject::create()?,
            }))
        };
        let pid_slot = Arc::new(Mutex::new(0u32));
        let mut baseline = 0u32;
        for round in 0..12 {
            let spec = fixture_launch(
                root.path(),
                "marker",
                Duration::from_secs(1),
                &[("PM_FIXTURE_MARKER", marker.to_string_lossy().into_owned())],
            );
            let slot = pid_slot.clone();
            let hook = move |pid: u32| {
                *slot.lock().unwrap() = pid;
            };
            let backend = LaunchBackend {
                create_job: &factory,
                resume_thread: &resume_main_thread,
                after_create_suspended: Some(&hook),
            };
            let error = expect_spawn_err(spawn_with_backend(spec, None, None, backend));
            assert!(matches!(error, LaunchError::JobAssign(_)), "round {round}: {error}");
            let pid = *pid_slot.lock().unwrap();
            assert_ne!(pid, 0);
            assert!(
                wait_until(|| !process_alive(pid), Duration::from_secs(5)),
                "assignment failure left process {pid} alive"
            );
            assert!(!marker.exists(), "process must never run when assignment fails");
            if round == 1 {
                baseline = current_handle_count();
            }
        }
        let after = current_handle_count();
        assert!(
            after <= baseline + 4,
            "handle leak after failed assignments: baseline {baseline}, after {after}"
        );
    }

    #[test]
    fn resume_failure_terminates_job_process_and_closes_handles() {
        let _lock = lock_process_tests();
        let root = TempRoot::new("resume-fail");
        let marker = root.path().join("marker.txt");
        let failing_resume = |_thread: HANDLE| -> io::Result<()> {
            Err(io::Error::other("simulated resume failure"))
        };
        let pid_slot = Arc::new(Mutex::new(0u32));
        let mut baseline = 0u32;
        for round in 0..12 {
            let spec = fixture_launch(
                root.path(),
                "marker",
                Duration::from_secs(1),
                &[("PM_FIXTURE_MARKER", marker.to_string_lossy().into_owned())],
            );
            let cancel_file = spec.cancel_file().to_path_buf();
            let slot = pid_slot.clone();
            let hook = move |pid: u32| {
                *slot.lock().unwrap() = pid;
            };
            let backend = LaunchBackend {
                create_job: &real_create_job,
                resume_thread: &failing_resume,
                after_create_suspended: Some(&hook),
            };
            let error = expect_spawn_err(spawn_with_backend(spec, None, None, backend));
            assert!(matches!(error, LaunchError::Resume(_)), "round {round}: {error}");
            let pid = *pid_slot.lock().unwrap();
            assert_ne!(pid, 0);
            assert!(
                wait_until(|| !process_alive(pid), Duration::from_secs(5)),
                "resume failure left process {pid} alive"
            );
            assert!(!marker.exists(), "process must never run when resume fails");
            assert!(!cancel_file.exists());
            if round == 1 {
                baseline = current_handle_count();
            }
        }
        let after = current_handle_count();
        assert!(
            after <= baseline + 4,
            "handle leak after failed resumes: baseline {baseline}, after {after}"
        );
    }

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

    #[test]
    fn injects_pm_environment_sets_working_directory_and_preserves_argv_boundaries() {
        let _lock = lock_process_tests();
        let root = TempRoot::new("env");
        let report = root.path().join("report.json");
        let injected_value = "value with spaces 中文 & | > %PATH%";
        let spec = fixture_launch(
            root.path(),
            "env",
            Duration::from_secs(2),
            &[
                ("PM_FIXTURE_REPORT", report.to_string_lossy().into_owned()),
                ("PM_FIXTURE_VALUE", injected_value.to_string()),
            ],
        );
        let expected_exe = spec.executable().to_string_lossy().into_owned();
        let expected_args = fixture_args();
        let expected_cwd = spec.working_dir().to_path_buf();
        let expected_cancel = spec.cancel_file().to_string_lossy().into_owned();
        let outcome = spawn(spec, None, None).unwrap().wait().unwrap();
        assert_eq!(outcome.stop_mode, StopMode::Natural);
        assert_eq!(outcome.exit_code, 0);
        let value: serde_json::Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
        let cwd = PathBuf::from(value["cwd"].as_str().unwrap());
        assert_eq!(
            cwd.to_string_lossy().to_ascii_lowercase(),
            expected_cwd.to_string_lossy().to_ascii_lowercase()
        );
        let args: Vec<String> = value["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert_eq!(args.len(), 1 + expected_args.len());
        assert!(
            args[0].eq_ignore_ascii_case(&expected_exe),
            "argv0={} exe={expected_exe}",
            args[0]
        );
        assert_eq!(&args[1..], &expected_args[..]);
        assert_eq!(value["env"]["PM_CANCEL_FILE"], expected_cancel.as_str());
        assert_eq!(value["env"]["PM_FIXTURE_VALUE"], injected_value);
        assert_eq!(value["env"]["PM_PROTOCOL_VERSION"], "1.0");
        assert!(!value["env"]["PM_RUN_ID"].as_str().unwrap().is_empty());
        let system_root = std::env::var("SystemRoot").unwrap_or_default();
        assert_eq!(value["env"]["SystemRoot"], system_root);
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

    // ---- process fixture helper (self-built; spawned with `PM_FIXTURE_MODE`) ----

    fn fixture_write(stream: &mut impl Write, text: &str) {
        let _ = stream.write_all(text.as_bytes());
        let _ = stream.flush();
    }

    fn fixture_exit(code: i32) -> ! {
        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().flush();
        std::process::exit(code);
    }

    fn spawn_grandchild(mode: &str, extra_env: &[(&str, &str)]) -> std::process::Child {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(fixture_args())
            .env("PM_FIXTURE_MODE", mode)
            .stdin(Stdio::null())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        for (key, value) in extra_env {
            command.env(key, value);
        }
        command.spawn().expect("spawn grandchild fixture")
    }

    fn required_env(key: &str) -> String {
        std::env::var(key).unwrap_or_else(|_| fixture_exit(98))
    }

    /// Spawn a fixture descendant that must outlive this fixture process while
    /// it keeps the inherited stdout/stderr pipes open.
    ///
    /// The descendant inherits the supervisor's Job Object, so its lifetime is
    /// owned by that job: the grace deadline, the natural drain timeout and
    /// `KILL_ON_JOB_CLOSE` all terminate the whole tree. Waiting here would
    /// prevent the fixture parent from exiting first, so instead the `Child` is
    /// converted into an explicitly owned Windows process handle. Closing that
    /// handle (when it is dropped) does not terminate the descendant; the Job
    /// Object reclaims it, which is exactly the scenario under test.
    fn spawn_descendant_owned_by_job(
        mode: &str,
        extra_env: &[(&str, &str)],
    ) -> OwnedHandle {
        OwnedHandle::from(spawn_grandchild(mode, extra_env))
    }

    fn run_fixture(mode: &str) -> ! {
        // libtest prints `test <name> ... ` without a newline before running an
        // ignored test with --nocapture; finish that banner line first so the
        // fixture's own stdout starts on a clean line.
        let _ = std::io::stdout().write_all(b"\n");
        let _ = std::io::stdout().flush();
        match mode {
            "marker" => {
                let marker = required_env("PM_FIXTURE_MARKER");
                fs::write(&marker, b"started").expect("write marker");
                fixture_write(&mut std::io::stdout(), "out:marker\n");
                fixture_exit(0);
            }
            "echo" => {
                let mut out = std::io::stdout();
                let mut err = std::io::stderr();
                fixture_write(
                    &mut out,
                    "out:hello\n@@PM_EVENT {\"type\":\"status\",\"message\":\"fixture\"}\n",
                );
                fixture_write(
                    &mut err,
                    "@@PM_EVENT {\"type\":\"status\",\"message\":\"not-event\"}\nerr:hello\n",
                );
                fixture_write(&mut out, "out:tail");
                fixture_write(&mut err, "err:tail");
                fixture_exit(5);
            }
            "burst" => {
                let mut out = std::io::stdout();
                let mut err = std::io::stderr();
                fixture_write(&mut out, "out:split-");
                fixture_write(&mut err, "err:part-");
                fixture_write(&mut out, "complete\n");
                fixture_write(&mut err, "split-complete\n");
                let pad = "x".repeat(96);
                for i in 0..1200 {
                    fixture_write(&mut out, &format!("out:{i}:{pad}\n"));
                    fixture_write(&mut err, &format!("err:{i}:{pad}\n"));
                }
                fixture_write(
                    &mut out,
                    "@@PM_EVENT {\"type\":\"status\",\"message\":\"fixture\"}\n",
                );
                fixture_write(
                    &mut err,
                    "@@PM_EVENT {\"type\":\"status\",\"message\":\"not-event\"}\n",
                );
                fixture_exit(0);
            }
            "cooperate" => {
                let cancel = required_env("PM_CANCEL_FILE");
                let ready = required_env("PM_FIXTURE_READY_FILE");
                fs::write(&ready, b"ready").expect("write ready");
                let mut out = std::io::stdout();
                fixture_write(&mut out, "out:ready\n");
                let start = Instant::now();
                loop {
                    if Path::new(&cancel).exists() {
                        let content = fs::read_to_string(&cancel).unwrap_or_default();
                        if let Ok(marker) = std::env::var("PM_FIXTURE_MARKER") {
                            fs::write(&marker, content.as_bytes()).expect("write cleanup marker");
                        }
                        fixture_write(&mut out, "out:cleanup\n");
                        fixture_exit(23);
                    }
                    if start.elapsed() > Duration::from_secs(30) {
                        fixture_exit(99);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            "ignore" => {
                let ready = required_env("PM_FIXTURE_READY_FILE");
                let pid_file = required_env("PM_FIXTURE_PID_FILE");
                let mut grandchild = spawn_grandchild("sleep", &[("PM_FIXTURE_PID_FILE", &pid_file)]);
                wait_until(|| Path::new(&pid_file).exists(), Duration::from_secs(5));
                fs::write(&ready, b"ready").expect("write ready");
                fixture_write(&mut std::io::stdout(), "out:ready\n");
                std::thread::sleep(Duration::from_secs(60));
                let _ = grandchild.kill();
                let _ = grandchild.wait();
                fixture_exit(95);
            }
            "sleep" => {
                let pid_file = required_env("PM_FIXTURE_PID_FILE");
                fs::write(&pid_file, std::process::id().to_string()).expect("write pid");
                if let Ok(ready) = std::env::var("PM_FIXTURE_READY_FILE") {
                    let _ = fs::write(&ready, b"ready");
                }
                fixture_write(&mut std::io::stdout(), "out:ready\n");
                std::thread::sleep(Duration::from_secs(60));
                fixture_exit(0);
            }
            "child_after_go" => {
                let ready = required_env("PM_FIXTURE_READY_FILE");
                let go = required_env("PM_FIXTURE_GO_FILE");
                let pid_file = required_env("PM_FIXTURE_PID_FILE");
                fs::write(&ready, b"ready").expect("write ready");
                let start = Instant::now();
                while !Path::new(&go).exists() {
                    if start.elapsed() > Duration::from_secs(30) {
                        fixture_exit(96);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                let mut grandchild = spawn_grandchild("sleep", &[("PM_FIXTURE_PID_FILE", &pid_file)]);
                wait_until(|| Path::new(&pid_file).exists(), Duration::from_secs(5));
                if let Ok(marker) = std::env::var("PM_FIXTURE_MARKER") {
                    fs::write(&marker, b"grandchild-started").expect("write marker");
                }
                std::thread::sleep(Duration::from_secs(60));
                let _ = grandchild.kill();
                let _ = grandchild.wait();
                fixture_exit(94);
            }
            "linger" => {
                // Bounded self-exit (7 s) so buggy supervision cannot hang the suite.
                let pid_file = required_env("PM_FIXTURE_PID_FILE");
                fs::write(&pid_file, std::process::id().to_string()).expect("write pid");
                if let Ok(ready) = std::env::var("PM_FIXTURE_READY_FILE") {
                    let _ = fs::write(&ready, b"ready");
                }
                fixture_write(&mut std::io::stdout(), "out:linger\n");
                let lifetime = std::env::var("PM_FIXTURE_LINGER_MS")
                    .ok()
                    .and_then(|value| value.parse::<u64>().ok())
                    .unwrap_or(7_000);
                std::thread::sleep(Duration::from_millis(lifetime));
                fixture_exit(0);
            }
            "exit_with_lingering_descendant" => {
                let pid_file = required_env("PM_FIXTURE_PID_FILE");
                let ready = required_env("PM_FIXTURE_READY_FILE");
                let grandchild_handle = spawn_descendant_owned_by_job(
                    "linger",
                    &[("PM_FIXTURE_PID_FILE", &pid_file)],
                );
                wait_until(|| Path::new(&pid_file).exists(), Duration::from_secs(5));
                fs::write(&ready, b"ready").expect("write ready");
                fixture_write(&mut std::io::stdout(), "out:parent\n");
                drop(grandchild_handle);
                fixture_exit(0);
            }
            "cancel_with_lingering_descendant" => {
                let cancel = required_env("PM_CANCEL_FILE");
                let ready = required_env("PM_FIXTURE_READY_FILE");
                let pid_file = required_env("PM_FIXTURE_PID_FILE");
                let grandchild_handle = spawn_descendant_owned_by_job(
                    "linger",
                    &[("PM_FIXTURE_PID_FILE", &pid_file)],
                );
                wait_until(|| Path::new(&pid_file).exists(), Duration::from_secs(5));
                fs::write(&ready, b"ready").expect("write ready");
                fixture_write(&mut std::io::stdout(), "out:ready\n");
                let start = Instant::now();
                loop {
                    if Path::new(&cancel).exists() {
                        let content = fs::read_to_string(&cancel).unwrap_or_default();
                        if let Ok(marker) = std::env::var("PM_FIXTURE_MARKER") {
                            fs::write(&marker, content.as_bytes())
                                .expect("write cleanup marker");
                        }
                        fixture_write(&mut std::io::stdout(), "out:cleanup\n");
                        drop(grandchild_handle);
                        fixture_exit(23);
                    }
                    if start.elapsed() > Duration::from_secs(30) {
                        fixture_exit(99);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            "ignore_cancel_with_lingering_descendant" => {
                let ready = required_env("PM_FIXTURE_READY_FILE");
                let pid_file = required_env("PM_FIXTURE_PID_FILE");
                let mut grandchild =
                    spawn_grandchild("linger", &[("PM_FIXTURE_PID_FILE", &pid_file)]);
                wait_until(|| Path::new(&pid_file).exists(), Duration::from_secs(5));
                fs::write(&ready, b"ready").expect("write ready");
                fixture_write(&mut std::io::stdout(), "out:ready\n");
                std::thread::sleep(Duration::from_millis(7_000));
                let _ = grandchild.kill();
                let _ = grandchild.wait();
                fixture_exit(90);
            }
            "late_parent" => {
                let grandchild_handle = spawn_descendant_owned_by_job("late", &[]);
                fixture_write(&mut std::io::stdout(), "out:parent\n");
                drop(grandchild_handle);
                fixture_exit(0);
            }
            "late" => {
                std::thread::sleep(Duration::from_millis(600));
                fixture_write(&mut std::io::stdout(), "out:late-line\n");
                fixture_exit(0);
            }
            "env" => {
                let report = required_env("PM_FIXTURE_REPORT");
                let cwd = std::env::current_dir().expect("cwd");
                let args: Vec<String> = std::env::args().collect();
                let mut captured = serde_json::Map::new();
                for key in [
                    "PM_PROTOCOL_VERSION",
                    "PM_CONTEXT_FILE",
                    "PM_PACKAGE_DIR",
                    "PM_RUN_DIR",
                    "PM_CANCEL_FILE",
                    "PM_RUN_ID",
                    "PM_FIXTURE_VALUE",
                    "SystemRoot",
                ] {
                    captured.insert(
                        key.to_string(),
                        serde_json::Value::String(std::env::var(key).unwrap_or_default()),
                    );
                }
                let report_value = serde_json::json!({
                    "cwd": cwd.to_string_lossy(),
                    "args": args,
                    "env": captured,
                });
                fs::write(&report, serde_json::to_vec(&report_value).unwrap())
                    .expect("write env report");
                fixture_exit(0);
            }
            _ => fixture_exit(97),
        }
    }

    #[test]
    #[ignore = "process fixture helper; spawned by supervisor/job tests with PM_FIXTURE_MODE"]
    fn fixture_entry() {
        let Ok(mode) = std::env::var("PM_FIXTURE_MODE") else {
            return;
        };
        run_fixture(&mode);
    }
}
