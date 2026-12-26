//! Schedule runtime (doc/01 §6.2.1, §12.4; doc/02 §10, §13.1; doc/03 §28).
//!
//! The scheduler persists plans in SQLite and keeps only the next enabled
//! occurrence in memory. It reuses the pure `domain::schedule` engine and
//! submits scheduled triggers through `TaskService`; the request row and the
//! schedule high-water mark (`schedules.last_scheduled_at`) are committed in
//! one transaction. Process waits never happen while holding a database lock.
#![allow(dead_code)]

use crate::application::request_repository::{self as repo, Principal, TriggerType};
use crate::application::task_service::{
    Clock, ScheduleAcceptance, SubmitRequest, TaskError, TaskErrorCode, TaskService,
};
use crate::domain::schedule::{is_misfire, ScheduleSpec};
use crate::infrastructure::db::{Database, DbError};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// Principal recorded for scheduled trigger requests.
pub const SCHEDULER_PRINCIPAL_ID: &str = "scheduler";

#[derive(Debug, Clone, PartialEq)]
pub struct ScheduleRecord {
    pub id: String,
    pub task_id: String,
    pub registration_id: String,
    pub spec: ScheduleSpec,
    pub spec_json: String,
    pub enabled: bool,
    pub last_scheduled_at: Option<String>,
    pub next_occurrence_utc: Option<String>,
    /// Non-sensitive preset applied to scheduled triggers (doc/01 §6.2.2).
    pub scheduled_inputs: Option<serde_json::Map<String, serde_json::Value>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TickReport {
    pub fired: usize,
    pub misfired: usize,
    pub skipped: usize,
    pub failed: usize,
    pub retries_started: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchedulerError {
    InvalidSchedule(String),
    NotFound(String),
    Storage(String),
    Task(TaskError),
}

impl fmt::Display for SchedulerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSchedule(message) => write!(f, "invalid schedule: {message}"),
            Self::NotFound(message) => write!(f, "schedule not found: {message}"),
            Self::Storage(message) => write!(f, "scheduler storage error: {message}"),
            Self::Task(error) => write!(f, "scheduler task error: {error}"),
        }
    }
}

impl std::error::Error for SchedulerError {}

impl From<DbError> for SchedulerError {
    fn from(error: DbError) -> Self {
        Self::Storage(error.to_string())
    }
}

impl From<TaskError> for SchedulerError {
    fn from(error: TaskError) -> Self {
        Self::Task(error)
    }
}

struct SchedulerInner {
    db: Arc<Database>,
    tasks: TaskService,
    clock: Arc<dyn Clock>,
    tick_lock: Mutex<()>,
    plans: Mutex<HashMap<String, CachedPlan>>,
}

#[derive(Debug, Clone)]
struct CachedPlan {
    task_id: String,
    spec_json: String,
    high_water: Option<DateTime<Utc>>,
    next: DateTime<Utc>,
}

/// Cloneable scheduler handle.
#[derive(Clone)]
pub struct Scheduler {
    inner: Arc<SchedulerInner>,
}

