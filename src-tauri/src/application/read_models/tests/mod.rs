use rusqlite::params;
use serde_json::{json, Value};
use std::sync::Arc;

use crate::application::read_models::ReadModels;
use crate::infrastructure::db::Database;

mod activity;
mod appearance;
mod detail;
mod navigation;
mod notifications;
mod search;

pub(super) fn models() -> ReadModels {
        ReadModels::new(Arc::new(Database::open_in_memory().unwrap()))
    }

pub(super) fn insert_activity(db: &Database, entity_type: &str, entity_id: &str, kind: &str, payload: Option<Value>) {
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO activities (entity_type, entity_id, kind, message, payload_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, '2026-01-01T00:00:00.000Z')",
                params![
                    entity_type,
                    entity_id,
                    kind,
                    format!("message-{kind}"),
                    payload.map(|p| p.to_string())
                ],
            )?;
            Ok(())
        })
        .unwrap();
    }

pub(super) fn insert_script(
        db: &Database,
        id: &str,
        kind: &str,
        manifest_id: &str,
        name: &str,
        manifest_json: Option<Value>,
        removed: bool,
    ) {
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO registered_scripts
                    (id, path, manifest_id, name, version, kind, manifest_json,
                     trusted, available, removed_at, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, '1.0.0', ?5, ?6, 1, 1, ?7,
                         '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')",
                params![
                    id,
                    format!("C:\\Scripts\\{id}"),
                    manifest_id,
                    name,
                    kind,
                    manifest_json.map(|value| value.to_string()),
                    if removed {
                        Some("2026-01-02T00:00:00.000Z")
                    } else {
                        None
                    },
                ],
            )?;
            Ok(())
        })
        .unwrap();
    }

pub(super) fn insert_activity_message(
        db: &Database,
        entity_type: &str,
        entity_id: &str,
        kind: &str,
        message: &str,
        payload: Option<Value>,
    ) -> i64 {
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO activities (entity_type, entity_id, kind, message, payload_json, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, '2026-01-01T00:00:00.000Z')",
                params![
                    entity_type,
                    entity_id,
                    kind,
                    message,
                    payload.map(|p| p.to_string())
                ],
            )?;
            Ok(tx.last_insert_rowid())
        })
        .unwrap()
    }

pub(super) fn insert_theme_plugin(
        db: &Database,
        id: &str,
        manifest_id: &str,
        themes: Value,
        enabled_themes: Value,
    ) {
        insert_plugin_row(
            db,
            id,
            manifest_id,
            "Theme Plugin",
            json!({ "themes": themes }),
            json!({
                "sidebarPages": {},
                "dashboardWidgets": {},
                "detailTabs": {},
                "detailActions": {},
                "themes": enabled_themes
            }),
            json!([]),
        );
    }

pub(super) fn insert_plugin_row(
        db: &Database,
        id: &str,
        manifest_id: &str,
        name: &str,
        contributions: Value,
        enabled_slots: Value,
        widget_order: Value,
    ) {
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO registered_scripts
                    (id, path, manifest_id, name, version, kind, manifest_json,
                     trusted, available, contributions_json, permissions_json,
                     enabled_slots_json, widget_order_json, authorized_targets_json,
                     created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, '1.0.0', 'plugin', NULL,
                         1, 1, ?5, '[\"actions\"]', ?6, ?7, '[]',
                         '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z')",
                params![
                    id,
                    format!("C:\\Plugins\\{id}"),
                    manifest_id,
                    name,
                    contributions.to_string(),
                    enabled_slots.to_string(),
                    widget_order.to_string(),
                ],
            )?;
            Ok(())
        })
        .unwrap();
    }
