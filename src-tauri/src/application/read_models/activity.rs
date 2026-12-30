//! Activity timeline and archived registration detail read models.

use crate::infrastructure::db::{Database, ReadRow};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

use super::shared::{opt_int, opt_text, text_or, u32_from};
use super::{ReadModelError, ReadModels};

pub const DEFAULT_ACTIVITY_PAGE_LIMIT: u32 = 50;
pub const MAX_ACTIVITY_PAGE_LIMIT: u32 = 200;

// ---------------------------------------------------------------------------
// Activity
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum ActivityCategory {
    Task,
    Service,
    Plugin,
    Gateway,
    Notify,
    Protocol,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum ActivitySeverity {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ActivityItem {
    pub id: i64,
    pub category: ActivityCategory,
    pub severity: ActivitySeverity,
    pub entity_type: String,
    pub entity_id: String,
    pub registration_id: Option<String>,
    pub kind: String,
    pub message: String,
    pub created_at: String,
    pub navigate_to: Option<String>,
    pub payload: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, specta::Type)]
#[serde(rename_all = "camelCase", default)]
pub struct ActivityQuery {
    pub category: Option<ActivityCategory>,
    pub severity: Option<ActivitySeverity>,
    /// Inclusive lower bound on `createdAt` (RFC 3339 UTC string).
    pub from: Option<String>,
    /// Inclusive upper bound on `createdAt` (RFC 3339 UTC string).
    pub to: Option<String>,
    /// Cursor: only activities with `id < beforeId` are returned.
    pub before_id: Option<i64>,
    pub limit: Option<u32>,
    #[serde(default)]
    pub include_removed: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ActivityPage {
    pub revision: i64,
    pub items: Vec<ActivityItem>,
    pub next_cursor: Option<i64>,
    pub unread_notifications: u32,
    pub latest_notification_id: Option<i64>,
}

/// Read-only archived registration snapshot (`registered_scripts` row with
/// `removed_at IS NOT NULL`) plus one page of its related activities. Display
/// metadata comes from the archived row itself and its stored manifest
/// (`icon` / `description`); no speculative values are produced.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ArchivedRegistrationDetail {
    pub revision: i64,
    pub registration_id: String,
    pub name: String,
    pub kind: String,
    pub manifest_id: String,
    pub version: Option<String>,
    pub path: String,
    pub removed_at: String,
    pub icon: Option<String>,
    pub description: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub activities: Vec<ActivityItem>,
    pub next_cursor: Option<i64>,
}

impl ReadModels {
    // -- Activity -----------------------------------------------------------

    pub fn activity_page(&self, query: &ActivityQuery) -> Result<ActivityPage, ReadModelError> {
        let limit = query
            .limit
            .unwrap_or(DEFAULT_ACTIVITY_PAGE_LIMIT)
            .clamp(1, MAX_ACTIVITY_PAGE_LIMIT) as usize;
        let mut resolver = ActivityResolver::new(&self.db)?;
        let mut items: Vec<ActivityItem> = Vec::new();
        let mut next_cursor: Option<i64> = None;
        let mut cursor = query.before_id;
        let chunk: i64 = 200;
        let sql = "SELECT id, entity_type, entity_id, kind, message, payload_json, created_at
                   FROM activities
                   WHERE (?1 IS NULL OR id < ?1)
                     AND (?2 IS NULL OR created_at >= ?2)
                     AND (?3 IS NULL OR created_at <= ?3)
                   ORDER BY id DESC
                   LIMIT ?4";
        'outer: loop {
            let params_vec: Vec<&dyn rusqlite::ToSql> =
                vec![&cursor, &query.from, &query.to, &chunk];
            let rows = self.db.read_json(sql, &params_vec)?;
            if rows.is_empty() {
                break;
            }
            let fetched = rows.len();
            let mut last_id = None;
            for row in &rows {
                let id = opt_int(row, "id").unwrap_or(0);
                last_id = Some(id);
                let item = resolver.map_row(row)?;
                if let Some(category) = query.category {
                    if item.category != category {
                        continue;
                    }
                }
                if let Some(severity) = query.severity {
                    if item.severity != severity {
                        continue;
                    }
                }
                if !query.include_removed && resolver.is_removed(&item.registration_id) {
                    continue;
                }
                if items.len() == limit {
                    // One more matching row exists beyond the page.
                    next_cursor = items.last().map(|item| item.id);
                    break 'outer;
                }
                items.push(item);
            }
            cursor = last_id;
            if fetched < chunk as usize || cursor.is_none() {
                break;
            }
        }
        let (unread, latest) = self.notification_stats()?;
        let revision = self.db.current_revision()?;
        Ok(ActivityPage {
            revision,
            items,
            next_cursor,
            unread_notifications: u32_from(unread),
            latest_notification_id: latest,
        })
    }

    // -- Archived registration snapshot -------------------------------------

    /// Single indexed read of an archived (`removed_at IS NOT NULL`)
    /// registration snapshot plus its related activities ordered newest first.
    /// Live or missing registrations are reported as `not_found`.
    pub fn archived_registration_detail(
        &self,
        registration_id: &str,
        activity_cursor: Option<i64>,
        activity_limit: Option<u32>,
    ) -> Result<ArchivedRegistrationDetail, ReadModelError> {
        if let Some(cursor) = activity_cursor {
            if cursor < 0 {
                return Err(ReadModelError::validation(
                    "activityCursor must be a non-negative activity id",
                ));
            }
        }
        let snapshot_rows = self.db.read_json(
            "SELECT id, path, manifest_id, name, version, kind, manifest_json,
                    removed_at, created_at, updated_at
             FROM registered_scripts
             WHERE id = ?1 AND removed_at IS NOT NULL",
            &[&registration_id],
        )?;
        let Some(reg) = snapshot_rows.first() else {
            return Err(ReadModelError::not_found(format!(
                "archived registration `{registration_id}` was not found"
            )));
        };
        let manifest = opt_text(reg, "manifest_json")
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
        let manifest_text = |key: &str| {
            manifest
                .as_ref()
                .and_then(|value| value.get(key))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        };
        let icon = manifest_text("icon");
        let description = manifest_text("description");

        let limit = activity_limit
            .unwrap_or(DEFAULT_ACTIVITY_PAGE_LIMIT)
            .clamp(1, MAX_ACTIVITY_PAGE_LIMIT) as usize;
        let fetch = (limit + 1) as i64;
        let activity_rows = self.db.read_json(
            "SELECT id, entity_type, entity_id, kind, message, payload_json, created_at
             FROM activities
             WHERE (?2 IS NULL OR id < ?2)
               AND (
                   entity_id = ?1
                   OR (entity_type = 'service' AND entity_id IN (
                       SELECT id FROM service_definitions WHERE registration_id = ?1))
                   OR (entity_type = 'request' AND entity_id IN (
                       SELECT id FROM task_requests WHERE registration_id = ?1))
                   OR (entity_type = 'execution' AND entity_id IN (
                       SELECT e.id FROM executions e
                       JOIN task_definitions t ON t.id = e.task_id
                       WHERE t.registration_id = ?1))
                   OR (entity_type = 'attempt' AND entity_id IN (
                       SELECT a.id FROM attempts a
                       JOIN executions e ON e.id = a.execution_id
                       JOIN task_definitions t ON t.id = e.task_id
                       WHERE t.registration_id = ?1))
                   OR (entity_type IN ('notify', 'notification')
                       AND (CASE WHEN json_valid(payload_json)
                                 THEN json_extract(payload_json, '$.entityId') END) = ?1)
                   OR (entity_type IN ('notify', 'notification')
                       AND (CASE WHEN json_valid(payload_json)
                                 THEN json_extract(payload_json, '$.entityId') END) IN (
                           SELECT id FROM service_definitions WHERE registration_id = ?1))
               )
             ORDER BY id DESC
             LIMIT ?3",
            &[&registration_id, &activity_cursor, &fetch],
        )?;
        let truncated = activity_rows.len() > limit;
        let mut resolver = ActivityResolver::new(&self.db)?;
        let mut activities = Vec::with_capacity(activity_rows.len().min(limit));
        for row in activity_rows.iter().take(limit) {
            activities.push(resolver.map_row(row)?);
        }
        let next_cursor = if truncated {
            activities.last().map(|item| item.id)
        } else {
            None
        };
        let revision = self.db.current_revision()?;
        Ok(ArchivedRegistrationDetail {
            revision,
            registration_id: text_or(reg, "id"),
            name: text_or(reg, "name"),
            kind: text_or(reg, "kind"),
            manifest_id: text_or(reg, "manifest_id"),
            version: opt_text(reg, "version"),
            path: text_or(reg, "path"),
            removed_at: text_or(reg, "removed_at"),
            icon,
            description,
            created_at: text_or(reg, "created_at"),
            updated_at: text_or(reg, "updated_at"),
            activities,
            next_cursor,
        })
    }

    pub(super) fn recent_activities(
        &self,
        limit: usize,
        include_removed: bool,
    ) -> Result<Vec<ActivityItem>, ReadModelError> {
        let page = self.activity_page(&ActivityQuery {
            limit: Some(limit as u32),
            include_removed,
            ..ActivityQuery::default()
        })?;
        Ok(page.items)
    }
}