impl Scheduler {
    pub fn new(db: Arc<Database>, tasks: TaskService, clock: Arc<dyn Clock>) -> Self {
        Self {
            inner: Arc::new(SchedulerInner {
                db,
                tasks,
                clock,
                tick_lock: Mutex::new(()),
                plans: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub fn from_task_service(tasks: TaskService) -> Self {
        let db = tasks.database();
        let clock = tasks.clock();
        Self::new(db, tasks, clock)
    }

    /// Create or replace the single schedule bound to the task behind
    /// `registration_id`. Editing preserves the high-water mark.
    pub fn put_schedule(
        &self,
        registration_id: &str,
        spec: &ScheduleSpec,
        enabled: bool,
    ) -> Result<ScheduleRecord, SchedulerError> {
        spec.validate().map_err(SchedulerError::InvalidSchedule)?;
        let _guard = self
            .inner
            .tick_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = self.inner.clock.now();
        let now_ts = format_ts(now);
        let spec_json = serde_json::to_string(spec)
            .map_err(|error| SchedulerError::Storage(error.to_string()))?;
        let Some(task_id) = self.inner.task_id_for(registration_id)? else {
            return Err(SchedulerError::NotFound(format!(
                "no task definition for registration `{registration_id}`"
            )));
        };
        let existing = self.inner.schedule_row_for_task(&task_id)?;
        let high_water = match existing
            .as_ref()
            .and_then(|row| row.last_scheduled_at.as_deref())
        {
            Some(raw) => Some(parse_ts(raw)?),
            None => None,
        };
        let next = if enabled {
            Some(next_future(spec, now, high_water))
        } else {
            None
        };
        let next_ts = next.map(format_ts);
        let created_at = existing
            .as_ref()
            .map(|row| row.created_at.clone())
            .unwrap_or_else(|| now_ts.clone());
        let last_occurrence = existing
            .as_ref()
            .and_then(|row| row.last_occurrence_utc.clone());
        let activity_kind = match existing.as_ref() {
            None => "schedule_created",
            Some(row) if row.spec_json != spec_json => "schedule_updated",
            Some(row) if row.enabled != enabled => {
                if enabled {
                    "schedule_enabled"
                } else {
                    "schedule_disabled"
                }
            }
            Some(_) => "schedule_saved",
        };
        let id = match existing.as_ref() {
            Some(row) => {
                let id = row.id.clone();
                let expected_spec = row.spec_json.clone();
                let activity_id = id.clone();
                self.inner.db.with_write_txn(|tx| {
                    let changed = tx.execute(
                        "UPDATE schedules
                         SET spec_json = ?2, enabled = ?3, next_occurrence_utc = ?4, updated_at = ?5
                         WHERE id = ?1 AND spec_json = ?6",
                        rusqlite::params![
                            &id,
                            &spec_json,
                            if enabled { 1 } else { 0 },
                            next_ts,
                            &now_ts,
                            &expected_spec
                        ],
                    )?;
                    if changed != 1 {
                        return Err(DbError::Msg(
                            "schedule plan changed while saving".to_string(),
                        ));
                    }
                    let payload = json!({
                        "registrationId": registration_id,
                        "scheduleId": activity_id,
                        "enabled": enabled,
                        "spec": spec,
                    });
                    repo::insert_activity_tx(
                        tx,
                        "task",
                        registration_id,
                        activity_kind,
                        &format!("Task schedule {activity_kind}"),
                        Some(&payload),
                        &now_ts,
                    )?;
                    Ok(())
                })?;
                id
            }
            None => {
                let id = Uuid::new_v4().to_string();
                let activity_id = id.clone();
                self.inner.db.with_write_txn(|tx| {
                    tx.execute(
                        "INSERT INTO schedules
                             (id, task_id, spec_json, enabled, last_occurrence_utc,
                              next_occurrence_utc, last_scheduled_at, created_at, updated_at)
                         VALUES (?1, ?2, ?3, ?4, NULL, ?5, NULL, ?6, ?7)",
                        rusqlite::params![
                            &id,
                            &task_id,
                            &spec_json,
                            if enabled { 1 } else { 0 },
                            next_ts,
                            &created_at,
                            &now_ts
                        ],
                    )?;
                    let payload = json!({
                        "registrationId": registration_id,
                        "scheduleId": activity_id,
                        "enabled": enabled,
                        "spec": spec,
                    });
                    repo::insert_activity_tx(
                        tx,
                        "task",
                        registration_id,
                        activity_kind,
                        &format!("Task schedule {activity_kind}"),
                        Some(&payload),
                        &now_ts,
                    )?;
                    Ok(())
                })?;
                id
            }
        };
        let mut plans = self
            .inner
            .plans
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(next) = next {
            plans.insert(
                id.clone(),
                CachedPlan {
                    task_id: task_id.clone(),
                    spec_json: spec_json.clone(),
                    high_water,
                    next,
                },
            );
        } else {
            plans.remove(&id);
        }
        drop(plans);
        let last_scheduled_at = existing
            .as_ref()
            .and_then(|row| row.last_scheduled_at.clone());
        let _ = last_occurrence;
        Ok(ScheduleRecord {
            id,
            task_id,
            registration_id: registration_id.to_string(),
            spec: spec.clone(),
            spec_json,
            enabled,
            last_scheduled_at,
            next_occurrence_utc: next_ts,
            scheduled_inputs: existing
                .as_ref()
                .and_then(|row| row.scheduled_inputs_json.as_deref())
                .and_then(|raw| {
                    serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(raw).ok()
                }),
        })
    }

    pub fn set_schedule_enabled(
        &self,
        registration_id: &str,
        enabled: bool,
    ) -> Result<ScheduleRecord, SchedulerError> {
        let Some(existing) = self.get_schedule(registration_id)? else {
            return Err(SchedulerError::NotFound(format!(
                "no schedule for registration `{registration_id}`"
            )));
        };
        self.put_schedule(registration_id, &existing.spec, enabled)
    }

    /// Replace the non-sensitive preset applied to scheduled triggers
    /// (doc/01 §6.2.2). Validation against the manifest happens in the
    /// application layer; this only persists the JSON object.
    pub fn set_scheduled_inputs(
        &self,
        registration_id: &str,
        preset: Option<&serde_json::Map<String, serde_json::Value>>,
    ) -> Result<(), SchedulerError> {
        let Some(task_id) = self.inner.task_id_for(registration_id)? else {
            return Err(SchedulerError::NotFound(format!(
                "no task definition for registration `{registration_id}`"
            )));
        };
        let raw = match preset {
            Some(preset) => Some(
                serde_json::to_string(preset)
                    .map_err(|error| SchedulerError::Storage(error.to_string()))?,
            ),
            None => None,
        };
        self.inner.db.with_write_txn(|tx| {
            let changed = tx.execute(
                "UPDATE schedules SET scheduled_inputs_json = ?2, updated_at = ?3
                 WHERE task_id = ?1",
                rusqlite::params![&task_id, raw.as_deref(), format_ts(self.inner.clock.now())],
            )?;
            if changed != 1 {
                return Err(DbError::Msg(format!(
                    "no schedule for registration `{registration_id}`"
                )));
            }
            Ok(())
        })?;
        Ok(())
    }

    pub fn remove_schedule(&self, registration_id: &str) -> Result<bool, SchedulerError> {
        let _guard = self
            .inner
            .tick_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(task_id) = self.inner.task_id_for(registration_id)? else {
            return Ok(false);
        };
        let existing = self.inner.schedule_row_for_task(&task_id)?;
        let Some(row) = existing else {
            return Ok(false);
        };
        let removed = self.inner.db.with_write_txn(|tx| {
            let changed = tx.execute(
                "DELETE FROM schedules WHERE id = ?1 AND spec_json = ?2",
                rusqlite::params![&row.id, &row.spec_json],
            )?;
            if changed == 1 {
                let payload = json!({
                    "registrationId": row.registration_id,
                    "scheduleId": row.id,
                });
                repo::insert_activity_tx(
                    tx,
                    "task",
                    &row.registration_id,
                    "schedule_deleted",
                    "Task schedule deleted",
                    Some(&payload),
                    &format_ts(self.inner.clock.now()),
                )?;
            }
            Ok(changed == 1)
        })?;
        self.inner
            .plans
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&row.id);
        Ok(removed)
    }

    pub fn get_schedule(
        &self,
        registration_id: &str,
    ) -> Result<Option<ScheduleRecord>, SchedulerError> {
        let rows = self.inner.db.read_json(
            "SELECT s.id AS id, s.task_id AS task_id, t.registration_id AS registration_id,
                    s.spec_json AS spec_json, s.enabled AS enabled,
                    s.last_occurrence_utc AS last_occurrence_utc,
                    s.next_occurrence_utc AS next_occurrence_utc,
                    s.last_scheduled_at AS last_scheduled_at,
        s.scheduled_inputs_json AS scheduled_inputs_json,
                    s.created_at AS created_at
             FROM schedules s
             JOIN task_definitions t ON t.id = s.task_id
             WHERE t.registration_id = ?1
             LIMIT 1",
            &[&registration_id],
        )?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        Ok(Some(row_to_schedule_record(row)?))
    }

    /// Compute the next `count` strictly-future occurrences for a validated
    /// `ScheduleSpec`, using the scheduler clock and the existing pure domain
    /// engine. Preview never mutates plans, cache or the database.
    pub fn preview_next(
        &self,
        spec: &ScheduleSpec,
        count: usize,
    ) -> Result<Vec<String>, SchedulerError> {
        spec.validate().map_err(SchedulerError::InvalidSchedule)?;
        let now = self.inner.clock.now();
        let mut cursor = now;
        let mut occurrences = Vec::with_capacity(count);
        for _ in 0..count {
            let next = spec.next_after(cursor);
            occurrences.push(format_ts(next));
            cursor = next;
        }
        Ok(occurrences)
    }

    /// Startup initialisation: compute only the next strictly-future
    /// occurrence for every enabled schedule (never replay past ones).
    pub fn start(&self) -> Result<usize, SchedulerError> {
        let _guard = self
            .inner
            .tick_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = self.inner.clock.now();
        let now_ts = format_ts(now);
        let rows = self.inner.load_schedule_rows()?;
        let mut planned = 0usize;
        for row in rows {
            if !row.enabled {
                self.inner.plans_remove(&row.id);
                continue;
            }
            let spec = parse_row_spec(&row)?;
            let high_water = match row.last_scheduled_at.as_deref() {
                Some(raw) => Some(parse_ts(raw)?),
                None => None,
            };
            let next = next_future(&spec, now, high_water);
            self.inner.persist_next_if_changed(&row, next, &now_ts)?;
            self.inner.plans_insert(
                &row.id,
                CachedPlan {
                    task_id: row.task_id.clone(),
                    spec_json: row.spec_json.clone(),
                    high_water,
                    next,
                },
            );
            planned += 1;
        }
        Ok(planned)
    }

    /// One scheduler tick: advance due plans atomically, drive due retries.
    pub fn tick(&self) -> Result<TickReport, SchedulerError> {
        let _guard = self
            .inner
            .tick_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = self.inner.clock.now();
        let now_ts = format_ts(now);
        let mut report = TickReport {
            retries_started: self.inner.tasks.process_due_retries()?,
            ..TickReport::default()
        };
        let rows = self.inner.load_schedule_rows()?;
        let mut seen = HashSet::new();
        for row in &rows {
            seen.insert(row.id.clone());
            if !row.enabled {
                self.inner.plans_remove(&row.id);
                continue;
            }
            let spec = match parse_row_spec(row) {
                Ok(spec) => spec,
                Err(_) => {
                    self.inner.plans_remove(&row.id);
                    continue;
                }
            };
            let high_water = match row.last_scheduled_at.as_deref() {
                Some(raw) => Some(parse_ts(raw)?),
                None => None,
            };
            let cached = self.inner.plans_get(&row.id).filter(|plan| {
                plan.task_id == row.task_id
                    && plan.spec_json == row.spec_json
                    && plan.high_water == high_water
            });
            let next = match cached {
                Some(plan) => plan.next,
                None => {
                    let next = next_future(&spec, now, high_water);
                    self.inner.persist_next_if_changed(row, next, &now_ts)?;
                    self.inner.plans_insert(
                        &row.id,
                        CachedPlan {
                            task_id: row.task_id.clone(),
                            spec_json: row.spec_json.clone(),
                            high_water,
                            next,
                        },
                    );
                    next
                }
            };
            if now < next {
                continue;
            }
            // A stale cache entry from before a rollback or another handler:
            // never fire at or before the high-water mark.
            if high_water.is_some_and(|high| next <= high) {
                let new_next = next_future(&spec, now, high_water);
                self.inner.persist_next_if_changed(row, new_next, &now_ts)?;
                self.inner.plans_insert(
                    &row.id,
                    CachedPlan {
                        task_id: row.task_id.clone(),
                        spec_json: row.spec_json.clone(),
                        high_water,
                        next: new_next,
                    },
                );
                report.skipped += 1;
                continue;
            }
            if is_misfire(next, now) {
                let after = next_future(&spec, now, Some(next));
                let consumed = self
                    .inner
                    .accept_schedule_occurrence(row, next, after, &now_ts)?;
                if consumed {
                    self.inner.plans_insert(
                        &row.id,
                        CachedPlan {
                            task_id: row.task_id.clone(),
                            spec_json: row.spec_json.clone(),
                            high_water: Some(next),
                            next: after,
                        },
                    );
                    report.misfired += 1;
                } else {
                    self.inner.plans_remove(&row.id);
                    report.skipped += 1;
                }
                continue;
            }
            // Due within the 60s tolerance: submit a scheduled request and
            // advance the high-water mark atomically in TaskService.
            let scheduled_ts = format_ts(next);
            let after = spec.next_after(next);
            let after_ts = format_ts(after);
            let request =
                SubmitRequest::new(&row.registration_id, Principal::system(SCHEDULER_PRINCIPAL_ID))
                    .with_trigger(TriggerType::Schedule)
                    .with_scheduled_at(scheduled_ts.clone())
                    .with_inputs(preset_map(row));
            let acceptance = ScheduleAcceptance {
                schedule_id: row.id.clone(),
                expected_spec_json: row.spec_json.clone(),
                scheduled_at: scheduled_ts,
                next_occurrence_utc: after_ts,
            };
            match self.inner.tasks.submit_scheduled(request, acceptance) {
                Ok(_receipt) => {
                    self.inner.plans_insert(
                        &row.id,
                        CachedPlan {
                            task_id: row.task_id.clone(),
                            spec_json: row.spec_json.clone(),
                            high_water: Some(next),
                            next: after,
                        },
                    );
                    report.fired += 1;
                }
                Err(error) if error.code == TaskErrorCode::Conflict => {
                    // Another tick/instance already handled this occurrence or
                    // the plan changed; reload fresh state next tick.
                    self.inner.plans_remove(&row.id);
                    report.skipped += 1;
                }
                Err(error) if is_permanent_admission_error(error.code) => {
                    let consumed = self
                        .inner
                        .accept_schedule_occurrence(row, next, after, &now_ts)?;
                    if consumed {
                        self.inner.plans_insert(
                            &row.id,
                            CachedPlan {
                                task_id: row.task_id.clone(),
                                spec_json: row.spec_json.clone(),
                                high_water: Some(next),
                                next: after,
                            },
                        );
                    } else {
                        self.inner.plans_remove(&row.id);
                    }
                    report.failed += 1;
                }
                Err(error) => return Err(SchedulerError::Task(error)),
            }
        }
        self.inner
            .plans
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|id, _| seen.contains(id));
        Ok(report)
    }
}

fn is_permanent_admission_error(code: TaskErrorCode) -> bool {
    matches!(
        code,
        TaskErrorCode::InvalidArgument
            | TaskErrorCode::Forbidden
            | TaskErrorCode::TargetNotFound
            | TaskErrorCode::TargetUnavailable
            | TaskErrorCode::InvalidInput
            | TaskErrorCode::NotFound
    )
}

#[derive(Debug, Clone)]
struct ScheduleRow {
    id: String,
    task_id: String,
    registration_id: String,
    spec_json: String,
    enabled: bool,
    last_occurrence_utc: Option<String>,
    next_occurrence_utc: Option<String>,
    last_scheduled_at: Option<String>,
    scheduled_inputs_json: Option<String>,
    created_at: String,
}

fn row_opt_text(row: &crate::infrastructure::db::ReadRow, key: &str) -> Option<String> {
    row.get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

fn row_text(
    row: &crate::infrastructure::db::ReadRow,
    key: &str,
) -> Result<String, SchedulerError> {
    row_opt_text(row, key)
        .ok_or_else(|| SchedulerError::Storage(format!("schedule field `{key}` is missing")))
}

fn row_bool(row: &crate::infrastructure::db::ReadRow, key: &str) -> bool {
    match row.get(key) {
        Some(serde_json::Value::Bool(value)) => *value,
        Some(serde_json::Value::Number(value)) => value.as_i64().unwrap_or(0) != 0,
        _ => false,
    }
}

fn row_to_schedule_record(
    row: &crate::infrastructure::db::ReadRow,
) -> Result<ScheduleRecord, SchedulerError> {
    let spec_json = row_text(row, "spec_json")?;
    let spec: ScheduleSpec = serde_json::from_str(&spec_json)
        .map_err(|error| SchedulerError::InvalidSchedule(error.to_string()))?;
    Ok(ScheduleRecord {
        id: row_text(row, "id")?,
        task_id: row_text(row, "task_id")?,
        registration_id: row_text(row, "registration_id")?,
        spec,
        spec_json,
        enabled: row_bool(row, "enabled"),
        last_scheduled_at: row_opt_text(row, "last_scheduled_at"),
        next_occurrence_utc: row_opt_text(row, "next_occurrence_utc"),
        scheduled_inputs: row_opt_text(row, "scheduled_inputs_json")
            .and_then(|raw| serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&raw).ok()),
    })
}

fn preset_map(row: &ScheduleRow) -> serde_json::Map<String, serde_json::Value> {
    row.scheduled_inputs_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(raw).ok())
        .unwrap_or_default()
}

fn parse_row_spec(row: &ScheduleRow) -> Result<ScheduleSpec, SchedulerError> {
    let spec: ScheduleSpec = serde_json::from_str(&row.spec_json)
        .map_err(|error| SchedulerError::InvalidSchedule(error.to_string()))?;
    spec.validate().map_err(SchedulerError::InvalidSchedule)?;
    Ok(spec)
}

impl SchedulerInner {
    fn task_id_for(&self, registration_id: &str) -> Result<Option<String>, SchedulerError> {
        let rows = self.db.read_json(
            "SELECT t.id FROM task_definitions t
             JOIN registered_scripts r ON r.id = t.registration_id
             WHERE t.registration_id = ?1 AND r.kind = 'task' AND r.removed_at IS NULL
             ORDER BY t.created_at ASC, t.id ASC LIMIT 1",
            &[&registration_id],
        )?;
        Ok(rows.first().and_then(|row| row_opt_text(row, "id")))
    }

