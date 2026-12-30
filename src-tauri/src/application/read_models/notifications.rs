//! Notification centre read model and notification read-cursor write helpers.

use crate::infrastructure::db::now_rfc3339;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

use super::activity::{ActivityResolver, ActivitySeverity};
use super::shared::{opt_int, text_or, u32_from, upsert_setting_tx};
use super::{ReadModelError, ReadModels};

pub const DEFAULT_NOTIFICATION_PAGE_LIMIT: u32 = 50;
pub const MAX_NOTIFICATION_PAGE_LIMIT: u32 = 200;

/// Internal `settings` key holding the high-water mark (activity id) up to
/// which desktop notifications have been marked read. This is an internal
/// cursor: configuration export MUST exclude it (doc/02 §16).
pub const NOTIFICATION_READ_CURSOR_KEY: &str = "notification_read_through_id";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct NotificationReadState {
    pub revision: i64,
    pub read_through_id: i64,
    pub unread_notification_count: u32,
    pub latest_notification_id: Option<i64>,
}

// ---------------------------------------------------------------------------
// Notification centre / global search
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default, specta::Type)]
#[serde(rename_all = "camelCase", default)]
pub struct NotificationQuery {
    /// Cursor: only notification activities with `id < beforeId` are returned.
    pub before_id: Option<i64>,
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct NotificationItem {
    pub id: i64,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub level: ActivitySeverity,
    pub created_at: String,
    pub read: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct NotificationPage {
    pub revision: i64,
    pub items: Vec<NotificationItem>,
    pub next_cursor: Option<i64>,
    pub unread_count: u32,
    pub latest_notification_id: Option<i64>,
}

impl ReadModels {
    pub fn notification_page(
        &self,
        query: &NotificationQuery,
    ) -> Result<NotificationPage, ReadModelError> {
        if let Some(before) = query.before_id {
            if before < 0 {
                return Err(ReadModelError::validation(
                    "beforeId must be a non-negative activity id",
                ));
            }
        }
        let limit = query
            .limit
            .unwrap_or(DEFAULT_NOTIFICATION_PAGE_LIMIT)
            .clamp(1, MAX_NOTIFICATION_PAGE_LIMIT) as usize;
        let cursor = query.before_id;
        let fetch = (limit + 1) as i64;
        let rows = self.db.read_json(
            "SELECT id, entity_type, entity_id, kind, message, payload_json, created_at
             FROM activities
             WHERE entity_type IN ('notify', 'notification')
               AND (?1 IS NULL OR id < ?1)
             ORDER BY id DESC
             LIMIT ?2",
            &[&cursor, &fetch],
        )?;
        let truncated = rows.len() > limit;
        let read_cursor = self.notification_read_cursor()?;
        let mut read_ids: HashSet<i64> = HashSet::new();
        for row in self.db.read_json("SELECT activity_id FROM notification_reads", &[])? {
            if let Some(id) = opt_int(&row, "activity_id") {
                read_ids.insert(id);
            }
        }
        let mut resolver = ActivityResolver::new(&self.db)?;
        let mut items = Vec::with_capacity(rows.len().min(limit));
        for row in rows.iter().take(limit) {
            let id = opt_int(row, "id").unwrap_or(0);
            let item = resolver.map_row(row)?;
            let payload = item.payload.as_ref();
            let title = payload
                .and_then(|p| p.get("title"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if item.message.trim().is_empty() {
                        item.kind.clone()
                    } else {
                        item.message.clone()
                    }
                });
            let body = payload
                .and_then(|p| p.get("message"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string);
            items.push(NotificationItem {
                id,
                title,
                body,
                level: item.severity,
                created_at: item.created_at,
                read: id <= read_cursor || read_ids.contains(&id),
                target_path: item.navigate_to,
            });
        }
        let next_cursor = if truncated {
            items.last().map(|item| item.id)
        } else {
            None
        };
        let (unread, latest) = self.notification_stats()?;
        let revision = self.db.current_revision()?;
        Ok(NotificationPage {
            revision,
            items,
            next_cursor,
            unread_count: u32_from(unread),
            latest_notification_id: latest,
        })
    }

    // -- Notification read cursor -------------------------------------------

    pub fn mark_notifications_read(
        &self,
        through_activity_id: Option<i64>,
    ) -> Result<NotificationReadState, ReadModelError> {
        if let Some(id) = through_activity_id {
            if id < 0 {
                return Err(ReadModelError::validation(
                    "throughActivityId must be a non-negative activity id",
                ));
            }
        }
        let current = self.notification_read_cursor()?;
        let (_, latest_before) = self.notification_stats()?;
        let latest_cap = latest_before.unwrap_or(0);
        let requested = through_activity_id.unwrap_or(latest_cap).min(latest_cap);
        let next = current.max(requested);
        if next > current {
            self.db.with_write_txn(|tx| {
                upsert_setting_tx(tx, NOTIFICATION_READ_CURSOR_KEY, &next.to_string())?;
                Ok(())
            })?;
        }
        self.notification_read_state()
    }

    /// Marks individual notification activities read. Only rows whose activity
    /// is a notification (`notify` / `notification`) may be marked; any invalid
    /// id rejects the whole batch without writing. Already-read ids are a
    /// no-op that does not bump the revision.
    pub fn mark_notification_ids_read(
        &self,
        ids: &[i64],
    ) -> Result<NotificationReadState, ReadModelError> {
        let mut requested: Vec<i64> = Vec::with_capacity(ids.len());
        for &id in ids {
            if id <= 0 {
                return Err(ReadModelError::validation(
                    "notification ids must be positive activity ids",
                ));
            }
            requested.push(id);
        }
        requested.sort_unstable();
        requested.dedup();
        if requested.is_empty() {
            return self.notification_read_state();
        }

        let placeholders = vec!["?"; requested.len()].join(",");
        let params: Vec<&dyn rusqlite::ToSql> = requested
            .iter()
            .map(|id| id as &dyn rusqlite::ToSql)
            .collect();
        let lookup_sql =
            format!("SELECT id, entity_type FROM activities WHERE id IN ({placeholders})");
        let rows = self.db.read_json(&lookup_sql, &params)?;
        let mut found: HashMap<i64, String> = HashMap::new();
        for row in &rows {
            if let Some(id) = opt_int(row, "id") {
                found.insert(id, text_or(row, "entity_type"));
            }
        }
        for &id in &requested {
            match found.get(&id) {
                None => {
                    return Err(ReadModelError::not_found(format!(
                        "notification activity {id} was not found"
                    )))
                }
                Some(entity_type)
                    if entity_type == "notify" || entity_type == "notification" => {}
                Some(_) => {
                    return Err(ReadModelError::validation(format!(
                        "activity {id} is not a notification"
                    )))
                }
            }
        }

        let cursor = self.notification_read_cursor()?;
        let read_ids_sql =
            format!("SELECT activity_id FROM notification_reads WHERE activity_id IN ({placeholders})");
        let already_read: HashSet<i64> = self
            .db
            .read_json(&read_ids_sql, &params)?
            .iter()
            .filter_map(|row| opt_int(row, "activity_id"))
            .collect();
        let to_insert: Vec<i64> = requested
            .into_iter()
            .filter(|id| *id > cursor && !already_read.contains(id))
            .collect();
        if !to_insert.is_empty() {
            let read_at = now_rfc3339();
            self.db.with_write_txn(|tx| {
                for id in &to_insert {
                    tx.execute(
                        "INSERT OR IGNORE INTO notification_reads (activity_id, read_at)
                         VALUES (?1, ?2)",
                        params![id, &read_at],
                    )?;
                }
                Ok(())
            })?;
        }
        self.notification_read_state()
    }

    fn notification_read_state(&self) -> Result<NotificationReadState, ReadModelError> {
        let cursor = self.notification_read_cursor()?;
        let revision = self.db.current_revision()?;
        let (unread, latest) = self.notification_stats()?;
        Ok(NotificationReadState {
            revision,
            read_through_id: cursor,
            unread_notification_count: u32_from(unread),
            latest_notification_id: latest,
        })
    }

    pub(super) fn read_setting(&self, key: &str) -> Result<Option<Value>, ReadModelError> {
        let rows = self.db.read_json(
            "SELECT value_json FROM settings WHERE key = ?1",
            &[&key],
        )?;
        let Some(raw) = rows
            .first()
            .and_then(|row| row.get("value_json"))
            .and_then(Value::as_str)
        else {
            return Ok(None);
        };
        serde_json::from_str::<Value>(raw)
            .map(Some)
            .map_err(|error| ReadModelError::storage(format!("settings.{key} is not valid JSON: {error}")))
    }

    fn notification_read_cursor(&self) -> Result<i64, ReadModelError> {
        Ok(self
            .read_setting(NOTIFICATION_READ_CURSOR_KEY)?
            .and_then(|value| value.as_i64())
            .unwrap_or(0)
            .max(0))
    }

    pub(super) fn notification_stats(&self) -> Result<(i64, Option<i64>), ReadModelError> {
        let cursor = self.notification_read_cursor()?;
        let unread_rows = self.db.read_json(
            "SELECT COUNT(*) AS n FROM activities a
             WHERE a.entity_type IN ('notify', 'notification')
               AND a.id > ?1
               AND NOT EXISTS (
                   SELECT 1 FROM notification_reads r WHERE r.activity_id = a.id
               )",
            &[&cursor],
        )?;
        let unread = unread_rows
            .first()
            .and_then(|row| opt_int(row, "n"))
            .unwrap_or(0)
            .max(0);
        let latest_rows = self.db.read_json(
            "SELECT MAX(id) AS latest FROM activities
             WHERE entity_type IN ('notify', 'notification')",
            &[],
        )?;
        let latest = latest_rows.first().and_then(|row| opt_int(row, "latest"));
        Ok((unread, latest))
    }
}