// ---------------------------------------------------------------------------
// Activity mapping
// ---------------------------------------------------------------------------

pub(super) struct ActivityResolver<'a> {
    db: &'a Database,
    /// registration id -> (kind, removed)
    scripts: HashMap<String, (String, bool)>,
    /// task definition id -> registration id
    tasks: HashMap<String, String>,
    /// service definition id -> registration id
    services: HashMap<String, String>,
    /// request id -> registration id
    requests: HashMap<String, String>,
    /// execution id -> (registration id, request id)
    executions: HashMap<String, (String, String)>,
    /// attempt id -> (registration id, request id)
    attempts: HashMap<String, (String, String)>,
}

impl<'a> ActivityResolver<'a> {
    pub(super) fn new(db: &'a Database) -> Result<Self, ReadModelError> {
        let mut scripts = HashMap::new();
        for row in db.read_json(
            "SELECT id, kind, removed_at FROM registered_scripts",
            &[],
        )? {
            let id = text_or(&row, "id");
            scripts.insert(
                id,
                (text_or(&row, "kind"), opt_text(&row, "removed_at").is_some()),
            );
        }
        let mut tasks = HashMap::new();
        for row in db.read_json("SELECT id, registration_id FROM task_definitions", &[])? {
            tasks.insert(text_or(&row, "id"), text_or(&row, "registration_id"));
        }
        let mut services = HashMap::new();
        for row in db.read_json("SELECT id, registration_id FROM service_definitions", &[])? {
            services.insert(text_or(&row, "id"), text_or(&row, "registration_id"));
        }
        Ok(Self {
            db,
            scripts,
            tasks,
            services,
            requests: HashMap::new(),
            executions: HashMap::new(),
            attempts: HashMap::new(),
        })
    }

