use super::slots::initial_authorized_targets;
use super::*;
use crate::infrastructure::db::{Database, DbError, ReadRow};
use crate::protocol::event_parser::ScriptKind;
use crate::protocol::manifest_loader::{parse_manifest_bytes, Manifest};
use rusqlite::{params, Connection, OptionalExtension};

// ---------------------------------------------------------------------------
// Row loading / persisted state
// ---------------------------------------------------------------------------

const ROW_COLUMNS: &str = "id, path, manifest_id, name, version, kind, manifest_json, trusted,
    available, package_generation, package_fingerprint, negotiation_summary,
    authorization_revision, kv_version, contributions_json, permissions_json,
    enabled_slots_json, widget_order_json, authorized_targets_json,
    allowed_media_roots_json, dev_ui_url, action_concurrency_limit, removed_at, updated_at";

#[derive(Debug, Clone)]
pub(super) struct PluginRow {
    pub(super) id: String,
    pub(super) path: String,
    pub(super) manifest_id: String,
    pub(super) name: String,
    pub(super) version: Option<String>,
    pub(super) kind: String,
    pub(super) manifest_json: Option<String>,
    pub(super) trusted: bool,
    pub(super) available: bool,
    pub(super) package_generation: i64,
    pub(super) package_fingerprint: Option<String>,
    pub(super) negotiation_summary: Option<String>,
    pub(super) authorization_revision: i64,
    pub(super) kv_version: i64,
    pub(super) contributions_json: Option<String>,
    pub(super) permissions_json: Option<String>,
    pub(super) enabled_slots_json: Option<String>,
    pub(super) widget_order_json: Option<String>,
    pub(super) authorized_targets_json: Option<String>,
    pub(super) allowed_media_roots_json: Option<String>,
    pub(super) dev_ui_url: Option<String>,
    pub(super) action_concurrency_limit: Option<i64>,
    pub(super) removed_at: Option<String>,
    pub(super) updated_at: String,
}

