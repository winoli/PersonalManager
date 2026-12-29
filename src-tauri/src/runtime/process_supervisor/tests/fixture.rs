use crate::runtime::process_supervisor::test_support::{fixture_args, wait_until};
use std::fs;
use std::io::Write;
use std::os::windows::io::OwnedHandle;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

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

pub(super) fn run_fixture(mode: &str) -> ! {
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