    fn is_removed(&self, registration_id: &Option<String>) -> bool {
        registration_id
            .as_ref()
            .and_then(|id| self.scripts.get(id))
            .is_some_and(|(_, removed)| *removed)
    }

    /// Route for a registration: live detail route, or the read-only history
    /// route once the registration has been removed (doc/04 §4.1/§4.5).
    fn route(&self, registration_id: &str) -> Option<String> {
        let (kind, removed) = self.scripts.get(registration_id)?;
        if *removed {
            return Some(format!("/history/removed/{registration_id}"));
        }
        match kind.as_str() {
            "task" => Some(format!("/tasks/{registration_id}")),
            "service" => Some(format!("/services/{registration_id}")),
            "plugin" => Some(format!("/plugins/{registration_id}")),
            _ => None,
        }
    }

    fn registration_of_request(
        &mut self,
        request_id: &str,
    ) -> Result<Option<String>, ReadModelError> {
        if let Some(reg) = self.requests.get(request_id) {
            return Ok(Some(reg.clone()));
        }
        let rows = self.db.read_json(
            "SELECT registration_id FROM task_requests WHERE id = ?1",
            &[&request_id],
        )?;
        let reg = rows.first().and_then(|row| opt_text(row, "registration_id"));
        if let Some(reg) = &reg {
            self.requests.insert(request_id.to_string(), reg.clone());
        }
        Ok(reg)
    }