    fn schedule_row_for_task(&self, task_id: &str) -> Result<Option<ScheduleRow>, SchedulerError> {
        let rows = self.db.read_json(
            "SELECT s.id AS id, s.task_id AS task_id, t.registration_id AS registration_id,
                    s.spec_json AS spec_json, s.enabled AS enabled,
                    s.last_occurrence_utc AS last_occurrence_utc,
                    s.next_occurrence_utc AS next_occurrence_utc,
                    s.last_scheduled_at AS last_scheduled_at,
        s.scheduled_inputs_json AS scheduled_inputs_json,
                    s.created_at AS created_at
             FROM schedules s
             JOIN task_definitions t ON t.id = s.task_id
             WHERE s.task_id = ?1
             LIMIT 1",
            &[&task_id],
        )?;
        rows.first().map(row_to_schedule_row).transpose()
    }

    fn load_schedule_rows(&self) -> Result<Vec<ScheduleRow>, SchedulerError> {
        let rows = self.db.read_json(
            "SELECT s.id AS id, s.task_id AS task_id, t.registration_id AS registration_id,
                    s.spec_json AS spec_json, s.enabled AS enabled,
                    s.last_occurrence_utc AS last_occurrence_utc,
                    s.next_occurrence_utc AS next_occurrence_utc,
                    s.last_scheduled_at AS last_scheduled_at,
        s.scheduled_inputs_json AS scheduled_inputs_json,
                    s.created_at AS created_at
             FROM schedules s
             JOIN task_definitions t ON t.id = s.task_id
             ORDER BY s.id ASC",
            &[],
        )?;
        rows.iter().map(row_to_schedule_row).collect()
    }