pub(super) fn row_text(row: &ReadRow, key: &str) -> String {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

pub(super) fn row_opt_text(row: &ReadRow, key: &str) -> Option<String> {
    row.get(key).and_then(Value::as_str).map(str::to_string)
}

pub(super) fn row_i64(row: &ReadRow, key: &str) -> i64 {
    row.get(key).and_then(Value::as_i64).unwrap_or(0)
}

pub(super) fn row_opt_i64(row: &ReadRow, key: &str) -> Option<i64> {
    row.get(key).and_then(Value::as_i64)
}

pub(super) fn row_flag(row: &ReadRow, key: &str) -> bool {
    row_i64(row, key) != 0
}

impl PluginRow {
    pub(super) fn from_read_row(row: &ReadRow) -> Self {
        Self {
            id: row_text(row, "id"),
            path: row_text(row, "path"),
            manifest_id: row_text(row, "manifest_id"),
            name: row_text(row, "name"),
            version: row_opt_text(row, "version"),
            kind: row_text(row, "kind"),
            manifest_json: row_opt_text(row, "manifest_json"),
            trusted: row_flag(row, "trusted"),
            available: row_flag(row, "available"),
            package_generation: row_i64(row, "package_generation"),
            package_fingerprint: row_opt_text(row, "package_fingerprint"),
            negotiation_summary: row_opt_text(row, "negotiation_summary"),
            authorization_revision: row_i64(row, "authorization_revision"),
            kv_version: row_i64(row, "kv_version"),
            contributions_json: row_opt_text(row, "contributions_json"),
            permissions_json: row_opt_text(row, "permissions_json"),
            enabled_slots_json: row_opt_text(row, "enabled_slots_json"),
            widget_order_json: row_opt_text(row, "widget_order_json"),
            authorized_targets_json: row_opt_text(row, "authorized_targets_json"),
            allowed_media_roots_json: row_opt_text(row, "allowed_media_roots_json"),
            dev_ui_url: row_opt_text(row, "dev_ui_url"),
            action_concurrency_limit: row_opt_i64(row, "action_concurrency_limit"),
            removed_at: row_opt_text(row, "removed_at"),
            updated_at: row_text(row, "updated_at"),
        }
    }

    pub(super) fn from_sql_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            path: row.get(1)?,
            manifest_id: row.get(2)?,
            name: row.get(3)?,
            version: row.get(4)?,
            kind: row.get(5)?,
            manifest_json: row.get(6)?,
            trusted: row.get::<_, i64>(7)? != 0,
            available: row.get::<_, i64>(8)? != 0,
            package_generation: row.get(9)?,
            package_fingerprint: row.get(10)?,
            negotiation_summary: row.get(11)?,
            authorization_revision: row.get(12)?,
            kv_version: row.get(13)?,
            contributions_json: row.get(14)?,
            permissions_json: row.get(15)?,
            enabled_slots_json: row.get(16)?,
            widget_order_json: row.get(17)?,
            authorized_targets_json: row.get(18)?,
            allowed_media_roots_json: row.get(19)?,
            dev_ui_url: row.get(20)?,
            action_concurrency_limit: row.get(21)?,
            removed_at: row.get(22)?,
            updated_at: row.get(23)?,
        })
    }

    pub(super) fn kind_enum(&self) -> Result<ScriptKind, PluginError> {
        match self.kind.as_str() {
            "task" => Ok(ScriptKind::Task),
            "service" => Ok(ScriptKind::Service),
            "plugin" => Ok(ScriptKind::Plugin),
            other => Err(PluginError::new(
                PluginErrorCode::InvalidManifest,
                format!("unknown registration kind `{other}`"),
            )),
        }
    }

    pub(super) fn manifest(&self) -> Result<Manifest, PluginError> {
        let raw = self.manifest_json.as_deref().ok_or_else(|| {
            PluginError::new(
                PluginErrorCode::InvalidManifest,
                "registration has no manifest snapshot",
            )
        })?;
        parse_manifest_bytes(raw.as_bytes())
            .map_err(|error| PluginError::new(PluginErrorCode::InvalidManifest, error.message))
    }

    pub(super) fn contributions(&self, manifest: &Manifest) -> ContributionsView {
        self.contributions_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<ContributionsView>(raw).ok())
            .unwrap_or_else(|| ContributionsView::from_manifest(manifest))
    }

    pub(super) fn permissions(&self, manifest: &Manifest) -> Vec<String> {
        self.permissions_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .unwrap_or_else(|| manifest.permissions.clone())
    }

    pub(super) fn enabled_slots(&self, manifest: &Manifest) -> EnabledSlots {
        let contributions = self.contributions(manifest);
        self.enabled_slots_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<EnabledSlots>(raw).ok())
            .unwrap_or_else(|| EnabledSlots::initial(&contributions))
    }

    pub(super) fn widget_order(&self, manifest: &Manifest) -> Vec<String> {
        let contributions = self.contributions(manifest);
        let declared: Vec<String> = contributions
            .dashboard_widgets
            .iter()
            .map(|slot| slot.id.clone())
            .collect();
        let mut order = self
            .widget_order_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .unwrap_or_default();
        order.retain(|id| declared.contains(id));
        for id in declared {
            if !order.contains(&id) {
                order.push(id);
            }
        }
        order
    }

    pub(super) fn authorized_targets(&self, manifest: &Manifest) -> Vec<AuthorizedTarget> {
        let contributions = self.contributions(manifest);
        self.authorized_targets_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Vec<AuthorizedTarget>>(raw).ok())
            .unwrap_or_else(|| initial_authorized_targets(&contributions))
    }

    pub(super) fn allowed_media_roots(&self) -> Vec<String> {
        self.allowed_media_roots_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
            .unwrap_or_default()
    }

    pub(super) fn effective_action_concurrency(&self) -> u8 {
        self.action_concurrency_limit
            .and_then(|value| u8::try_from(value).ok())
            .filter(|value| (1..=MAX_ACTION_CONCURRENCY).contains(value))
            .unwrap_or(DEFAULT_ACTION_CONCURRENCY)
    }
}

pub(super) fn load_row(
    db: &Database,
    registration_id: &str,
) -> Result<Option<PluginRow>, PluginError> {
    let sql = format!("SELECT {ROW_COLUMNS} FROM registered_scripts WHERE id = ?1");
    let rows = db
        .read_json(&sql, &[&registration_id])
        .map_err(PluginError::storage)?;
    Ok(rows.first().map(PluginRow::from_read_row))
}

pub(super) fn load_row_conn(
    conn: &Connection,
    registration_id: &str,
) -> Result<Option<PluginRow>, PluginError> {
    let sql = format!("SELECT {ROW_COLUMNS} FROM registered_scripts WHERE id = ?1");
    conn.query_row(&sql, params![registration_id], PluginRow::from_sql_row)
        .optional()
        .map_err(|error| PluginError::storage(DbError::from(error)))
}

pub(super) fn require_live_row(
    db: &Database,
    registration_id: &str,
) -> Result<PluginRow, PluginError> {
    let row = load_row(db, registration_id)?.ok_or_else(|| {
        PluginError::new(
            PluginErrorCode::RegistrationNotFound,
            format!("registration `{registration_id}` was not found"),
        )
    })?;
    if row.removed_at.is_some() {
        return Err(PluginError::new(
            PluginErrorCode::RegistrationArchived,
            format!("registration `{registration_id}` is archived"),
        ));
    }
    Ok(row)
}