    fn registration_of_execution(
        &mut self,
        execution_id: &str,
    ) -> Result<Option<String>, ReadModelError> {
        if let Some((reg, _)) = self.executions.get(execution_id) {
            return Ok(Some(reg.clone()));
        }
        let rows = self.db.read_json(
            "SELECT t.registration_id AS registration_id, e.request_id AS request_id
             FROM executions e JOIN task_definitions t ON t.id = e.task_id
             WHERE e.id = ?1",
            &[&execution_id],
        )?;
        let found = rows.first().map(|row| {
            (
                text_or(row, "registration_id"),
                text_or(row, "request_id"),
            )
        });
        if let Some((reg, request_id)) = &found {
            self.executions
                .insert(execution_id.to_string(), (reg.clone(), request_id.clone()));
        }
        Ok(found.map(|(reg, _)| reg))
    }

    fn registration_of_attempt(
        &mut self,
        attempt_id: &str,
    ) -> Result<Option<String>, ReadModelError> {
        if let Some((reg, _)) = self.attempts.get(attempt_id) {
            return Ok(Some(reg.clone()));
        }
        let rows = self.db.read_json(
            "SELECT t.registration_id AS registration_id, e.request_id AS request_id
             FROM attempts a
             JOIN executions e ON e.id = a.execution_id
             JOIN task_definitions t ON t.id = e.task_id
             WHERE a.id = ?1",
            &[&attempt_id],
        )?;
        let found = rows.first().map(|row| {
            (
                text_or(row, "registration_id"),
                text_or(row, "request_id"),
            )
        });
        if let Some((reg, request_id)) = &found {
            self.attempts
                .insert(attempt_id.to_string(), (reg.clone(), request_id.clone()));
        }
        Ok(found.map(|(reg, _)| reg))
    }

