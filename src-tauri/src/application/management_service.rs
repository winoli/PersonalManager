//! Task schedule and task/service policy management (doc/01 §6.2, §6.3,
//! §6.14; doc/02 §10–11; doc/04 stage 4.3).
//!
//! Schedules reuse [`crate::runtime::scheduler::Scheduler`] (validated spec,
//! high-water-preserving edits and in-memory plan cache). Policy validation
//! reuses `TaskPolicy::validate` / `ServicePolicy::validate`. Every write
//! checks registration identity/trust, the shutdown gate, and commits its
//! definition/schedule change, Activity row and revision bump in one
//! transaction. Importing/updating schedules or policies never launches a
//! script or service.

use crate::application::read_models::{ServicePolicyDto, TaskPolicyDto};
use crate::application::registration_service::{ServicePolicy, TaskPolicy};
use crate::application::request_repository::insert_activity_tx;
use crate::domain::schedule::ScheduleSpec;
use crate::domain::types::OverlapPolicy;
use crate::infrastructure::db::{now_rfc3339, Database, DbError};
use crate::runtime::scheduler::{Scheduler, SchedulerError};
use rusqlite::{params, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fmt;

const DEFAULT_PREVIEW_COUNT: u32 = 5;
const MAX_PREVIEW_COUNT: u32 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagementErrorCode {
    Validation,
    Forbidden,
    Unavailable,
    NotFound,
    Storage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagementError {
    pub code: ManagementErrorCode,
    pub message: String,
    pub detail: Option<String>,
}

impl ManagementError {
    pub fn validation(detail: &str, message: impl Into<String>) -> Self {
        Self {
            code: ManagementErrorCode::Validation,
            message: message.into(),
            detail: Some(detail.to_string()),
        }
    }

    pub fn forbidden(detail: &str, message: impl Into<String>) -> Self {
        Self {
            code: ManagementErrorCode::Forbidden,
            message: message.into(),
            detail: Some(detail.to_string()),
        }
    }

    pub fn unavailable(detail: &str, message: impl Into<String>) -> Self {
        Self {
            code: ManagementErrorCode::Unavailable,
            message: message.into(),
            detail: Some(detail.to_string()),
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self {
            code: ManagementErrorCode::NotFound,
            message: message.into(),
            detail: Some("not_found".to_string()),
        }
    }

    pub fn storage(message: impl Into<String>) -> Self {
        Self {
            code: ManagementErrorCode::Storage,
            message: message.into(),
            detail: Some("storage".to_string()),
        }
    }
}

impl fmt::Display for ManagementError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for ManagementError {}

impl From<DbError> for ManagementError {
    fn from(error: DbError) -> Self {
        Self::storage(error.to_string())
    }
}

impl From<SchedulerError> for ManagementError {
    fn from(error: SchedulerError) -> Self {
        match error {
            SchedulerError::InvalidSchedule(message) => {
                Self::validation("invalid_schedule", message)
            }
            SchedulerError::NotFound(message) => Self::not_found(message),
            SchedulerError::Storage(message) => Self::storage(message),
            SchedulerError::Task(error) => Self::validation("task_error", error.to_string()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct TaskSchedulePreview {
    pub spec: ScheduleSpec,
    pub occurrences: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct TaskScheduleSnapshot {
    pub revision: i64,
    pub schedule_id: String,
    pub registration_id: String,
    pub spec: ScheduleSpec,
    pub enabled: bool,
    pub last_scheduled_at: Option<String>,
    pub last_occurrence_utc: Option<String>,
    pub next_occurrence_utc: Option<String>,
    /// Non-sensitive preset applied to scheduled triggers (doc/01 §6.2.2).
    pub scheduled_inputs: Option<serde_json::Map<String, Value>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct TaskScheduleDeleteResult {
    pub revision: i64,
    pub registration_id: String,
    pub deleted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct TaskPolicySnapshot {
    pub revision: i64,
    pub registration_id: String,
    pub policy: TaskPolicyDto,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ServicePolicySnapshot {
    pub revision: i64,
    pub registration_id: String,
    pub policy: ServicePolicyDto,
}

struct LiveRegistration {
    manifest_id: String,
    name: String,
    trusted: bool,
    available: bool,
}

pub struct ManagementService<'a> {
    db: &'a Database,
    scheduler: &'a Scheduler,
    shutting_down: bool,
}

impl<'a> ManagementService<'a> {
    pub fn new(db: &'a Database, scheduler: &'a Scheduler, shutting_down: bool) -> Self {
        Self {
            db,
            scheduler,
            shutting_down,
        }
    }

    /// Preview the next `count` (default 5, max 20) future occurrences of a
    /// daily / weekly / interval / cron `ScheduleSpec` using the existing
    /// domain engine and scheduler clock. Pure computation, no writes.
    pub fn preview_schedule(
        &self,
        spec: &ScheduleSpec,
        count: Option<u32>,
    ) -> Result<TaskSchedulePreview, ManagementError> {
        spec.validate()
            .map_err(|message| ManagementError::validation("invalid_schedule", message))?;
        let count = count
            .unwrap_or(DEFAULT_PREVIEW_COUNT)
            .clamp(1, MAX_PREVIEW_COUNT) as usize;
        let occurrences = self.scheduler.preview_next(spec, count)?;
        Ok(TaskSchedulePreview {
            spec: spec.clone(),
            occurrences,
        })
    }

    pub fn get_schedule(
        &self,
        registration_id: &str,
    ) -> Result<Option<TaskScheduleSnapshot>, ManagementError> {
        self.require_registration(registration_id, "task", false)?;
        self.schedule_snapshot(registration_id)
    }

    /// Create or replace the single schedule bound to a task. Editing keeps
    /// the persisted high-water mark (`last_scheduled_at`).
    #[cfg(test)]
    pub fn save_schedule(
        &self,
        registration_id: &str,
        spec: &ScheduleSpec,
        enabled: Option<bool>,
    ) -> Result<TaskScheduleSnapshot, ManagementError> {
        self.save_schedule_with_inputs(registration_id, spec, enabled, None)
    }

    /// Same as [`Self::save_schedule`] plus the non-sensitive preset for
    /// scheduled triggers (doc/01 §6.2.2). `None` keeps the stored preset,
    /// `Some(Value::Null)` clears it, `Some(object)` replaces it.
    pub fn save_schedule_with_inputs(
        &self,
        registration_id: &str,
        spec: &ScheduleSpec,
        enabled: Option<bool>,
        scheduled_inputs: Option<Value>,
    ) -> Result<TaskScheduleSnapshot, ManagementError> {
        self.ensure_not_shutting_down()?;
        self.require_registration(registration_id, "task", true)?;
        let enabling = enabled.unwrap_or(true);
        let (preset, replace) = match scheduled_inputs {
            None => (None, false),
            Some(Value::Null) => (None, true),
            Some(Value::Object(map)) => (Some(map), true),
            Some(_) => {
                return Err(ManagementError::validation(
                    "invalid_scheduled_inputs",
                    "scheduledInputs must be a JSON object",
                ))
            }
        };
        let effective = if replace {
            preset.clone()
        } else {
            self.scheduler
                .get_schedule(registration_id)?
                .and_then(|record| record.scheduled_inputs)
        };
        self.check_scheduled_inputs(registration_id, effective.as_ref(), enabling)?;
        let record = self.scheduler.put_schedule(registration_id, spec, enabling)?;
        if replace {
            self.scheduler
                .set_scheduled_inputs(registration_id, preset.as_ref())?;
        }
        let mut snapshot = self
            .schedule_snapshot(registration_id)?
            .ok_or_else(|| ManagementError::storage("schedule was not persisted"))?;
        snapshot.schedule_id = record.id;
        Ok(snapshot)
    }

    pub fn set_schedule_enabled(
        &self,
        registration_id: &str,
        enabled: bool,
    ) -> Result<TaskScheduleSnapshot, ManagementError> {
        self.ensure_not_shutting_down()?;
        self.require_registration(registration_id, "task", true)?;
        if enabled {
            let preset = self
                .scheduler
                .get_schedule(registration_id)?
                .and_then(|record| record.scheduled_inputs);
            self.check_scheduled_inputs(registration_id, preset.as_ref(), true)?;
        }
        let record = self
            .scheduler
            .set_schedule_enabled(registration_id, enabled)?;
        let mut snapshot = self
            .schedule_snapshot(registration_id)?
            .ok_or_else(|| ManagementError::storage("schedule was not persisted"))?;
        snapshot.schedule_id = record.id;
        Ok(snapshot)
    }

    pub fn delete_schedule(
        &self,
        registration_id: &str,
    ) -> Result<TaskScheduleDeleteResult, ManagementError> {
        self.ensure_not_shutting_down()?;
        self.require_registration(registration_id, "task", true)?;
        let deleted = self.scheduler.remove_schedule(registration_id)?;
        let revision = self.db.current_revision()?;
        Ok(TaskScheduleDeleteResult {
            revision,
            registration_id: registration_id.to_string(),
            deleted,
        })
    }

    pub fn update_task_policy(
        &self,
        registration_id: &str,
        policy: &TaskPolicy,
    ) -> Result<TaskPolicySnapshot, ManagementError> {
        self.ensure_not_shutting_down()?;
        let registration = self.require_registration(registration_id, "task", true)?;
        policy
            .validate()
            .map_err(|message| ManagementError::validation("invalid_task_policy", message))?;
        let ts = now_rfc3339();
        let payload = json!({
            "registrationId": registration_id,
            "policy": serde_json::to_value(policy)
                .map_err(|error| ManagementError::storage(error.to_string()))?,
        });
        let timeout = policy.timeout_seconds.map(|value| value as i64);
        let max_retries = policy.max_retries as i64;
        let retry_interval = policy.retry_interval_seconds as i64;
        let stop_grace = policy.stop_grace_seconds as i64;
        let overlap = overlap_policy_str(policy.overlap_policy);
        let max_parallel = policy.max_parallel_executions as i64;
        let message = format!("Task policy updated for `{}`", registration.name);
        self.write_txn(|tx| {
            let changed = tx
                .execute(
                    "UPDATE task_definitions
                     SET timeout_seconds = ?1, max_retries = ?2, retry_interval_seconds = ?3,
                         stop_grace_seconds = ?4, overlap_policy = ?5,
                         max_parallel_executions = ?6, updated_at = ?7
                     WHERE registration_id = ?8",
                    params![
                        timeout,
                        max_retries,
                        retry_interval,
                        stop_grace,
                        overlap,
                        max_parallel,
                        &ts,
                        registration_id,
                    ],
                )
                .map_err(|error| ManagementError::storage(error.to_string()))?;
            if changed != 1 {
                return Err(ManagementError::not_found(format!(
                    "task definition for `{registration_id}` was not found"
                )));
            }
            insert_activity_tx(
                tx,
                "task",
                registration_id,
                "task_policy_updated",
                &message,
                Some(&payload),
                &ts,
            )
            .map_err(|error| ManagementError::storage(error.to_string()))?;
            Ok(())
        })?;
        let rows = self.db.read_json(
            "SELECT timeout_seconds, max_retries, retry_interval_seconds,
                    stop_grace_seconds, overlap_policy, max_parallel_executions
             FROM task_definitions WHERE registration_id = ?1 LIMIT 1",
            &[&registration_id],
        )?;
        let row = rows
            .first()
            .ok_or_else(|| ManagementError::not_found("task definition was not found"))?;
        let policy = TaskPolicyDto {
            timeout_seconds: row_i64(row, "timeout_seconds")
                .and_then(|value| u64::try_from(value).ok()),
            max_retries: row_i64(row, "max_retries").unwrap_or(0) as u32,
            retry_interval_seconds: row_i64(row, "retry_interval_seconds")
                .and_then(|value| u64::try_from(value).ok())
                .unwrap_or(0),
            stop_grace_seconds: row_i64(row, "stop_grace_seconds")
                .and_then(|value| u64::try_from(value).ok())
                .unwrap_or(0),
            overlap_policy: parse_overlap(&row_text(row, "overlap_policy"))?,
            max_parallel_executions: row_i64(row, "max_parallel_executions").unwrap_or(0) as u32,
        };
        Ok(TaskPolicySnapshot {
            revision: self.db.current_revision()?,
            registration_id: registration_id.to_string(),
            policy,
        })
    }

    pub fn update_service_policy(
        &self,
        registration_id: &str,
        policy: &ServicePolicy,
    ) -> Result<ServicePolicySnapshot, ManagementError> {
        self.ensure_not_shutting_down()?;
        let registration = self.require_registration(registration_id, "service", true)?;
        policy.validate().map_err(|message| {
            ManagementError::validation("invalid_service_policy", message)
        })?;
        let ts = now_rfc3339();
        let backoff = serde_json::to_string(&policy.restart_backoff_seconds)
            .map_err(|error| ManagementError::storage(error.to_string()))?;
        let payload = json!({
            "registrationId": registration_id,
            "policy": serde_json::to_value(policy)
                .map_err(|error| ManagementError::storage(error.to_string()))?,
        });
        let message = format!("Service policy updated for `{}`", registration.name);
        self.write_txn(|tx| {
            let changed = tx
                .execute(
                    "UPDATE service_definitions
                     SET ready_timeout_seconds = ?1, max_restarts = ?2,
                         auto_restart_enabled = ?3, restart_backoff_seconds_json = ?4,
                         stable_reset_seconds = ?5, stop_grace_seconds = ?6, updated_at = ?7
                     WHERE registration_id = ?8",
                    params![
                        policy.ready_timeout_seconds as i64,
                        policy.max_restarts as i64,
                        bool_i64(policy.auto_restart_enabled),
                        &backoff,
                        policy.stable_reset_seconds as i64,
                        policy.stop_grace_seconds as i64,
                        &ts,
                        registration_id,
                    ],
                )
                .map_err(|error| ManagementError::storage(error.to_string()))?;
            if changed != 1 {
                return Err(ManagementError::not_found(format!(
                    "service definition for `{registration_id}` was not found"
                )));
            }
            let changed = tx
                .execute(
                    "UPDATE registered_scripts SET auto_start = ?1, updated_at = ?2 WHERE id = ?3",
                    params![bool_i64(policy.auto_start), &ts, registration_id],
                )
                .map_err(|error| ManagementError::storage(error.to_string()))?;
            if changed != 1 {
                return Err(ManagementError::not_found(format!(
                    "service registration `{registration_id}` was not found"
                )));
            }
            insert_activity_tx(
                tx,
                "service",
                registration_id,
                "service_policy_updated",
                &message,
                Some(&payload),
                &ts,
            )
            .map_err(|error| ManagementError::storage(error.to_string()))?;
            Ok(())
        })?;
        let rows = self.db.read_json(
            "SELECT r.auto_start AS auto_start, d.ready_timeout_seconds AS ready_timeout_seconds,
                    d.max_restarts AS max_restarts, d.auto_restart_enabled AS auto_restart_enabled,
                    d.restart_backoff_seconds_json AS restart_backoff_seconds_json,
                    d.stable_reset_seconds AS stable_reset_seconds,
                    d.stop_grace_seconds AS stop_grace_seconds
             FROM registered_scripts r
             JOIN service_definitions d ON d.registration_id = r.id
             WHERE r.id = ?1 LIMIT 1",
            &[&registration_id],
        )?;
        let row = rows
            .first()
            .ok_or_else(|| ManagementError::not_found("service definition was not found"))?;
        let backoff = serde_json::from_str::<Vec<u64>>(
            &row_text(row, "restart_backoff_seconds_json"),
        )
        .map_err(|error| ManagementError::storage(format!("bad restart backoff: {error}")))?;
        let policy = ServicePolicyDto {
            auto_start: row_flag(row, "auto_start"),
            ready_timeout_seconds: row_i64(row, "ready_timeout_seconds")
                .and_then(|value| u64::try_from(value).ok())
                .unwrap_or(0),
            max_restarts: row_i64(row, "max_restarts").unwrap_or(0) as u32,
            restart_backoff_seconds: backoff,
            auto_restart_enabled: row_flag(row, "auto_restart_enabled"),
            stable_reset_seconds: row_i64(row, "stable_reset_seconds")
                .and_then(|value| u64::try_from(value).ok())
                .unwrap_or(0),
            stop_grace_seconds: row_i64(row, "stop_grace_seconds")
                .and_then(|value| u64::try_from(value).ok())
                .unwrap_or(0),
        };
        Ok(ServicePolicySnapshot {
            revision: self.db.current_revision()?,
            registration_id: registration_id.to_string(),
            policy,
        })
    }

    fn ensure_not_shutting_down(&self) -> Result<(), ManagementError> {
        if self.shutting_down {
            Err(ManagementError::unavailable(
                "shutting_down",
                "application is shutting down",
            ))
        } else {
            Ok(())
        }
    }

    fn require_registration(
        &self,
        registration_id: &str,
        expected_kind: &str,
        require_runnable: bool,
    ) -> Result<LiveRegistration, ManagementError> {
        let rows = self.db.read_json(
            "SELECT manifest_id, name, kind, trusted, available, removed_at
             FROM registered_scripts WHERE id = ?1",
            &[&registration_id],
        )?;
        let Some(row) = rows.first() else {
            return Err(ManagementError::not_found(format!(
                "registration `{registration_id}` was not found"
            )));
        };
        if row.get("removed_at").is_some_and(|value| !value.is_null()) {
            return Err(ManagementError::not_found(format!(
                "registration `{registration_id}` was not found"
            )));
        }
        let kind = row_text(row, "kind");
        if kind != expected_kind {
            return Err(ManagementError::not_found(format!(
                "{expected_kind} registration `{registration_id}` was not found"
            )));
        }
        let registration = LiveRegistration {
            manifest_id: row_text(row, "manifest_id"),
            name: row_text(row, "name"),
            trusted: row_flag(row, "trusted"),
            available: row_flag(row, "available"),
        };
        if require_runnable {
            if !registration.trusted {
                return Err(ManagementError::forbidden(
                    "trust_required",
                    format!(
                        "registration `{}` is not trusted",
                        registration.manifest_id
                    ),
                ));
            }
            if !registration.available {
                return Err(ManagementError::unavailable(
                    "registration_unavailable",
                    format!(
                        "registration `{}` is unavailable",
                        registration.manifest_id
                    ),
                ));
            }
        }
        Ok(registration)
    }

    fn schedule_snapshot(
        &self,
        registration_id: &str,
    ) -> Result<Option<TaskScheduleSnapshot>, ManagementError> {
        let rows = self.db.read_json(
            "SELECT s.id AS schedule_id, s.spec_json AS spec_json, s.enabled AS enabled,
                    s.last_scheduled_at AS last_scheduled_at,
                    s.last_occurrence_utc AS last_occurrence_utc,
                    s.next_occurrence_utc AS next_occurrence_utc,
                    s.scheduled_inputs_json AS scheduled_inputs_json
             FROM schedules s
             JOIN task_definitions t ON t.id = s.task_id
             WHERE t.registration_id = ?1
             LIMIT 1",
            &[&registration_id],
        )?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        let spec: ScheduleSpec = serde_json::from_str(&row_text(row, "spec_json"))
            .map_err(|error| ManagementError::storage(format!("bad stored schedule: {error}")))?;
        Ok(Some(TaskScheduleSnapshot {
            revision: self.db.current_revision()?,
            schedule_id: row_text(row, "schedule_id"),
            registration_id: registration_id.to_string(),
            spec,
            enabled: row_flag(row, "enabled"),
            last_scheduled_at: row_opt_text(row, "last_scheduled_at"),
            last_occurrence_utc: row_opt_text(row, "last_occurrence_utc"),
            next_occurrence_utc: row_opt_text(row, "next_occurrence_utc"),
            scheduled_inputs: row_opt_text(row, "scheduled_inputs_json").and_then(|raw| {
                serde_json::from_str::<serde_json::Map<String, Value>>(&raw).ok()
            }),
        }))
    }

    /// Stored manifest of a registration, or `None` when it cannot be parsed.
    fn stored_manifest(
        &self,
        registration_id: &str,
    ) -> Option<crate::protocol::manifest_loader::Manifest> {
        let rows = self
            .db
            .read_json(
                "SELECT manifest_json FROM registered_scripts WHERE id = ?1",
                &[&registration_id],
            )
            .ok()?;
        let raw = row_opt_text(rows.first()?, "manifest_json")?;
        crate::protocol::manifest_loader::parse_manifest_bytes(raw.as_bytes()).ok()
    }

    /// Validate a preset and, when the schedule would be enabled, require
    /// that every required input is satisfied (doc/01 §6.2.2).
    fn check_scheduled_inputs(
        &self,
        registration_id: &str,
        preset: Option<&serde_json::Map<String, Value>>,
        enabling: bool,
    ) -> Result<(), ManagementError> {
        let Some(manifest) = self.stored_manifest(registration_id) else {
            return Ok(());
        };
        if let Some(preset) = preset {
            let violations = crate::application::inputs::preset_violations(&manifest, preset);
            if !violations.is_empty() {
                return Err(ManagementError::validation(
                    "invalid_scheduled_inputs",
                    violations.join("; "),
                ));
            }
        }
        if enabling {
            let blockers = crate::application::inputs::enable_blockers(&manifest, preset);
            if !blockers.is_empty() {
                return Err(ManagementError::validation(
                    "schedule_inputs_unsatisfied",
                    blockers.join("; "),
                ));
            }
        }
        Ok(())
    }

    fn write_txn<T>(
        &self,
        operation: impl FnOnce(&Transaction<'_>) -> Result<T, ManagementError>,
    ) -> Result<T, ManagementError> {
        let mut captured: Option<ManagementError> = None;
        let result = self.db.with_write_txn(|tx| match operation(tx) {
            Ok(value) => Ok(value),
            Err(error) => {
                captured = Some(error);
                Err(DbError::Msg("management operation rejected".to_string()))
            }
        });
        match result {
            Ok(value) => Ok(value),
            Err(error) => Err(captured.unwrap_or_else(|| ManagementError::storage(error.to_string()))),
        }
    }
}

fn overlap_policy_str(policy: OverlapPolicy) -> &'static str {
    match policy {
        OverlapPolicy::Skip => "skip",
        OverlapPolicy::QueueOne => "queue_one",
        OverlapPolicy::Parallel => "parallel",
    }
}

fn parse_overlap(raw: &str) -> Result<OverlapPolicy, ManagementError> {
    match raw {
        "skip" => Ok(OverlapPolicy::Skip),
        "queue_one" => Ok(OverlapPolicy::QueueOne),
        "parallel" => Ok(OverlapPolicy::Parallel),
        other => Err(ManagementError::storage(format!(
            "unknown overlap policy `{other}`"
        ))),
    }
}

fn bool_i64(value: bool) -> i64 {
    if value { 1 } else { 0 }
}

fn row_text(row: &serde_json::Map<String, Value>, key: &str) -> String {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn row_opt_text(row: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    row.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn row_i64(row: &serde_json::Map<String, Value>, key: &str) -> Option<i64> {
    row.get(key).and_then(Value::as_i64)
}

fn row_flag(row: &serde_json::Map<String, Value>, key: &str) -> bool {
    match row.get(key) {
        Some(Value::Bool(value)) => *value,
        Some(Value::Number(value)) => value.as_i64().unwrap_or(0) != 0,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::registration_service::{
        RegisterRequest, RegistrationService, ServicePolicy, TaskPolicy,
    };
    use crate::application::task_service::{
        AllowAllAuthorizer, AttemptJob, Clock, ExecutorError, ExecutorOutcome, RunControl,
        ScriptExecutor, TaskComponents, TaskService,
    };
    use crate::domain::schedule::ScheduleSpec;
    use crate::domain::types::OverlapPolicy;
    use crate::infrastructure::db::Database;
    use crate::platform::windows::credentials::{
        CredentialError, RequestKeyStore, SecretProtector,
    };
    use crate::runtime::scheduler::Scheduler;
    use chrono::{DateTime, NaiveTime, Utc, Weekday};
    use rusqlite::params;
    use serde_json::{json, Value};
    use std::fs;
    use std::path::PathBuf;
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration as StdDuration, Instant};
    use uuid::Uuid;

    struct TempFixture {
        root: PathBuf,
        db: Arc<Database>,
        clock: Arc<TestClock>,
        _executor: Arc<QueueExecutor>,
        _service: TaskService,
        scheduler: Scheduler,
    }

    impl TempFixture {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!("pm-manage-{label}-{}", Uuid::new_v4()));
            let data_dir = root.join("data");
            fs::create_dir_all(&data_dir).unwrap();
            let db = Arc::new(Database::open_file(&data_dir.join("app.db")).unwrap());
            let clock = Arc::new(TestClock::new(utc("2026-12-30T00:00:00Z")));
            let executor = Arc::new(QueueExecutor);
            let key_store = Arc::new(RequestKeyStore::with_protector(
                data_dir.join("request_dedup.key"),
                Arc::new(PlainProtector),
            ));
            let service = TaskService::with_components(
                db.clone(),
                &data_dir,
                key_store,
                TaskComponents::new()
                    .with_clock(clock.clone())
                    .with_authorizer(Arc::new(AllowAllAuthorizer))
                    .with_executor(executor.clone()),
            );
            let scheduler = Scheduler::new(db.clone(), service.clone(), clock.clone());
            Self {
                root,
                db,
                clock,
                _executor: executor,
                _service: service,
                scheduler,
            }
        }

        fn register(&self, kind: &str, label: &str) -> String {
            let pkg = self.root.join(format!("pkg-{kind}-{label}"));
            fs::create_dir_all(&pkg).unwrap();
            let manifest = json!({
                "manifestVersion": 1,
                "protocolVersion": "1.1",
                "id": format!("pm.test.manage.{label}"),
                "name": format!("Managed {label}"),
                "version": "1.0.0",
                "kind": kind,
                "entry": {
                    "executable": "./run.exe",
                    "args": [],
                    "workingDirectory": "."
                }
            });
            fs::write(pkg.join("manifest.json"), manifest.to_string()).unwrap();
            fs::write(pkg.join("run.exe"), b"").unwrap();
            let mut request = RegisterRequest::new(&pkg).with_trust_confirmed(true);
            request = if kind == "service" {
                request.with_service_policy(ServicePolicy::default())
            } else {
                request.with_task_policy(TaskPolicy::default())
            };
            RegistrationService::new(&self.db)
                .register(request)
                .unwrap_or_else(|error| panic!("register {label}: {error}"))
                .id
        }

        fn task(&self, label: &str) -> String {
            self.register("task", label)
        }

        fn service(&self, label: &str) -> String {
            self.register("service", label)
        }

        fn management(&self, shutting_down: bool) -> ManagementService<'_> {
            ManagementService::new(&self.db, &self.scheduler, shutting_down)
        }

        fn activity_count(&self, kind: &str, entity_id: &str) -> i64 {
            self.db
                .read_json(
                    "SELECT COUNT(*) AS n FROM activities WHERE kind = ?1 AND entity_id = ?2",
                    &[&kind, &entity_id],
                )
                .unwrap()[0]["n"]
                .as_i64()
                .unwrap()
        }

        fn count(&self, table: &str) -> i64 {
            self.db
                .read_json(&format!("SELECT COUNT(*) AS n FROM {table}"), &[])
                .unwrap()[0]["n"]
                .as_i64()
                .unwrap()
        }

        fn set_flag(&self, registration_id: &str, column: &str, value: bool) {
            let sql = format!("UPDATE registered_scripts SET {column} = ?1 WHERE id = ?2");
            self.db
                .with_write_txn(|tx| {
                    tx.execute(&sql, params![if value { 1 } else { 0 }, registration_id])?;
                    Ok(())
                })
                .unwrap();
        }

        fn archive(&self, registration_id: &str) {
            self.db
                .with_write_txn(|tx| {
                    tx.execute(
                        "UPDATE registered_scripts SET removed_at = '2026-12-30T00:00:00.000Z' WHERE id = ?1",
                        params![registration_id],
                    )?;
                    Ok(())
                })
                .unwrap();
        }
    }

    impl Drop for TempFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    struct PlainProtector;

    impl SecretProtector for PlainProtector {
        fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            Ok(plaintext.to_vec())
        }

        fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            Ok(ciphertext.to_vec())
        }
    }

    struct QueueExecutor;

    impl ScriptExecutor for QueueExecutor {
        fn execute(
            &self,
            _job: AttemptJob,
            _control: Arc<RunControl>,
            on_started: &(dyn Fn() + Send + Sync),
        ) -> Result<ExecutorOutcome, ExecutorError> {
            on_started();
            Ok(ExecutorOutcome::Exited { exit_code: 0 })
        }
    }

    struct TestClock {
        now: std::sync::Mutex<DateTime<Utc>>,
    }

    impl TestClock {
        fn new(now: DateTime<Utc>) -> Self {
            Self {
                now: std::sync::Mutex::new(now),
            }
        }

        fn set(&self, now: DateTime<Utc>) {
            *self.now.lock().unwrap() = now;
        }
    }

    impl Clock for TestClock {
        fn now(&self) -> DateTime<Utc> {
            *self.now.lock().unwrap()
        }
    }

    fn utc(raw: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(raw)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn ts(raw: &str) -> String {
        utc(raw)
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
    }

    fn time(hour: u32, minute: u32) -> NaiveTime {
        NaiveTime::from_hms_opt(hour, minute, 0).unwrap()
    }

    /// `Scheduler::tick` admits the scheduled request synchronously in its own
    /// transaction, so the row is already committed when `tick` returns; no
    /// real-time polling loop is needed.
    fn assert_scheduled_requests(fixture: &TempFixture, registration_id: &str, expected: i64) {
        let rows = fixture
            .db
            .read_json(
                "SELECT COUNT(*) AS n FROM task_requests WHERE registration_id = ?1",
                &[&registration_id],
            )
            .unwrap();
        assert_eq!(
            rows[0]["n"].as_i64().unwrap(),
            expected,
            "unexpected scheduled request count for {registration_id}"
        );
    }

    /// Wait for the background attempt worker spawned by a scheduled tick to
    /// commit its terminal execution state. After that commit the worker only
    /// reads/dequeues, so revision and activity assertions that follow are not
    /// racing an unrelated `execution_succeeded`/revision bump.
    fn wait_for_scheduled_execution_terminal(fixture: &TempFixture, registration_id: &str) {
        let rows = fixture
            .db
            .read_json(
                "SELECT execution_id FROM task_requests
                 WHERE registration_id = ?1 AND execution_id IS NOT NULL
                 ORDER BY created_at DESC LIMIT 1",
                &[&registration_id],
            )
            .unwrap();
        let execution_id = rows
            .first()
            .and_then(|row| row["execution_id"].as_str())
            .expect("scheduled request must own an execution")
            .to_string();
        let service = fixture._service.clone();
        let completed = Arc::new((Mutex::new(false), Condvar::new()));
        let listener_completed = completed.clone();
        let listener_service = service.clone();
        let watched_execution = execution_id.clone();
        let listener_id = service.add_execution_listener(Arc::new(move |changed: &str| {
            if changed != watched_execution {
                return;
            }
            if listener_service
                .get_execution(&watched_execution)
                .ok()
                .flatten()
                .is_some_and(|snapshot| snapshot.status.is_terminal())
            {
                let (lock, cv) = &*listener_completed;
                *lock.lock().unwrap() = true;
                cv.notify_all();
            }
        }));
        if service
            .get_execution(&execution_id)
            .ok()
            .flatten()
            .is_some_and(|snapshot| snapshot.status.is_terminal())
        {
            let (lock, _) = &*completed;
            *lock.lock().unwrap() = true;
        }
        let (lock, cv) = &*completed;
        let deadline = Instant::now() + StdDuration::from_secs(30);
        let mut done = lock.lock().unwrap();
        while !*done {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                panic!("timed out waiting for scheduled execution {execution_id} to finish");
            }
            let (guard, _) = cv
                .wait_timeout(done, remaining)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            done = guard;
        }
        drop(done);
        service.remove_execution_listener(listener_id);
    }

    #[test]
    fn schedule_preview_supports_all_kinds_and_validates_using_existing_engine() {
        let fixture = TempFixture::new("preview");
        let management = fixture.management(false);

        let daily = ScheduleSpec::Daily {
            local_time: time(9, 0),
            time_zone: "UTC".to_string(),
        };
        let preview = management.preview_schedule(&daily, None).unwrap();
        assert_eq!(
            preview.occurrences,
            vec![
                ts("2026-12-30T09:00:00Z"),
                ts("2026-12-31T09:00:00Z"),
                ts("2027-01-01T09:00:00Z"),
                ts("2027-01-02T09:00:00Z"),
                ts("2027-01-03T09:00:00Z"),
            ]
        );
        assert_eq!(preview.spec, daily);

        let weekly = ScheduleSpec::Weekly {
            local_time: time(8, 0),
            weekday: Weekday::Mon,
            time_zone: "UTC".to_string(),
        };
        let weekly_preview = management.preview_schedule(&weekly, Some(3)).unwrap();
        assert_eq!(
            weekly_preview.occurrences,
            vec![
                ts("2027-01-04T08:00:00Z"),
                ts("2027-01-11T08:00:00Z"),
                ts("2027-01-18T08:00:00Z"),
            ]
        );

        let interval = ScheduleSpec::Interval {
            anchor_at: utc("2026-12-30T00:00:00Z"),
            period_secs: 3600,
        };
        let interval_preview = management.preview_schedule(&interval, Some(5)).unwrap();
        assert_eq!(
            interval_preview.occurrences,
            vec![
                ts("2026-12-30T01:00:00Z"),
                ts("2026-12-30T02:00:00Z"),
                ts("2026-12-30T03:00:00Z"),
                ts("2026-12-30T04:00:00Z"),
                ts("2026-12-30T05:00:00Z"),
            ]
        );

        let cron = ScheduleSpec::Cron {
            expression: "*/15 * * * *".to_string(),
            time_zone: "UTC".to_string(),
        };
        let cron_preview = management.preview_schedule(&cron, Some(5)).unwrap();
        assert_eq!(
            cron_preview.occurrences,
            vec![
                ts("2026-12-30T00:15:00Z"),
                ts("2026-12-30T00:30:00Z"),
                ts("2026-12-30T00:45:00Z"),
                ts("2026-12-30T01:00:00Z"),
                ts("2026-12-30T01:15:00Z"),
            ]
        );

        let invalid = ScheduleSpec::Interval {
            anchor_at: utc("2026-12-30T00:00:00Z"),
            period_secs: 59,
        };
        let error = management.preview_schedule(&invalid, None).unwrap_err();
        assert_eq!(error.code, ManagementErrorCode::Validation);
        assert_eq!(error.detail.as_deref(), Some("invalid_schedule"));
        let bad_zone = ScheduleSpec::Daily {
            local_time: time(9, 0),
            time_zone: "Not/AZone".to_string(),
        };
        let error = management.preview_schedule(&bad_zone, None).unwrap_err();
        assert_eq!(error.code, ManagementErrorCode::Validation);
        assert_eq!(error.detail.as_deref(), Some("invalid_schedule"));
    }

    #[test]
    fn schedule_crud_toggle_preserves_high_water_records_activity_and_never_runs_scripts() {
        let fixture = TempFixture::new("schedule-crud");
        let task = fixture.task("crud");
        let management = fixture.management(false);
        let initial_revision = fixture.db.current_revision().unwrap();

        let saved = management
            .save_schedule(
                &task,
                &ScheduleSpec::Daily {
                    local_time: time(9, 0),
                    time_zone: "UTC".to_string(),
                },
                Some(true),
            )
            .unwrap();
        assert_eq!(saved.registration_id, task);
        assert!(saved.enabled);
        assert_eq!(saved.last_scheduled_at, None);
        assert_eq!(saved.last_occurrence_utc, None);
        assert_eq!(saved.next_occurrence_utc.as_deref(), Some(ts("2026-12-30T09:00:00Z").as_str()));
        assert!(saved.revision > initial_revision);
        assert_eq!(fixture.activity_count("schedule_created", &task), 1);
        assert_eq!(fixture.count("task_requests"), 0);
        assert_eq!(fixture.count("executions"), 0);

        // Let the schedule fire once so the high-water mark is persisted.
        fixture.clock.set(utc("2026-12-30T09:00:00Z"));
        assert_eq!(fixture.scheduler.tick().unwrap().fired, 1);
        assert_scheduled_requests(&fixture, &task, 1);
        wait_for_scheduled_execution_terminal(&fixture, &task);
        let fired = management.get_schedule(&task).unwrap().unwrap();
        assert_eq!(fired.schedule_id, saved.schedule_id);
        assert_eq!(
            fired.last_scheduled_at.as_deref(),
            Some(ts("2026-12-30T09:00:00Z").as_str())
        );
        assert_eq!(
            fired.next_occurrence_utc.as_deref(),
            Some(ts("2026-12-31T09:00:00Z").as_str())
        );
        let requests_after_fire = fixture.count("task_requests");
        let executions_after_fire = fixture.count("executions");

        // Editing the spec keeps the same schedule row and high-water mark.
        let edited = management
            .save_schedule(
                &task,
                &ScheduleSpec::Daily {
                    local_time: time(10, 0),
                    time_zone: "UTC".to_string(),
                },
                Some(true),
            )
            .unwrap();
        assert_eq!(edited.schedule_id, saved.schedule_id);
        assert_eq!(
            edited.last_scheduled_at.as_deref(),
            Some(ts("2026-12-30T09:00:00Z").as_str())
        );
        assert_eq!(
            edited.next_occurrence_utc.as_deref(),
            Some(ts("2026-12-30T10:00:00Z").as_str())
        );
        assert_eq!(fixture.activity_count("schedule_updated", &task), 1);

        let disabled = management.set_schedule_enabled(&task, false).unwrap();
        assert!(!disabled.enabled);
        assert_eq!(disabled.next_occurrence_utc, None);
        assert_eq!(
            disabled.last_scheduled_at.as_deref(),
            Some(ts("2026-12-30T09:00:00Z").as_str())
        );
        assert_eq!(fixture.activity_count("schedule_disabled", &task), 1);
        fixture.clock.set(utc("2026-12-30T10:00:00Z"));
        assert_eq!(fixture.scheduler.tick().unwrap().fired, 0);

        let enabled = management.set_schedule_enabled(&task, true).unwrap();
        assert!(enabled.enabled);
        assert_eq!(
            enabled.next_occurrence_utc.as_deref(),
            Some(ts("2026-12-31T10:00:00Z").as_str())
        );
        assert_eq!(
            enabled.last_scheduled_at.as_deref(),
            Some(ts("2026-12-30T09:00:00Z").as_str())
        );
        assert_eq!(fixture.activity_count("schedule_enabled", &task), 1);

        let before_delete_revision = fixture.db.current_revision().unwrap();
        let deleted = management.delete_schedule(&task).unwrap();
        assert!(deleted.deleted);
        assert!(deleted.revision > before_delete_revision);
        assert_eq!(management.get_schedule(&task).unwrap(), None);
        assert_eq!(fixture.activity_count("schedule_deleted", &task), 1);
        let after_delete_revision = fixture.db.current_revision().unwrap();
        let deleted_again = management.delete_schedule(&task).unwrap();
        assert!(!deleted_again.deleted);
        assert_eq!(deleted_again.revision, after_delete_revision);
        assert_eq!(fixture.activity_count("schedule_deleted", &task), 1);

        assert_eq!(fixture.count("task_requests"), requests_after_fire);
        assert_eq!(fixture.count("executions"), executions_after_fire);
        assert_eq!(fixture.count("service_sessions"), 0);
    }

    #[test]
    fn schedule_and_policy_writes_enforce_identity_trust_and_shutdown() {
        let fixture = TempFixture::new("guards");
        let task = fixture.task("guard-task");
        let service = fixture.service("guard-service");
        let spec = ScheduleSpec::Daily {
            local_time: time(9, 0),
            time_zone: "UTC".to_string(),
        };
        let management = fixture.management(false);

        assert_eq!(
            management.get_schedule(&service).unwrap_err().code,
            ManagementErrorCode::NotFound
        );
        let wrong_kind = management.save_schedule(&service, &spec, Some(true)).unwrap_err();
        assert_eq!(wrong_kind.code, ManagementErrorCode::NotFound);
        assert_eq!(management.save_schedule("missing", &spec, Some(true)).unwrap_err().code, ManagementErrorCode::NotFound);

        fixture.set_flag(&task, "trusted", false);
        let untrusted = management.save_schedule(&task, &spec, Some(true)).unwrap_err();
        assert_eq!(untrusted.code, ManagementErrorCode::Forbidden);
        assert_eq!(untrusted.detail.as_deref(), Some("trust_required"));
        let untrusted_policy = management
            .update_task_policy(&task, &TaskPolicy::default())
            .unwrap_err();
        assert_eq!(untrusted_policy.code, ManagementErrorCode::Forbidden);
        fixture.set_flag(&task, "trusted", true);
        fixture.set_flag(&task, "available", false);
        let unavailable = management.save_schedule(&task, &spec, Some(true)).unwrap_err();
        assert_eq!(unavailable.code, ManagementErrorCode::Unavailable);
        assert_eq!(unavailable.detail.as_deref(), Some("registration_unavailable"));
        let unavailable_policy = management
            .update_task_policy(&task, &TaskPolicy::default())
            .unwrap_err();
        assert_eq!(unavailable_policy.code, ManagementErrorCode::Unavailable);
        fixture.set_flag(&task, "available", true);
        fixture.archive(&task);
        assert_eq!(management.save_schedule(&task, &spec, Some(true)).unwrap_err().code, ManagementErrorCode::NotFound);

        let task2 = fixture.task("guard-task-2");
        let service2 = fixture.service("guard-service-2");
        fixture.set_flag(&service2, "trusted", false);
        let untrusted_service = management
            .update_service_policy(&service2, &ServicePolicy::default())
            .unwrap_err();
        assert_eq!(untrusted_service.code, ManagementErrorCode::Forbidden);
        fixture.set_flag(&service2, "trusted", true);
        assert_eq!(
            management
                .update_task_policy(&service2, &TaskPolicy::default())
                .unwrap_err()
                .code,
            ManagementErrorCode::NotFound
        );
        assert_eq!(
            management
                .update_service_policy(&task2, &ServicePolicy::default())
                .unwrap_err()
                .code,
            ManagementErrorCode::NotFound
        );

        let revision_baseline = fixture.db.current_revision().unwrap();
        let activities_before = fixture.count("activities");
        assert_eq!(fixture.count("schedules"), 0);
        assert_eq!(fixture.count("activities"), activities_before);
        assert_eq!(fixture.db.current_revision().unwrap(), revision_baseline);

        // Shutdown blocks all mutations but keeps read-only preview/get working.
        let gated = fixture.management(true);
        let preview = gated.preview_schedule(&spec, Some(5)).unwrap();
        assert_eq!(preview.occurrences.len(), 5);
        assert!(gated.get_schedule(&task2).unwrap().is_none());
        for error in [
            gated.save_schedule(&task2, &spec, Some(true)).unwrap_err(),
            gated.set_schedule_enabled(&task2, true).unwrap_err(),
            gated.delete_schedule(&task2).unwrap_err(),
            gated.update_task_policy(&task2, &TaskPolicy::default()).unwrap_err(),
            gated.update_service_policy(&service, &ServicePolicy::default()).unwrap_err(),
        ] {
            assert_eq!(error.code, ManagementErrorCode::Unavailable);
            assert_eq!(error.detail.as_deref(), Some("shutting_down"));
        }
        assert_eq!(fixture.count("schedules"), 0);
        assert_eq!(fixture.db.current_revision().unwrap(), revision_baseline);
    }

    #[test]
    fn task_policy_update_validates_persists_activity_and_reads_back() {
        let fixture = TempFixture::new("task-policy");
        let task = fixture.task("policy-task");
        let service = fixture.service("policy-service");
        let management = fixture.management(false);
        let before = fixture.db.current_revision().unwrap();

        let policy = TaskPolicy {
            timeout_seconds: Some(900),
            max_retries: 4,
            retry_interval_seconds: 15,
            stop_grace_seconds: 25,
            overlap_policy: OverlapPolicy::Parallel,
            max_parallel_executions: 3,
        };
        let snapshot = management.update_task_policy(&task, &policy).unwrap();
        assert_eq!(snapshot.registration_id, task);
        assert!(snapshot.revision > before);
        assert_eq!(snapshot.policy.timeout_seconds, Some(900));
        assert_eq!(snapshot.policy.max_retries, 4);
        assert_eq!(snapshot.policy.retry_interval_seconds, 15);
        assert_eq!(snapshot.policy.stop_grace_seconds, 25);
        assert_eq!(snapshot.policy.overlap_policy, OverlapPolicy::Parallel);
        assert_eq!(snapshot.policy.max_parallel_executions, 3);
        assert_eq!(fixture.activity_count("task_policy_updated", &task), 1);
        assert_eq!(fixture.count("executions"), 0);
        assert_eq!(fixture.count("task_requests"), 0);
        assert_eq!(fixture.count("service_sessions"), 0);

        let row = fixture
            .db
            .read_json(
                "SELECT timeout_seconds, max_retries, retry_interval_seconds,
                        stop_grace_seconds, overlap_policy, max_parallel_executions
                 FROM task_definitions WHERE registration_id = ?1",
                &[&task],
            )
            .unwrap();
        assert_eq!(row[0]["timeout_seconds"], 900);
        assert_eq!(row[0]["overlap_policy"], "parallel");
        assert_eq!(row[0]["max_parallel_executions"], 3);

        let revision = fixture.db.current_revision().unwrap();
        let invalid = [
            TaskPolicy {
                timeout_seconds: Some(0),
                ..TaskPolicy::default()
            },
            TaskPolicy {
                timeout_seconds: Some(604_801),
                ..TaskPolicy::default()
            },
            TaskPolicy {
                max_retries: 11,
                ..TaskPolicy::default()
            },
            TaskPolicy {
                retry_interval_seconds: 0,
                ..TaskPolicy::default()
            },
            TaskPolicy {
                stop_grace_seconds: 301,
                ..TaskPolicy::default()
            },
            TaskPolicy {
                max_parallel_executions: 0,
                ..TaskPolicy::default()
            },
            TaskPolicy {
                max_parallel_executions: 17,
                ..TaskPolicy::default()
            },
        ];
        for bad in invalid {
            let error = management.update_task_policy(&task, &bad).unwrap_err();
            assert_eq!(error.code, ManagementErrorCode::Validation);
            assert_eq!(error.detail.as_deref(), Some("invalid_task_policy"));
        }
        assert_eq!(fixture.db.current_revision().unwrap(), revision);
        assert_eq!(fixture.activity_count("task_policy_updated", &task), 1);
        assert_eq!(
            management
                .update_task_policy(&service, &TaskPolicy::default())
                .unwrap_err()
                .code,
            ManagementErrorCode::NotFound
        );
    }

    #[test]
    fn service_policy_update_persists_auto_start_and_policy_with_activity() {
        let fixture = TempFixture::new("service-policy");
        let service = fixture.service("svc-policy");
        let task = fixture.task("svc-policy-task");
        let management = fixture.management(false);
        let before = fixture.db.current_revision().unwrap();

        let policy = ServicePolicy {
            auto_start: true,
            ready_timeout_seconds: 90,
            max_restarts: 4,
            restart_backoff_seconds: vec![5, 10, 20],
            auto_restart_enabled: true,
            stable_reset_seconds: 120,
            stop_grace_seconds: 15,
        };
        let snapshot = management.update_service_policy(&service, &policy).unwrap();
        assert_eq!(snapshot.registration_id, service);
        assert!(snapshot.revision > before);
        assert_eq!(snapshot.policy, crate::application::read_models::ServicePolicyDto {
            auto_start: true,
            ready_timeout_seconds: 90,
            max_restarts: 4,
            restart_backoff_seconds: vec![5, 10, 20],
            auto_restart_enabled: true,
            stable_reset_seconds: 120,
            stop_grace_seconds: 15,
        });
        assert_eq!(fixture.activity_count("service_policy_updated", &service), 1);
        assert_eq!(fixture.count("executions"), 0);
        assert_eq!(fixture.count("service_sessions"), 0);

        let reg_row = fixture
            .db
            .read_json(
                "SELECT auto_start FROM registered_scripts WHERE id = ?1",
                &[&service],
            )
            .unwrap();
        assert_eq!(reg_row[0]["auto_start"], 1);
        let def_row = fixture
            .db
            .read_json(
                "SELECT ready_timeout_seconds, max_restarts, auto_restart_enabled,
                        restart_backoff_seconds_json, stable_reset_seconds, stop_grace_seconds
                 FROM service_definitions WHERE registration_id = ?1",
                &[&service],
            )
            .unwrap();
        assert_eq!(def_row[0]["ready_timeout_seconds"], 90);
        assert_eq!(def_row[0]["max_restarts"], 4);
        assert_eq!(def_row[0]["auto_restart_enabled"], 1);
        assert_eq!(def_row[0]["stable_reset_seconds"], 120);
        assert_eq!(def_row[0]["stop_grace_seconds"], 15);
        assert_eq!(
            serde_json::from_str::<Value>(def_row[0]["restart_backoff_seconds_json"].as_str().unwrap())
                .unwrap(),
            json!([5, 10, 20])
        );

        let revision = fixture.db.current_revision().unwrap();
        let invalid = [
            ServicePolicy {
                ready_timeout_seconds: 0,
                ..ServicePolicy::default()
            },
            ServicePolicy {
                ready_timeout_seconds: 3601,
                ..ServicePolicy::default()
            },
            ServicePolicy {
                max_restarts: 11,
                ..ServicePolicy::default()
            },
            ServicePolicy {
                restart_backoff_seconds: vec![],
                ..ServicePolicy::default()
            },
            ServicePolicy {
                restart_backoff_seconds: vec![0],
                ..ServicePolicy::default()
            },
            ServicePolicy {
                restart_backoff_seconds: vec![3601],
                ..ServicePolicy::default()
            },
            ServicePolicy {
                restart_backoff_seconds: vec![1; 11],
                ..ServicePolicy::default()
            },
            ServicePolicy {
                stable_reset_seconds: 59,
                ..ServicePolicy::default()
            },
            ServicePolicy {
                stop_grace_seconds: 301,
                ..ServicePolicy::default()
            },
        ];
        for bad in invalid {
            let error = management.update_service_policy(&service, &bad).unwrap_err();
            assert_eq!(error.code, ManagementErrorCode::Validation);
            assert_eq!(error.detail.as_deref(), Some("invalid_service_policy"));
        }
        assert_eq!(fixture.db.current_revision().unwrap(), revision);
        assert_eq!(fixture.activity_count("service_policy_updated", &service), 1);
        assert_eq!(
            management
                .update_service_policy(&task, &ServicePolicy::default())
                .unwrap_err()
                .code,
            ManagementErrorCode::NotFound
        );
    }

    #[test]
    fn write_failures_roll_back_definition_schedule_activity_and_revision() {
        let fixture = TempFixture::new("rollback");
        let task = fixture.task("rollback-task");
        let service = fixture.service("rollback-service");
        let management = fixture.management(false);
        let spec = ScheduleSpec::Daily {
            local_time: time(9, 0),
            time_zone: "UTC".to_string(),
        };

        fixture
            .db
            .with_write_txn(|tx| {
                tx.execute_batch(
                    "CREATE TRIGGER fail_task_policy_activity BEFORE INSERT ON activities
                     WHEN NEW.kind = 'task_policy_updated'
                     BEGIN SELECT RAISE(ABORT, 'forced activity failure'); END;",
                )?;
                Ok(())
            })
            .unwrap();
        let revision = fixture.db.current_revision().unwrap();
        let error = management
            .update_task_policy(
                &task,
                &TaskPolicy {
                    max_retries: 5,
                    ..TaskPolicy::default()
                },
            )
            .unwrap_err();
        assert_eq!(error.code, ManagementErrorCode::Storage);
        assert_eq!(fixture.db.current_revision().unwrap(), revision);
        let row = fixture
            .db
            .read_json(
                "SELECT max_retries FROM task_definitions WHERE registration_id = ?1",
                &[&task],
            )
            .unwrap();
        assert_eq!(row[0]["max_retries"], 0);
        assert_eq!(fixture.activity_count("task_policy_updated", &task), 0);

        fixture
            .db
            .with_write_txn(|tx| {
                tx.execute_batch(
                    "DROP TRIGGER fail_task_policy_activity;
                     CREATE TRIGGER fail_schedule_activity BEFORE INSERT ON activities
                     WHEN NEW.kind = 'schedule_created'
                     BEGIN SELECT RAISE(ABORT, 'forced schedule failure'); END;",
                )?;
                Ok(())
            })
            .unwrap();
        let schedule_revision = fixture.db.current_revision().unwrap();
        let error = management.save_schedule(&task, &spec, Some(true)).unwrap_err();
        assert_eq!(error.code, ManagementErrorCode::Storage);
        assert_eq!(fixture.count("schedules"), 0);
        assert_eq!(management.get_schedule(&task).unwrap(), None);
        assert_eq!(fixture.activity_count("schedule_created", &task), 0);
        assert_eq!(fixture.count("task_requests"), 0);
        assert_eq!(fixture.db.current_revision().unwrap(), schedule_revision);

        fixture
            .db
            .with_write_txn(|tx| {
                tx.execute_batch(
                    "DROP TRIGGER fail_schedule_activity;
                     CREATE TRIGGER fail_service_policy_activity BEFORE INSERT ON activities
                     WHEN NEW.kind = 'service_policy_updated'
                     BEGIN SELECT RAISE(ABORT, 'forced service failure'); END;",
                )?;
                Ok(())
            })
            .unwrap();
        let service_revision = fixture.db.current_revision().unwrap();
        let error = management
            .update_service_policy(
                &service,
                &ServicePolicy {
                    auto_start: true,
                    max_restarts: 7,
                    ..ServicePolicy::default()
                },
            )
            .unwrap_err();
        assert_eq!(error.code, ManagementErrorCode::Storage);
        assert_eq!(fixture.activity_count("service_policy_updated", &service), 0);
        let rows = fixture
            .db
            .read_json(
                "SELECT r.auto_start AS auto_start, d.max_restarts AS max_restarts
                 FROM registered_scripts r
                 JOIN service_definitions d ON d.registration_id = r.id
                 WHERE r.id = ?1",
                &[&service],
            )
            .unwrap();
        assert_eq!(rows[0]["auto_start"], 0);
        assert_eq!(rows[0]["max_restarts"], 3);
        assert_eq!(fixture.db.current_revision().unwrap(), service_revision);
    }
    fn register_task_with_inputs(fixture: &TempFixture, label: &str, inputs: Value) -> String {
        let pkg = fixture.root.join(format!("pkg-task-{label}"));
        fs::create_dir_all(&pkg).unwrap();
        let manifest = json!({
            "manifestVersion": 1,
            "protocolVersion": "1.1",
            "id": format!("pm.test.manage.{label}"),
            "name": format!("Managed {label}"),
            "version": "1.0.0",
            "kind": "task",
            "entry": {
                "executable": "./run.exe",
                "args": [],
                "workingDirectory": "."
            },
            "inputs": inputs
        });
        fs::write(pkg.join("manifest.json"), manifest.to_string()).unwrap();
        fs::write(pkg.join("run.exe"), b"").unwrap();
        let request = RegisterRequest::new(&pkg)
            .with_trust_confirmed(true)
            .with_task_policy(TaskPolicy::default());
        RegistrationService::new(&fixture.db)
            .register(request)
            .unwrap_or_else(|error| panic!("register {label}: {error}"))
            .id
    }

    #[test]
    fn scheduled_inputs_guard_enabling_and_reject_secrets() {
        let fixture = TempFixture::new("sched-inputs");
        let task = register_task_with_inputs(
            &fixture,
            "inputs",
            json!([
                {"key": "query", "label": "Q", "type": "string", "required": true},
                {"key": "token", "label": "T", "type": "string", "secret": true},
                {"key": "flag", "label": "F", "type": "boolean", "required": true}
            ]),
        );
        let management = fixture.management(false);
        let spec = ScheduleSpec::Daily {
            local_time: time(9, 0),
            time_zone: "UTC".to_string(),
        };

        // Enabling without a preset is refused: `query` has no default.
        let error = management
            .save_schedule(&task, &spec, Some(true))
            .unwrap_err();
        assert_eq!(error.detail.as_deref(), Some("schedule_inputs_unsatisfied"));
        assert!(error.message.contains("required input `query`"), "{error:?}");

        // A disabled schedule may be stored without a preset, but enabling it
        // later still requires one.
        let disabled = management
            .save_schedule(&task, &spec, Some(false))
            .unwrap();
        assert!(!disabled.enabled);
        assert_eq!(disabled.scheduled_inputs, None);
        assert!(management
            .set_schedule_enabled(&task, true)
            .unwrap_err()
            .message
            .contains("required input `query`"));

        // Secret keys can never be preset.
        let error = management
            .save_schedule_with_inputs(
                &task,
                &spec,
                Some(false),
                Some(json!({"query": "backup", "token": "s3cret"})),
            )
            .unwrap_err();
        assert_eq!(error.detail.as_deref(), Some("invalid_scheduled_inputs"));

        // A valid preset satisfies the required input and is persisted.
        let saved = management
            .save_schedule_with_inputs(&task, &spec, Some(true), Some(json!({"query": "backup"})))
            .unwrap();
        assert!(saved.enabled);
        assert_eq!(
            saved.scheduled_inputs.as_ref().and_then(|p| p.get("query")),
            Some(&Value::String("backup".into()))
        );

        // The scheduled trigger runs with the preset; without it admission
        // would reject the missing required input.
        fixture.clock.set(utc("2026-12-30T09:00:00Z"));
        assert_eq!(fixture.scheduler.tick().unwrap().fired, 1);
        assert_scheduled_requests(&fixture, &task, 1);
        wait_for_scheduled_execution_terminal(&fixture, &task);
        let rows = fixture
            .db
            .read_json(
                "SELECT inputs_digest FROM task_requests ORDER BY created_at DESC LIMIT 1",
                &[],
            )
            .unwrap();
        let digest = rows[0]["inputs_digest"].as_str().unwrap_or_default();
        assert!(digest.contains("query"), "{digest}");
        assert!(!digest.contains("backup"), "{digest}");
        assert!(!digest.contains("s3cret"), "{digest}");
    }
}
