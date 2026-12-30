//! Windows Job Object ownership helpers (doc/01 搂6.4, doc/02 搂9.2鈥?.4,
//! doc/03 搂8.4).
//!
//! A job is always created with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and never
//! allows breakaway. The handle is owned by [`JobObject`] and closed on drop, so
//! both explicit termination and an abnormal host exit terminate every process
//! assigned to the job. Assignment failure is reported to the supervisor, which
//! must terminate the still-suspended process instead of running it outside a
//! job.

use std::io;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

fn os_error(operation: &str, error: windows::core::Error) -> io::Error {
    io::Error::other(format!("{operation} failed: {error}"))
}

/// Owned Windows Job Object configured with `KILL_ON_JOB_CLOSE`.
pub struct JobObject {
    handle: OwnedHandle,
}

impl JobObject {
    /// Create a job object with `KILL_ON_JOB_CLOSE` (breakaway stays disabled).
    pub fn create() -> io::Result<Self> {
        let raw = unsafe { CreateJobObjectW(None, PCWSTR::null()) }
            .map_err(|error| os_error("CreateJobObjectW", error))?;
        let job = Self {
            handle: unsafe { OwnedHandle::from_raw_handle(raw.0) },
        };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        unsafe {
            SetInformationJobObject(
                job.raw(),
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const core::ffi::c_void,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
            .map_err(|error| os_error("SetInformationJobObject", error))?;
        }
        Ok(job)
    }

    /// Raw handle for Win32 calls; the job retains ownership.
    pub fn raw(&self) -> HANDLE {
        HANDLE(self.handle.as_raw_handle())
    }

    /// Read back the configured limit flags (used by tests and diagnostics).
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn kill_on_close_enabled(&self) -> io::Result<bool> {
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        unsafe {
            QueryInformationJobObject(
                Some(self.raw()),
                JobObjectExtendedLimitInformation,
                &mut limits as *mut _ as *mut core::ffi::c_void,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                None,
            )
            .map_err(|error| os_error("QueryInformationJobObject", error))?;
        }
        Ok(limits
            .BasicLimitInformation
            .LimitFlags
            .contains(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE))
    }
}

/// Narrow internal seam so the supervisor can be fault-injected in tests while
/// production always uses a real [`JobObject`].
pub(crate) trait JobControl: Send + Sync {
    fn assign(&self, process: HANDLE) -> io::Result<()>;
    fn terminate(&self, exit_code: u32) -> io::Result<()>;
}

impl JobControl for JobObject {
    fn assign(&self, process: HANDLE) -> io::Result<()> {
        unsafe { AssignProcessToJobObject(self.raw(), process) }
            .map_err(|error| os_error("AssignProcessToJobObject", error))
    }

    fn terminate(&self, exit_code: u32) -> io::Result<()> {
        unsafe { TerminateJobObject(self.raw(), exit_code) }
            .map_err(|error| os_error("TerminateJobObject", error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::process_supervisor::test_support::{
        fixture_command, lock_process_tests, process_alive, wait_until, TempRoot,
    };
    use std::process::{Child, Stdio};
    use std::time::Duration;
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::System::Threading::WaitForSingleObject;

    struct ChildGuard(Option<Child>);

    impl ChildGuard {
        fn spawn(cmd: &mut std::process::Command) -> Self {
            Self(Some(cmd.spawn().expect("spawn fixture")))
        }
        fn pid(&self) -> u32 {
            self.0.as_ref().unwrap().id()
        }
        fn raw(&self) -> HANDLE {
            HANDLE(self.0.as_ref().unwrap().as_raw_handle())
        }
        fn wait(&mut self) -> std::process::ExitStatus {
            self.0.take().unwrap().wait().unwrap()
        }
    }

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            if let Some(mut child) = self.0.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    #[test]
    fn job_object_sets_kill_on_close_limit() {
        let job = JobObject::create().unwrap();
        assert!(job.kill_on_close_enabled().unwrap());
    }

    #[test]
    fn dropping_job_terminates_assigned_fixture_process() {
        let _guard = lock_process_tests();
        let root = TempRoot::new("job-drop");
        let ready = root.path().join("ready.txt");
        let pid_file = root.path().join("fixture.pid");
        let mut cmd = fixture_command("sleep");
        cmd.env("PM_FIXTURE_READY_FILE", &ready)
            .env("PM_FIXTURE_PID_FILE", &pid_file)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = ChildGuard::spawn(&mut cmd);
        let pid = child.pid();
        assert!(wait_until(|| ready.exists(), Duration::from_secs(10)));
        let job = JobObject::create().unwrap();
        job.assign(child.raw()).unwrap();
        assert!(process_alive(pid));
        drop(job);
        let wait = unsafe { WaitForSingleObject(child.raw(), 5000) };
        assert_eq!(wait, WAIT_OBJECT_0, "KILL_ON_JOB_CLOSE must terminate the fixture");
        let _ = child.wait();
        assert!(!process_alive(pid));
    }

    #[test]
    fn terminate_job_kills_descendant_tree_and_reports_exit_code() {
        let _guard = lock_process_tests();
        let root = TempRoot::new("job-tree");
        let ready = root.path().join("ready.txt");
        let go = root.path().join("go.txt");
        let marker = root.path().join("marker.txt");
        let pid_file = root.path().join("grandchild.pid");
        let mut cmd = fixture_command("child_after_go");
        cmd.env("PM_FIXTURE_READY_FILE", &ready)
            .env("PM_FIXTURE_GO_FILE", &go)
            .env("PM_FIXTURE_MARKER", &marker)
            .env("PM_FIXTURE_PID_FILE", &pid_file)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = ChildGuard::spawn(&mut cmd);
        assert!(wait_until(|| ready.exists(), Duration::from_secs(10)));
        let job = JobObject::create().unwrap();
        job.assign(child.raw()).unwrap();
        std::fs::write(&go, b"go").unwrap();
        assert!(
            wait_until(|| marker.exists() && pid_file.exists(), Duration::from_secs(10)),
            "fixture did not start its descendant"
        );
        let grandchild_pid: u32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(process_alive(grandchild_pid));
        job.terminate(crate::runtime::process_supervisor::JOB_TERMINATED_EXIT_CODE)
            .unwrap();
        let wait = unsafe { WaitForSingleObject(child.raw(), 5000) };
        assert_eq!(wait, WAIT_OBJECT_0);
        let status = child.wait();
        assert_eq!(
            status.code(),
            Some(crate::runtime::process_supervisor::JOB_TERMINATED_EXIT_CODE as i32)
        );
        assert!(
            wait_until(|| !process_alive(grandchild_pid), Duration::from_secs(5)),
            "descendant in the job must be terminated too"
        );
    }
}