    fn resolve_notification(&mut self, payload: Option<&Value>) -> (Option<String>, Option<String>) {
        let entity_type = payload
            .and_then(|p| p.get("entityType"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let entity_id = payload
            .and_then(|p| p.get("entityId"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let (registration_id, route) = match entity_type {
            "task" => {
                // `NotificationActivation::task` stores the registration id.
                let route = self.route(entity_id);
                let reg = route.as_ref().map(|_| entity_id.to_string());
                (reg, route)
            }
            "service" => {
                // Host-generated service notifications carry the service
                // definition id; accept a registration id too.
                let reg = self
                    .services
                    .get(entity_id)
                    .cloned()
                    .or_else(|| {
                        self.scripts
                            .get(entity_id)
                            .filter(|(kind, _)| kind == "service")
                            .map(|_| entity_id.to_string())
                    });
                let route = reg.as_deref().and_then(|id| self.route(id));
                (reg, route)
            }
            "gateway" => (None, Some("/gateway".to_string())),
            "activity" | "system" => (None, Some("/activity".to_string())),
            _ => (None, None),
        };
        // Payloads written by the notification dispatcher record the host
        // activation route; use it when entity resolution found no route.
        let route = route.or_else(|| {
            payload
                .and_then(|p| p.get("route"))
                .and_then(Value::as_str)
                .filter(|route| route.starts_with('/'))
                .map(str::to_string)
        });
        (registration_id, route)
    }

    pub(super) fn map_row(&mut self, row: &ReadRow) -> Result<ActivityItem, ReadModelError> {
        let id = opt_int(row, "id").unwrap_or(0);
        let entity_type = text_or(row, "entity_type");
        let entity_id = text_or(row, "entity_id");
        let kind = text_or(row, "kind");
        let message = text_or(row, "message");
        let created_at = text_or(row, "created_at");
        let payload = opt_text(row, "payload_json").and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
        let category = activity_category(&entity_type);

        let (registration_id, navigate_to) = match entity_type.as_str() {
            "request" => {
                let reg = self.registration_of_request(&entity_id)?;
                let nav = reg.as_deref().and_then(|id| self.route(id));
                (reg, nav)
            }
            "execution" => {
                let reg = self.registration_of_execution(&entity_id)?;
                let nav = reg.as_deref().and_then(|id| self.route(id));
                (reg, nav)
            }
            "attempt" => {
                let reg = self.registration_of_attempt(&entity_id)?;
                let nav = reg.as_deref().and_then(|id| self.route(id));
                (reg, nav)
            }
            "service" => {
                // Service Activity rows normally carry the service definition
                // id; registration lifecycle rows (`registration_created`,
                // `registration_updated`, ...) carry the registration id.
                let reg = self
                    .services
                    .get(&entity_id)
                    .cloned()
                    .or_else(|| {
                        self.scripts
                            .get(&entity_id)
                            .filter(|(kind, _)| kind == "service")
                            .map(|_| entity_id.clone())
                    });
                let nav = reg.as_deref().and_then(|id| self.route(id));
                (reg, nav)
            }
            "task" => {
                // Registration lifecycle rows use the registration id; other
                // task rows may reference the task definition id.
                let reg = self
                    .scripts
                    .get(&entity_id)
                    .filter(|(kind, _)| kind == "task")
                    .map(|_| entity_id.clone())
                    .or_else(|| self.tasks.get(&entity_id).cloned());
                let nav = reg.as_deref().and_then(|id| self.route(id));
                (reg, nav)
            }
            "plugin" => {
                if self.scripts.contains_key(&entity_id) {
                    (Some(entity_id.clone()), self.route(&entity_id))
                } else {
                    (None, None)
                }
            }
            "gateway" => (None, Some("/gateway".to_string())),
            "protocol" => (None, None),
            "notify" | "notification" => self.resolve_notification(payload.as_ref()),
            _ => (None, Some("/activity".to_string())),
        };

        let severity = activity_severity(&entity_type, &kind, payload.as_ref());
        Ok(ActivityItem {
            id,
            category,
            severity,
            entity_type,
            entity_id,
            registration_id,
            kind,
            message,
            created_at,
            navigate_to,
            payload,
        })
    }
}

fn activity_category(entity_type: &str) -> ActivityCategory {
    match entity_type {
        "request" | "execution" | "attempt" | "task" => ActivityCategory::Task,
        "service" => ActivityCategory::Service,
        "plugin" => ActivityCategory::Plugin,
        "gateway" => ActivityCategory::Gateway,
        "notify" | "notification" => ActivityCategory::Notify,
        "protocol" => ActivityCategory::Protocol,
        _ => ActivityCategory::System,
    }
}

fn activity_severity(
    entity_type: &str,
    kind: &str,
    payload: Option<&Value>,
) -> ActivitySeverity {
    if matches!(entity_type, "notify" | "notification") {
        return match payload
            .and_then(|p| p.get("level"))
            .and_then(Value::as_str)
        {
            Some("error") => ActivitySeverity::Error,
            Some("warning") => ActivitySeverity::Warning,
            _ => ActivitySeverity::Info,
        };
    }
    let lower = kind.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|needle| lower.contains(needle));
    if has(&[
        "failed",
        "failure",
        "exhausted",
        "error",
        "crashed",
        "timed_out",
        "timeout",
        "interrupted",
        "degraded",
    ]) {
        ActivitySeverity::Error
    } else if has(&[
        "retry", "waiting", "restart", "cancel", "skip", "replaced", "stopping", "queue",
        "warning",
    ]) {
        ActivitySeverity::Warning
    } else {
        ActivitySeverity::Info
    }
}
