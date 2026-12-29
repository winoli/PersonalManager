use crate::platform::windows::job::{JobControl, JobObject};
use crate::protocol::path_resolver::{
    resolve_executable, ExecutableOrigin, ResolvedExecutable, WindowsPathEnv,
};
use crate::runtime::process_supervisor::spawn::{
    real_create_job, resume_main_thread, spawn_with_backend, LaunchBackend,
};
use crate::runtime::process_supervisor::test_support::{
    current_exe_plain, current_handle_count, fixture_args, fixture_launch, lock_process_tests,
    process_alive, wait_until, TempRoot,
};
use crate::runtime::process_supervisor::{
    format_command_line, spawn, LaunchError, LaunchSpec, ManagedProcess, StopMode,
};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;
use windows::Win32::Foundation::HANDLE;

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