    fn plans_get(&self, id: &str) -> Option<CachedPlan> {
        self.plans
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(id)
            .cloned()
    }

    fn plans_insert(&self, id: &str, plan: CachedPlan) {
        self.plans
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(id.to_string(), plan);
    }

    fn plans_remove(&self, id: &str) {
        self.plans
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(id);
    }

    fn persist_next_if_changed(
        &self,
        row: &ScheduleRow,
        next: DateTime<Utc>,
        now_ts: &str,
    ) -> Result<(), SchedulerError> {
        let next_ts = format_ts(next);
        if row.next_occurrence_utc.as_deref() == Some(next_ts.as_str()) {
            return Ok(());
        }
        let row_id = row.id.clone();
        let spec_json = row.spec_json.clone();
        self.db.with_write_txn(|tx| {
            repo::update_schedule_next_tx(
                tx,
                &row_id,
                &spec_json,
                Some(&next_ts),
                now_ts,
            )?;
            Ok(())
        })?;
        Ok(())
    }

    fn accept_schedule_occurrence(
        &self,
        row: &ScheduleRow,
        occurrence: DateTime<Utc>,
        next: DateTime<Utc>,
        now_ts: &str,
    ) -> Result<bool, SchedulerError> {
        let scheduled_ts = format_ts(occurrence);
        let next_ts = format_ts(next);
        let row_id = row.id.clone();
        let spec_json = row.spec_json.clone();
        let accepted = self.db.with_write_txn(|tx| {
            repo::accept_schedule_occurrence_tx(
                tx,
                &row_id,
                &spec_json,
                &scheduled_ts,
                &next_ts,
                now_ts,
            )
        })?;
        Ok(accepted)
    }
}

fn row_to_schedule_row(
    row: &crate::infrastructure::db::ReadRow,
) -> Result<ScheduleRow, SchedulerError> {
    Ok(ScheduleRow {
        id: row_text(row, "id")?,
        task_id: row_text(row, "task_id")?,
        registration_id: row_text(row, "registration_id")?,
        spec_json: row_text(row, "spec_json")?,
        enabled: row_bool(row, "enabled"),
        last_occurrence_utc: row_opt_text(row, "last_occurrence_utc"),
        next_occurrence_utc: row_opt_text(row, "next_occurrence_utc"),
        last_scheduled_at: row_opt_text(row, "last_scheduled_at"),
        scheduled_inputs_json: row_opt_text(row, "scheduled_inputs_json"),
        created_at: row_opt_text(row, "created_at").unwrap_or_default(),
    })
}

fn format_ts(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn parse_ts(raw: &str) -> Result<DateTime<Utc>, SchedulerError> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|error| SchedulerError::Storage(format!("invalid timestamp `{raw}`: {error}")))
}

