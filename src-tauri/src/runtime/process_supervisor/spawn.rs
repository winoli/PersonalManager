use super::process::ManagedProcess;
use super::spec::LaunchSpec;
use super::streams::{spawn_reader, LineObserver, ReaderTracker};
use super::types::{os_error, LaunchError, LAUNCH_FAILURE_EXIT_CODE};
use crate::platform::windows::job::{JobControl, JobObject};
use crate::protocol::framer::Stream;
use crate::runtime::log_writer::LogWriter;
use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{Arc, Mutex};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    SetHandleInformation, HANDLE, HANDLE_FLAGS, HANDLE_FLAG_INHERIT,
};
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, InitializeProcThreadAttributeList, ResumeThread,
    TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject, CREATE_NEW_PROCESS_GROUP,
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

pub(super) fn raw_handle(handle: &OwnedHandle) -> HANDLE {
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

pub(super) fn real_create_job() -> io::Result<Box<dyn JobControl>> {
    Ok(Box::new(JobObject::create()?))
}

pub(super) fn resume_main_thread(thread: HANDLE) -> io::Result<()> {
    let previous = unsafe { ResumeThread(thread) };
    if previous == u32::MAX {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(super) struct LaunchBackend<'a> {
    pub(super) create_job: &'a dyn Fn() -> io::Result<Box<dyn JobControl>>,
    pub(super) resume_thread: &'a dyn Fn(HANDLE) -> io::Result<()>,
    pub(super) after_create_suspended: Option<&'a dyn Fn(u32)>,
}

pub(super) fn spawn_with_backend(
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
