//! Lifecycle error and report types.

use crate::application::service_service::ServiceError;
use crate::application::task_service::TaskError;
use crate::infrastructure::db::DbError;
use std::fmt;
use std::time::Duration as StdDuration;
// ---------------------------------------------------------------------------
// Errors / reports
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleError {
    pub message: String,
}

impl LifecycleError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for LifecycleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for LifecycleError {}

impl From<DbError> for LifecycleError {
    fn from(error: DbError) -> Self {
        Self::new(error.to_string())
    }
}

impl From<TaskError> for LifecycleError {
    fn from(error: TaskError) -> Self {
        Self::new(error.to_string())
    }
}

impl From<ServiceError> for LifecycleError {
    fn from(error: ServiceError) -> Self {
        Self::new(error.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevalidationFailure {
    pub registration_id: String,
    pub manifest_id: String,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RevalidationReport {
    pub checked: usize,
    pub ok: usize,
    pub failed: Vec<RevalidationFailure>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartupReport {
    pub repaired_executions: usize,
    pub repaired_attempts: usize,
    pub cancelled_queued_requests: usize,
    pub repaired_service_sessions: usize,
    pub cancelled_recovery_chains: usize,
    pub scrubbed_runs: usize,
    pub revalidation: RevalidationReport,
    pub schedules_planned: usize,
    pub auto_started_services: Vec<String>,
    pub auto_start_failures: Vec<(String, String)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShutdownReport {
    pub forced: bool,
    pub tasks_cancelled: usize,
    pub services_stopped: usize,
    pub scrubbed_runs: usize,
    pub duration: StdDuration,
    pub notifications_stopped: bool,
}
