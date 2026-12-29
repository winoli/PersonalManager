use super::{LaunchSpec, LineObserver};
use crate::protocol::framer::FramedLine;
use crate::protocol::path_resolver::{resolve_executable, WindowsPathEnv};
use std::collections::BTreeMap;
use std::fs;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use uuid::Uuid;
use windows::Win32::Foundation::HANDLE;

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