fn next_future(
    spec: &ScheduleSpec,
    now: DateTime<Utc>,
    high_water: Option<DateTime<Utc>>,
) -> DateTime<Utc> {
    let base = match high_water {
        Some(high) if high > now => high,
        _ => now,
    };
    spec.next_after(base)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::registration_service::{
        RegisterRequest, RegistrationService, TaskPolicy,
    };
    use crate::application::request_repository::{
        Principal, TriggerType,
    };
    use crate::application::task_service::{
        AllowAllAuthorizer, AttemptJob, ExecutorError, ExecutorOutcome, RunControl, ScriptExecutor,
        SubmitRequest, TaskComponents, TaskErrorCode,
    };
    use crate::domain::types::OverlapPolicy;
    use crate::platform::windows::credentials::RequestKeyStore;
    use chrono::{Duration, NaiveTime, Weekday};
    use serde_json::{json, Value};
    use std::collections::VecDeque;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration as StdDuration, Instant};
    use uuid::Uuid;

    fn utc(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn ts(dt: DateTime<Utc>) -> String {
        dt.to_rfc3339_opts(SecondsFormat::Millis, true)
    }

    struct TempEnv {
        root: PathBuf,
        data_dir: PathBuf,
        db: Arc<Database>,
    }

    impl TempEnv {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "pm-sched-{label}-{}",
                Uuid::new_v4()
            ));
            let data_dir = root.join("data");
            fs::create_dir_all(&data_dir).unwrap();
            let db = Arc::new(Database::open_file(&data_dir.join("app.db")).unwrap());
            Self {
                root,
                data_dir,
                db,
            }
        }

        fn service(&self, components: TaskComponents) -> TaskService {
            let key_store = Arc::new(RequestKeyStore::dpapi(self.data_dir.join("request_dedup.key")));
            TaskService::with_components(
                self.db.clone(),
                &self.data_dir,
                key_store,
                components,
            )
        }
    }

    impl Drop for TempEnv {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    struct TempPackage {
        root: PathBuf,
    }

    impl TempPackage {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "pm-sched-pkg-{label}-{}",
                Uuid::new_v4()
            ));
            fs::create_dir_all(&root).unwrap();
            let manifest = json!({
                "manifestVersion": 1,
                "protocolVersion": "1.1",
                "id": format!("pm.test.sched.{label}"),
                "name": "Scheduled Test Task",
                "version": "1.0.0",
                "kind": "task",
                "entry": {
                    "executable": "./run.exe",
                    "args": [],
                    "workingDirectory": "."
                }
            });
            fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
            fs::write(root.join("run.exe"), "").unwrap();
            Self { root }
        }
    }

    impl Drop for TempPackage {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn task_policy(max_retries: u32, retry_interval: u64) -> TaskPolicy {
        TaskPolicy {
            timeout_seconds: None,
            max_retries,
            retry_interval_seconds: retry_interval,
            stop_grace_seconds: 10,
            overlap_policy: OverlapPolicy::Skip,
            max_parallel_executions: 4,
        }
    }

    fn register_task(env: &TempEnv, label: &str, policy: TaskPolicy) -> (TempPackage, String) {
        let pkg = TempPackage::new(label);
        let record = RegistrationService::new(&env.db)
            .register(
                RegisterRequest::new(&pkg.root)
                    .with_trust_confirmed(true)
                    .with_task_policy(policy),
            )
            .unwrap_or_else(|error| panic!("register {label}: {error}"));
        (pkg, record.id)
    }

    struct TestClock {
        now: Mutex<DateTime<Utc>>,
    }

    impl TestClock {
        fn new(now: DateTime<Utc>) -> Self {
            Self {
                now: Mutex::new(now),
            }
        }

        fn set(&self, now: DateTime<Utc>) {
            *self.now.lock().unwrap() = now;
        }

        fn advance_secs(&self, seconds: i64) {
            *self.now.lock().unwrap() += Duration::seconds(seconds);
        }
    }

    impl Clock for TestClock {
        fn now(&self) -> DateTime<Utc> {
            *self.now.lock().unwrap()
        }
    }

    struct QueueExecutor {
        outcomes: Mutex<VecDeque<ExecutorOutcome>>,
        calls: AtomicUsize,
    }

    impl QueueExecutor {
        fn new(outcomes: Vec<ExecutorOutcome>) -> Self {
            Self {
                outcomes: Mutex::new(outcomes.into()),
                calls: AtomicUsize::new(0),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl ScriptExecutor for QueueExecutor {
        fn execute(
            &self,
            _job: AttemptJob,
            _control: Arc<RunControl>,
            on_started: &(dyn Fn() + Send + Sync),
        ) -> Result<ExecutorOutcome, ExecutorError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            on_started();
            Ok(self
                .outcomes
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(ExecutorOutcome::Exited { exit_code: 0 }))
        }
    }

    struct Fixture {
        _pkg: TempPackage,
        env: TempEnv,
        reg: String,
        clock: Arc<TestClock>,
        scheduler: Scheduler,
        service: TaskService,
        executor: Arc<QueueExecutor>,
    }

    fn fixture(
        label: &str,
        at: DateTime<Utc>,
        policy: TaskPolicy,
        outcomes: Vec<ExecutorOutcome>,
    ) -> Fixture {
        let env = TempEnv::new(label);
        let clock = Arc::new(TestClock::new(at));
        let (pkg, reg) = register_task(&env, label, policy);
        let executor = Arc::new(QueueExecutor::new(outcomes));
        let components = TaskComponents::new()
            .with_clock(clock.clone())
            .with_authorizer(Arc::new(AllowAllAuthorizer))
            .with_executor(executor.clone());
        let service = env.service(components);
        let scheduler = Scheduler::new(env.db.clone(), service.clone(), clock.clone());
        Fixture {
            _pkg: pkg,
            env,
            reg,
            clock,
            scheduler,
            service,
            executor,
        }
    }

    fn count(env: &TempEnv, sql: &str) -> i64 {
        env.db.read_json(sql, &[]).unwrap()[0]["n"]
            .as_i64()
            .unwrap()
    }

    fn request_count(f: &Fixture) -> i64 {
        count(
            &f.env,
            &format!(
                "SELECT COUNT(*) AS n FROM task_requests WHERE registration_id = '{}'",
                f.reg
            ),
        )
    }

    fn schedule_row(f: &Fixture) -> Value {
        Value::Object(
            f.env
                .db
                .read_json(
                    "SELECT s.* FROM schedules s JOIN task_definitions t ON t.id = s.task_id \
                     WHERE t.registration_id = ?1",
                    &[&f.reg],
                )
                .unwrap()[0]
                .clone(),
        )
    }

    fn wait_for_execution(
        service: &TaskService,
        execution_id: &str,
        predicate: impl Fn(&crate::application::task_service::ExecutionSnapshot) -> bool,
    ) -> crate::application::task_service::ExecutionSnapshot {
        let deadline = Instant::now() + StdDuration::from_secs(5);
        loop {
            if let Some(snapshot) = service.get_execution(execution_id).unwrap() {
                if predicate(&snapshot) {
                    return snapshot;
                }
            }
            if Instant::now() >= deadline {
                panic!("timed out waiting for execution {execution_id}");
            }
            std::thread::sleep(StdDuration::from_millis(10));
        }
    }

    fn wait_for_requests(f: &Fixture, expected: i64) {
        let deadline = Instant::now() + StdDuration::from_secs(5);
        while request_count(f) < expected {
            if Instant::now() >= deadline {
                panic!(
                    "timed out waiting for {expected} requests, got {}",
                    request_count(f)
                );
            }
            std::thread::sleep(StdDuration::from_millis(10));
        }
    }

    fn execution_id_of_first_request(f: &Fixture) -> String {
        let rows = f
            .env
            .db
            .read_json(
                "SELECT execution_id FROM task_requests WHERE registration_id = ?1 \
                 ORDER BY created_at ASC, id ASC",
                &[&f.reg],
            )
            .unwrap();
        rows[0]["execution_id"].as_str().unwrap().to_string()
    }

    fn daily(hour: u32, minute: u32, zone: &str) -> ScheduleSpec {
        ScheduleSpec::Daily {
            local_time: NaiveTime::from_hms_opt(hour, minute, 0).unwrap(),
            time_zone: zone.to_string(),
        }
    }

    #[test]
    fn dst_gap_is_skipped_and_ambiguous_time_fires_only_once() {
        // Spring gap: 2026-03-08 02:30 America/New_York does not exist.
        let f = fixture(
            "dst-gap",
            utc("2026-03-07T08:00:00Z"),
            task_policy(0, 30),
            vec![],
        );
        let spec = daily(2, 30, "America/New_York");
        let rec = f.scheduler.put_schedule(&f.reg, &spec, true).unwrap();
        assert_eq!(
            rec.next_occurrence_utc.as_deref(),
            Some(ts(utc("2026-03-09T06:30:00Z")).as_str())
        );
        // The nonexistent local time is never fired.
        f.clock.set(utc("2026-03-08T06:30:00Z"));
        let report = f.scheduler.tick().unwrap();
        assert_eq!(report.fired, 0);
        assert_eq!(request_count(&f), 0);
        // The next existing local occurrence fires normally.
        f.clock.set(utc("2026-03-09T06:30:00Z"));
        let report = f.scheduler.tick().unwrap();
        assert_eq!(report.fired, 1);
        wait_for_requests(&f, 1);
        let rows = f
            .env
            .db
            .read_json(
                "SELECT trigger_type, scheduled_at FROM task_requests WHERE registration_id = ?1",
                &[&f.reg],
            )
            .unwrap();
        assert_eq!(rows[0]["trigger_type"].as_str(), Some("schedule"));
        assert_eq!(
            rows[0]["scheduled_at"].as_str(),
            Some(ts(utc("2026-03-09T06:30:00Z")).as_str())
        );

        // Fall back ambiguity: 2026-11-01 01:30 America/New_York occurs twice;
        // only the earliest mapping (05:30Z) fires.
        let f2 = fixture(
            "dst-ambiguity",
            utc("2026-10-31T20:00:00Z"),
            task_policy(0, 30),
            vec![],
        );
        let spec2 = daily(1, 30, "America/New_York");
        let rec2 = f2.scheduler.put_schedule(&f2.reg, &spec2, true).unwrap();
        assert_eq!(
            rec2.next_occurrence_utc.as_deref(),
            Some(ts(utc("2026-11-01T05:30:00Z")).as_str())
        );
        f2.clock.set(utc("2026-11-01T05:30:00Z"));
        assert_eq!(f2.scheduler.tick().unwrap().fired, 1);
        wait_for_requests(&f2, 1);
        // Second mapping 06:30Z must not fire and the next occurrence is the
        // following day.
        f2.clock.set(utc("2026-11-01T06:30:00Z"));
        assert_eq!(f2.scheduler.tick().unwrap().fired, 0);
        assert_eq!(request_count(&f2), 1);
        assert_eq!(
            schedule_row(&f2)["next_occurrence_utc"].as_str(),
            Some(ts(utc("2026-11-02T06:30:00Z")).as_str())
        );
    }

    #[test]
    fn fires_at_exactly_60s_tolerance_and_misfires_after() {
        let f = fixture(
            "tolerance",
            utc("2026-06-01T08:00:00Z"),
            task_policy(0, 30),
            vec![],
        );
        f.scheduler
            .put_schedule(&f.reg, &daily(9, 0, "UTC"), true)
            .unwrap();
        f.clock.set(utc("2026-06-01T09:01:00Z"));
        let report = f.scheduler.tick().unwrap();
        assert_eq!(report.fired, 1);
        assert_eq!(report.misfired, 0);
        wait_for_requests(&f, 1);
        let exec = execution_id_of_first_request(&f);
        wait_for_execution(&f.service, &exec, |s| s.status.is_terminal());

        let f2 = fixture(
            "misfire",
            utc("2026-06-01T08:00:00Z"),
            task_policy(0, 30),
            vec![],
        );
        f2.scheduler
            .put_schedule(&f2.reg, &daily(9, 0, "UTC"), true)
            .unwrap();
        // One second past the 60s tolerance: skipped, never replayed, and
        // not a request.
        f2.clock.set(utc("2026-06-01T09:01:01Z"));
        let report = f2.scheduler.tick().unwrap();
        assert_eq!(report.fired, 0);
        assert_eq!(report.misfired, 1);
        assert_eq!(request_count(&f2), 0);
        let row = schedule_row(&f2);
        assert_eq!(
            row["last_scheduled_at"].as_str(),
            Some(ts(utc("2026-06-01T09:00:00Z")).as_str())
        );
        assert_eq!(
            row["next_occurrence_utc"].as_str(),
            Some(ts(utc("2026-06-02T09:00:00Z")).as_str())
        );
    }

    #[test]
    fn missed_occurrences_are_not_replayed_and_startup_only_plans_future() {
        let f = fixture(
            "missed",
            utc("2026-06-01T08:00:00Z"),
            task_policy(0, 30),
            vec![],
        );
        f.scheduler
            .put_schedule(&f.reg, &daily(9, 0, "UTC"), true)
            .unwrap();
        // Jump far past several occurrences while "closed".
        f.clock.set(utc("2026-06-02T10:00:00Z"));
        let fresh = Scheduler::new(f.env.db.clone(), f.service.clone(), f.clock.clone());
        assert_eq!(fresh.start().unwrap(), 1);
        let report = fresh.tick().unwrap();
        assert_eq!(report.fired, 0);
        assert_eq!(report.misfired, 0);
        assert_eq!(request_count(&f), 0);
        assert_eq!(
            schedule_row(&f)["next_occurrence_utc"].as_str(),
            Some(ts(utc("2026-06-03T09:00:00Z")).as_str())
        );

        // Startup at 09:00:30 (inside the 60s tolerance) still only computes
        // the next strictly-future occurrence: no catch-up after a restart.
        let f2 = fixture(
            "startup-future",
            utc("2026-06-01T08:00:00Z"),
            task_policy(0, 30),
            vec![],
        );
        f2.scheduler
            .put_schedule(&f2.reg, &daily(9, 0, "UTC"), true)
            .unwrap();
        f2.clock.set(utc("2026-06-01T09:00:30Z"));
        let restarted = Scheduler::new(f2.env.db.clone(), f2.service.clone(), f2.clock.clone());
        restarted.start().unwrap();
        assert_eq!(restarted.tick().unwrap().fired, 0);
        assert_eq!(request_count(&f2), 0);
        assert_eq!(
            schedule_row(&f2)["next_occurrence_utc"].as_str(),
            Some(ts(utc("2026-06-02T09:00:00Z")).as_str())
        );
    }

    #[test]
    fn clock_rollback_edit_and_history_cleanup_never_refire() {
        let f = fixture(
            "rollback",
            utc("2026-06-01T08:59:00Z"),
            task_policy(0, 30),
            vec![],
        );
        let spec = daily(9, 0, "UTC");
        f.scheduler.put_schedule(&f.reg, &spec, true).unwrap();
        f.clock.set(utc("2026-06-01T09:00:00Z"));
        assert_eq!(f.scheduler.tick().unwrap().fired, 1);
        wait_for_requests(&f, 1);
        let exec = execution_id_of_first_request(&f);
        wait_for_execution(&f.service, &exec, |s| s.status.is_terminal());
        assert_eq!(
            schedule_row(&f)["last_scheduled_at"].as_str(),
            Some(ts(utc("2026-06-01T09:00:00Z")).as_str())
        );

        // Clock rollback must not re-trigger the same occurrence.
        f.clock.set(utc("2026-06-01T08:59:00Z"));
        assert_eq!(f.scheduler.tick().unwrap().fired, 0);
        assert_eq!(request_count(&f), 1);
        // Even a fresh scheduler instance at the rolled-back time respects
        // the high-water mark.
        let rollback_scheduler =
            Scheduler::new(f.env.db.clone(), f.service.clone(), f.clock.clone());
        rollback_scheduler.start().unwrap();
        assert_eq!(rollback_scheduler.tick().unwrap().fired, 0);
        assert_eq!(request_count(&f), 1);

        // Editing the plan keeps the high-water mark and recomputes only a
        // future occurrence, so the same 09:00 occurrence is not repeated.
        f.clock.set(utc("2026-06-01T09:00:00Z"));
        let edited = f.scheduler.put_schedule(&f.reg, &spec, true).unwrap();
        assert_eq!(
            edited.last_scheduled_at.as_deref(),
            Some(ts(utc("2026-06-01T09:00:00Z")).as_str())
        );
        assert_eq!(f.scheduler.tick().unwrap().fired, 0);
        assert_eq!(request_count(&f), 1);

        // Moving the edited time earlier does not replay today's past slot.
        f.clock.set(utc("2026-06-01T09:00:30Z"));
        let rec = f
            .scheduler
            .put_schedule(&f.reg, &daily(8, 30, "UTC"), true)
            .unwrap();
        assert_eq!(
            rec.next_occurrence_utc.as_deref(),
            Some(ts(utc("2026-06-02T08:30:00Z")).as_str())
        );

        // History cleanup removes all request/execution rows; the high-water
        // mark on the schedule row survives and still blocks a clock rollback.
        f.env
            .db
            .with_write_txn(|tx| {
                tx.execute(
                    "DELETE FROM attempts WHERE execution_id IN (SELECT id FROM executions)",
                    [],
                )?;
                tx.execute("DELETE FROM executions", [])?;
                tx.execute("DELETE FROM task_requests", [])?;
                Ok(())
            })
            .unwrap();
        assert_eq!(request_count(&f), 0);
        f.clock.set(utc("2026-06-01T08:30:00Z"));
        let after_cleanup =
            Scheduler::new(f.env.db.clone(), f.service.clone(), f.clock.clone());
        after_cleanup.start().unwrap();
        assert_eq!(after_cleanup.tick().unwrap().fired, 0);
        assert_eq!(request_count(&f), 0);
        assert_eq!(
            schedule_row(&f)["last_scheduled_at"].as_str(),
            Some(ts(utc("2026-06-01T09:00:00Z")).as_str())
        );
    }

    #[test]
    fn concurrent_ticks_commit_one_scheduled_request() {
        let f = fixture(
            "concurrent",
            utc("2026-06-01T08:59:59Z"),
            task_policy(0, 30),
            vec![],
        );
        f.scheduler
            .put_schedule(&f.reg, &daily(9, 0, "UTC"), true)
            .unwrap();
        f.clock.set(utc("2026-06-01T09:00:00Z"));
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let scheduler = f.scheduler.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                scheduler.tick().unwrap().fired
            }));
        }
        let fired: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
        assert_eq!(fired, 1, "exactly one concurrent tick may fire");
        assert_eq!(request_count(&f), 1);
        let row = schedule_row(&f);
        assert_eq!(
            row["last_scheduled_at"].as_str(),
            Some(ts(utc("2026-06-01T09:00:00Z")).as_str())
        );
        assert_eq!(
            row["next_occurrence_utc"].as_str(),
            Some(ts(utc("2026-06-02T09:00:00Z")).as_str())
        );
        let exec = execution_id_of_first_request(&f);
        wait_for_execution(&f.service, &exec, |s| s.status.is_terminal());
    }

    #[test]
    fn tick_drives_due_retries_only_when_due() {
        let f = fixture(
            "retry",
            utc("2026-06-30T23:59:00Z"),
            task_policy(1, 5),
            vec![
                ExecutorOutcome::Exited { exit_code: 1 },
                ExecutorOutcome::Exited { exit_code: 0 },
            ],
        );
        f.scheduler
            .put_schedule(&f.reg, &daily(0, 0, "UTC"), true)
            .unwrap();
        f.clock.set(utc("2026-07-01T00:00:00Z"));
        assert_eq!(f.scheduler.tick().unwrap().fired, 1);
        wait_for_requests(&f, 1);
        let exec = execution_id_of_first_request(&f);
        wait_for_execution(&f.service, &exec, |s| {
            s.status == crate::domain::types::ExecutionState::WaitingRetry
        });
        assert_eq!(f.executor.calls(), 1);
        // Not due yet: tick does not start the retry.
        let report = f.scheduler.tick().unwrap();
        assert_eq!(report.retries_started, 0);
        assert_eq!(f.executor.calls(), 1);
        // Advance to the retry instant; tick drives the due retry.
        f.clock.advance_secs(5);
        let report = f.scheduler.tick().unwrap();
        assert_eq!(report.retries_started, 1);
        assert_eq!(report.fired, 0, "the schedule must not fire again");
        let snapshot = wait_for_execution(&f.service, &exec, |s| s.status.is_terminal());
        assert_eq!(snapshot.status, crate::domain::types::ExecutionState::Succeeded);
        assert_eq!(f.executor.calls(), 2);
        assert_eq!(request_count(&f), 1);
    }

    #[test]
    fn scheduled_request_and_high_water_are_committed_atomically() {
        let f = fixture(
            "atomic",
            utc("2026-06-01T08:00:00Z"),
            task_policy(0, 30),
            vec![],
        );
        let rec = f
            .scheduler
            .put_schedule(&f.reg, &daily(9, 0, "UTC"), true)
            .unwrap();
        let scheduled = ts(utc("2026-06-01T09:00:00Z"));
        let next = ts(utc("2026-06-02T09:00:00Z"));
        let request = SubmitRequest::new(&f.reg, Principal::system(SCHEDULER_PRINCIPAL_ID))
            .with_trigger(TriggerType::Schedule)
            .with_scheduled_at(scheduled.clone());

        // A rejected watermark update (stale spec) must roll back the whole
        // admission: no request row and no watermark change.
        let bad_done = f
            .service
            .submit_scheduled(
                request.clone(),
                crate::application::task_service::ScheduleAcceptance {
                    schedule_id: rec.id.clone(),
                    expected_spec_json: "{}".to_string(),
                    scheduled_at: scheduled.clone(),
                    next_occurrence_utc: next.clone(),
                },
            )
            .unwrap_err();
        assert_eq!(bad_done.code, TaskErrorCode::Conflict);
        assert_eq!(request_count(&f), 0);
        assert_eq!(schedule_row(&f)["last_scheduled_at"], Value::Null);

        let receipt = f
            .service
            .submit_scheduled(
                request,
                crate::application::task_service::ScheduleAcceptance {
                    schedule_id: rec.id.clone(),
                    expected_spec_json: rec.spec_json.clone(),
                    scheduled_at: scheduled.clone(),
                    next_occurrence_utc: next.clone(),
                },
            )
            .unwrap();
        assert_eq!(
            receipt.outcome,
            crate::domain::request_state::RequestOutcome::Started
        );
        assert_eq!(request_count(&f), 1);
        let row = schedule_row(&f);
        assert_eq!(row["last_scheduled_at"].as_str(), Some(scheduled.as_str()));
        assert_eq!(row["next_occurrence_utc"].as_str(), Some(next.as_str()));
        let requests = f
            .env
            .db
            .read_json(
                "SELECT trigger_type, scheduled_at, principal_type, principal_id \
                 FROM task_requests WHERE id = ?1",
                &[&receipt.request_id],
            )
            .unwrap();
        assert_eq!(requests[0]["trigger_type"].as_str(), Some("schedule"));
        assert_eq!(requests[0]["scheduled_at"].as_str(), Some(scheduled.as_str()));
        assert_eq!(requests[0]["principal_type"].as_str(), Some("system"));
        assert_eq!(
            requests[0]["principal_id"].as_str(),
            Some(SCHEDULER_PRINCIPAL_ID)
        );
        let exec = receipt.execution_id.unwrap();
        wait_for_execution(&f.service, &exec, |s| s.status.is_terminal());
    }

    #[test]
    fn schedule_crud_validates_specs_and_keeps_high_water_on_edit() {
        let f = fixture(
            "crud",
            utc("2026-06-01T08:00:00Z"),
            task_policy(0, 30),
            vec![],
        );
        let invalid = ScheduleSpec::Interval {
            anchor_at: utc("2026-06-01T00:00:00Z"),
            period_secs: 59,
        };
        let err = f.scheduler.put_schedule(&f.reg, &invalid, true).unwrap_err();
        assert!(matches!(err, SchedulerError::InvalidSchedule(_)));

        let rec = f
            .scheduler
            .put_schedule(&f.reg, &daily(9, 0, "UTC"), true)
            .unwrap();
        assert_eq!(
            rec.next_occurrence_utc.as_deref(),
            Some(ts(utc("2026-06-01T09:00:00Z")).as_str())
        );
        f.clock.set(utc("2026-06-01T09:00:00Z"));
        assert_eq!(f.scheduler.tick().unwrap().fired, 1);
        wait_for_requests(&f, 1);
        let exec = execution_id_of_first_request(&f);
        wait_for_execution(&f.service, &exec, |s| s.status.is_terminal());

        // Editing to a later time today is allowed and preserves the mark.
        f.clock.set(utc("2026-06-01T09:00:30Z"));
        let edited = f
            .scheduler
            .put_schedule(&f.reg, &daily(10, 0, "UTC"), true)
            .unwrap();
        assert_eq!(edited.id, rec.id);
        assert_eq!(
            edited.last_scheduled_at.as_deref(),
            Some(ts(utc("2026-06-01T09:00:00Z")).as_str())
        );
        assert_eq!(
            edited.next_occurrence_utc.as_deref(),
            Some(ts(utc("2026-06-01T10:00:00Z")).as_str())
        );
        // Disabling clears the planned next occurrence without touching the
        // high-water mark.
        let disabled = f.scheduler.set_schedule_enabled(&f.reg, false).unwrap();
        assert!(!disabled.enabled);
        f.clock.set(utc("2026-06-01T10:00:00Z"));
        assert_eq!(f.scheduler.tick().unwrap().fired, 0);
        assert_eq!(request_count(&f), 1);
        let enabled = f.scheduler.set_schedule_enabled(&f.reg, true).unwrap();
        assert_eq!(
            enabled.next_occurrence_utc.as_deref(),
            Some(ts(utc("2026-06-02T10:00:00Z")).as_str())
        );
        assert!(f.scheduler.get_schedule(&f.reg).unwrap().is_some());
        assert!(f.scheduler.remove_schedule(&f.reg).unwrap());
        assert!(f.scheduler.get_schedule(&f.reg).unwrap().is_none());
        assert!(!f.scheduler.remove_schedule(&f.reg).unwrap());
    }

    #[test]
    fn weekly_and_cron_specs_use_domain_engine() {
        let f = fixture(
            "weekly",
            utc("2026-12-30T00:00:00Z"),
            task_policy(0, 30),
            vec![],
        );
        let weekly = ScheduleSpec::Weekly {
            local_time: NaiveTime::from_hms_opt(10, 0, 0).unwrap(),
            weekday: Weekday::Mon,
            time_zone: "UTC".into(),
        };
        let rec = f.scheduler.put_schedule(&f.reg, &weekly, true).unwrap();
        assert_eq!(
            rec.next_occurrence_utc.as_deref(),
            Some(ts(utc("2027-01-04T10:00:00Z")).as_str())
        );
        let cron = ScheduleSpec::Cron {
            expression: "*/15 9-17 * * MON-FRI".into(),
            time_zone: "UTC".into(),
        };
        let rec = f.scheduler.put_schedule(&f.reg, &cron, true).unwrap();
        assert_eq!(
            rec.next_occurrence_utc.as_deref(),
            Some(ts(utc("2026-12-30T09:00:00Z")).as_str())
        );
        f.clock.set(utc("2026-12-30T09:00:00Z"));
        assert_eq!(f.scheduler.tick().unwrap().fired, 1);
        wait_for_requests(&f, 1);
        let exec = execution_id_of_first_request(&f);
        wait_for_execution(&f.service, &exec, |s| s.status.is_terminal());
        assert_eq!(
            schedule_row(&f)["next_occurrence_utc"].as_str(),
            Some(ts(utc("2026-12-30T09:15:00Z")).as_str())
        );
    }
}
