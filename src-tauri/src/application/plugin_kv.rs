//! Versioned per-plugin persistent KV storage (doc/02 搂6.10/搂13.1,
//! protocol 搂6.6).
//!
//! A registration's keyspace lives in `plugin_kv_storage`, keyed by the
//! registration UUID. Access is gated by the granted `storage` permission
//! (`permissions_json`); permission revocation stops access immediately but
//! never deletes rows. The total size is capped at 10 MiB where each entry is
//! accounted as the UTF-8 byte length of its key plus the UTF-8 byte length of
//! its compact JSON value text.
//!
//! Migrations are purely declarative key renames applied inside the caller's
//! write transaction (the hot-reload transaction) by [`apply_migrations_tx`].
//! Missing steps, target-key conflicts, overflow and write failures fail the
//! whole transaction, so neither the KV rows nor the registration metadata can
//! be partially switched. Downgrades never run backwards silently: they
//! require an explicit clear confirmation.


use crate::infrastructure::db::{Database, DbError};
use crate::protocol::manifest_loader::StorageMigration;
use chrono::{SecondsFormat, Utc};
use rusqlite::{params, OptionalExtension, Transaction};
use serde_json::Value;
use std::collections::BTreeMap;

/// Maximum total bytes per plugin registration (doc/01 搂6.13).
pub const MAX_KV_TOTAL_BYTES: u64 = 10 * 1024 * 1024;
/// Protocol key length bound (characters).
pub const MAX_KV_KEY_CHARS: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginKvErrorCode {
    RegistrationNotFound,
    RegistrationArchived,
    PermissionDenied,
    InvalidKey,
    InvalidValue,
    QuotaExceeded,
    MigrationStepMissing,
    MigrationConflict,
    MigrationOverflow,
    DowngradeRequiresClear,
    Storage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginKvError {
    pub code: PluginKvErrorCode,
    pub message: String,
}

impl PluginKvError {
    pub fn new(code: PluginKvErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn storage(error: DbError) -> Self {
        Self::new(PluginKvErrorCode::Storage, error.to_string())
    }
}

impl std::fmt::Display for PluginKvError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for PluginKvError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct KvUsage {
    pub used_bytes: u64,
    pub max_bytes: u64,
    pub entries: u64,
}

impl KvUsage {
    pub fn remaining_bytes(&self) -> u64 {
        self.max_bytes.saturating_sub(self.used_bytes)
    }
}

/// Error code marker embedded into `DbError::Msg` so the write-transaction
/// wrapper can restore the structured error after a rollback.
fn kv_error_to_db(error: PluginKvError) -> DbError {
    DbError::Msg(format!("KVERR:{:?}:{}", error.code, error.message))
}

fn db_to_kv_error(error: DbError) -> PluginKvError {
    if let DbError::Msg(message) = &error {
        if let Some(rest) = message.strip_prefix("KVERR:") {
            if let Some((code, text)) = rest.split_once(':') {
                let code = match code {
                    "RegistrationNotFound" => Some(PluginKvErrorCode::RegistrationNotFound),
                    "RegistrationArchived" => Some(PluginKvErrorCode::RegistrationArchived),
                    "PermissionDenied" => Some(PluginKvErrorCode::PermissionDenied),
                    "InvalidKey" => Some(PluginKvErrorCode::InvalidKey),
                    "InvalidValue" => Some(PluginKvErrorCode::InvalidValue),
                    "QuotaExceeded" => Some(PluginKvErrorCode::QuotaExceeded),
                    "MigrationStepMissing" => Some(PluginKvErrorCode::MigrationStepMissing),
                    "MigrationConflict" => Some(PluginKvErrorCode::MigrationConflict),
                    "MigrationOverflow" => Some(PluginKvErrorCode::MigrationOverflow),
                    "DowngradeRequiresClear" => Some(PluginKvErrorCode::DowngradeRequiresClear),
                    _ => None,
                };
                if let Some(code) = code {
                    return PluginKvError::new(code, text.to_string());
                }
            }
        }
    }
    PluginKvError::storage(error)
}

/// Validate a KV key: non-empty string of 1..=128 Unicode characters without
/// control characters or NUL.
pub fn validate_kv_key(key: &str) -> Result<(), PluginKvError> {
    let count = key.chars().count();
    if count == 0 || count > MAX_KV_KEY_CHARS {
        return Err(PluginKvError::new(
            PluginKvErrorCode::InvalidKey,
            format!("KV key must contain 1..={MAX_KV_KEY_CHARS} characters"),
        ));
    }
    if key.chars().any(|c| c.is_control() || c == '\0') {
        return Err(PluginKvError::new(
            PluginKvErrorCode::InvalidKey,
            "KV key must not contain control characters",
        ));
    }
    Ok(())
}

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn value_json_text(value: &Value) -> Result<String, PluginKvError> {
    serde_json::to_string(value).map_err(|error| {
        PluginKvError::new(
            PluginKvErrorCode::InvalidValue,
            format!("KV value cannot be serialized to JSON: {error}"),
        )
    })
}

fn entry_bytes(key: &str, value_json: &str) -> u64 {
    key.len() as u64 + value_json.len() as u64
}

struct RegistrationKvState {
    permissions: Vec<String>,
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    kv_version: i64,
}

fn load_registration_tx(
    tx: &Transaction<'_>,
    registration_id: &str,
) -> Result<RegistrationKvState, PluginKvError> {
    let row = tx
        .query_row(
            "SELECT permissions_json, removed_at, kv_version
             FROM registered_scripts WHERE id = ?1",
            params![registration_id],
            |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()
        .map_err(|e| PluginKvError::storage(DbError::from(e)))?;
    let Some((permissions_json, removed_at, kv_version)) = row else {
        return Err(PluginKvError::new(
            PluginKvErrorCode::RegistrationNotFound,
            format!("registration `{registration_id}` was not found"),
        ));
    };
    if removed_at.is_some() {
        return Err(PluginKvError::new(
            PluginKvErrorCode::RegistrationArchived,
            format!("registration `{registration_id}` is archived"),
        ));
    }
    let permissions = permissions_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
        .unwrap_or_default();
    Ok(RegistrationKvState {
        permissions,
        kv_version,
    })
}

fn require_permission(
    state: &RegistrationKvState,
    registration_id: &str,
    permission: &str,
) -> Result<(), PluginKvError> {
    if state.permissions.iter().any(|p| p == permission) {
        Ok(())
    } else {
        Err(PluginKvError::new(
            PluginKvErrorCode::PermissionDenied,
            format!(
                "registration `{registration_id}` does not have the `{permission}` permission"
            ),
        ))
    }
}

fn total_bytes_tx(tx: &Transaction<'_>, registration_id: &str) -> Result<u64, PluginKvError> {
    let total: i64 = tx
        .query_row(
            "SELECT COALESCE(SUM(byte_size), 0) FROM plugin_kv_storage
             WHERE registration_id = ?1",
            params![registration_id],
            |row| row.get(0),
        )
        .map_err(|e| PluginKvError::storage(DbError::from(e)))?;
    Ok(total.max(0) as u64)
}

/// Apply declarative KV migrations for one registration inside the caller's
/// write transaction. Returns the resulting KV version.
///
/// - `target < current`: only allowed with `clear_on_downgrade`; clears rows.
/// - `target > current`: each version step `current..target` must have a
///   migration (`from == step`); each rename skips absent old keys and fails on
///   an occupied target key. After each step total bytes must stay <= 10 MiB.
pub(crate) fn apply_migrations_tx(
    tx: &Transaction<'_>,
    registration_id: &str,
    current_version: i64,
    target_version: i64,
    migrations: &[StorageMigration],
    clear_on_downgrade: bool,
) -> Result<i64, PluginKvError> {
    let current = current_version.max(1);
    let target = target_version.max(1);
    if target < current {
        if !clear_on_downgrade {
            return Err(PluginKvError::new(
                PluginKvErrorCode::DowngradeRequiresClear,
                format!(
                    "KV version downgrade {current} -> {target} requires explicit confirmation to clear plugin storage"
                ),
            ));
        }
        tx.execute(
            "DELETE FROM plugin_kv_storage WHERE registration_id = ?1",
            params![registration_id],
        )
        .map_err(|e| PluginKvError::storage(DbError::from(e)))?;
        return Ok(target);
    }
    if target == current {
        return Ok(target);
    }
    let mut by_from: BTreeMap<u32, &StorageMigration> = BTreeMap::new();
    for migration in migrations {
        by_from.insert(migration.from, migration);
    }
    let now = now_rfc3339();
    let mut version = current;
    while version < target {
        let step = u32::try_from(version).map_err(|_| {
            PluginKvError::new(
                PluginKvErrorCode::MigrationStepMissing,
                "KV version is outside the supported range",
            )
        })?;
        let Some(migration) = by_from.get(&step) else {
            return Err(PluginKvError::new(
                PluginKvErrorCode::MigrationStepMissing,
                format!("missing KV migration step from version {version} to {}", version + 1),
            ));
        };
        for (source, destination) in &migration.rename {
            let existing: Option<String> = tx
                .query_row(
                    "SELECT value_json FROM plugin_kv_storage
                     WHERE registration_id = ?1 AND key = ?2",
                    params![registration_id, source],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| PluginKvError::storage(DbError::from(e)))?;
            let Some(value_json) = existing else {
                continue;
            };
            if source == destination {
                continue;
            }
            let destination_occupied: Option<String> = tx
                .query_row(
                    "SELECT key FROM plugin_kv_storage
                     WHERE registration_id = ?1 AND key = ?2",
                    params![registration_id, destination],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| PluginKvError::storage(DbError::from(e)))?;
            if destination_occupied.is_some() {
                return Err(PluginKvError::new(
                    PluginKvErrorCode::MigrationConflict,
                    format!(
                        "KV migration {version}->{} target key `{destination}` is already occupied (source `{source}`)",
                        version + 1
                    ),
                ));
            }
            let byte_size = entry_bytes(destination, &value_json) as i64;
            tx.execute(
                "DELETE FROM plugin_kv_storage WHERE registration_id = ?1 AND key = ?2",
                params![registration_id, source],
            )
            .map_err(|e| PluginKvError::storage(DbError::from(e)))?;
            tx.execute(
                "INSERT INTO plugin_kv_storage
                     (registration_id, key, value_json, byte_size, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![registration_id, destination, value_json, byte_size, now],
            )
            .map_err(|e| PluginKvError::storage(DbError::from(e)))?;
        }
        let total = total_bytes_tx(tx, registration_id)?;
        if total > MAX_KV_TOTAL_BYTES {
            return Err(PluginKvError::new(
                PluginKvErrorCode::MigrationOverflow,
                format!(
                    "KV migration {version}->{} exceeds the 10 MiB limit ({total} bytes)",
                    version + 1
                ),
            ));
        }
        version += 1;
    }
    Ok(version)
}

pub struct PluginKvStore<'a> {
    db: &'a Database,
}

impl<'a> PluginKvStore<'a> {
    pub fn new(db: &'a Database) -> Self {
        Self { db }
    }

    fn write_txn<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T, PluginKvError>,
    ) -> Result<T, PluginKvError> {
        let mut captured: Option<PluginKvError> = None;
        let result = self.db.with_write_txn(|tx| match f(tx) {
            Ok(value) => Ok(value),
            Err(error) => {
                captured = Some(error.clone());
                Err(kv_error_to_db(error))
            }
        });
        match result {
            Ok(value) => Ok(value),
            Err(error) => match captured {
                Some(error) => Err(error),
                None => Err(db_to_kv_error(error)),
            },
        }
    }

    /// Read a value. Requires the granted `storage` permission.
    pub fn get(&self, registration_id: &str, key: &str) -> Result<Option<Value>, PluginKvError> {
        validate_kv_key(key)?;
        let sql = "SELECT r.permissions_json,
                          r.removed_at,
                          s.value_json
                   FROM registered_scripts r
                   LEFT JOIN plugin_kv_storage s
                     ON s.registration_id = r.id AND s.key = ?2
                   WHERE r.id = ?1";
        let rows = self
            .db
            .read_json(sql, &[&registration_id, &key])
            .map_err(PluginKvError::storage)?;
        let row = rows.into_iter().next().ok_or_else(|| {
            PluginKvError::new(
                PluginKvErrorCode::RegistrationNotFound,
                format!("registration `{registration_id}` was not found"),
            )
        })?;
        if row.get("removed_at").and_then(Value::as_str).is_some() {
            return Err(PluginKvError::new(
                PluginKvErrorCode::RegistrationArchived,
                format!("registration `{registration_id}` is archived"),
            ));
        }
        let permissions: Vec<String> = row
            .get("permissions_json")
            .and_then(Value::as_str)
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default();
        if !permissions.iter().any(|p| p == "storage") {
            return Err(PluginKvError::new(
                PluginKvErrorCode::PermissionDenied,
                format!("registration `{registration_id}` does not have the `storage` permission"),
            ));
        }
        match row.get("value_json").and_then(Value::as_str) {
            Some(raw) => serde_json::from_str(raw).map(Some).map_err(|error| {
                PluginKvError::new(
                    PluginKvErrorCode::Storage,
                    format!("stored KV value is not valid JSON: {error}"),
                )
            }),
            None => Ok(None),
        }
    }

    /// Insert or update a value, enforcing the 10 MiB cap atomically.
    pub fn set(
        &self,
        registration_id: &str,
        key: &str,
        value: &Value,
    ) -> Result<KvUsage, PluginKvError> {
        validate_kv_key(key)?;
        let value_json = value_json_text(value)?;
        self.write_txn(|tx| {
            let state = load_registration_tx(tx, registration_id)?;
            require_permission(&state, registration_id, "storage")?;
            let old_size: Option<i64> = tx
                .query_row(
                    "SELECT byte_size FROM plugin_kv_storage
                     WHERE registration_id = ?1 AND key = ?2",
                    params![registration_id, key],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| PluginKvError::storage(DbError::from(e)))?;
            let current_total = total_bytes_tx(tx, registration_id)?;
            let new_size = entry_bytes(key, &value_json);
            let projected = current_total
                .saturating_sub(old_size.unwrap_or(0).max(0) as u64)
                .saturating_add(new_size);
            if projected > MAX_KV_TOTAL_BYTES {
                return Err(PluginKvError::new(
                    PluginKvErrorCode::QuotaExceeded,
                    format!(
                        "plugin KV storage exceeds the 10 MiB limit ({projected} bytes > {MAX_KV_TOTAL_BYTES})"
                    ),
                ));
            }
            let now = now_rfc3339();
            tx.execute(
                "INSERT INTO plugin_kv_storage
                     (registration_id, key, value_json, byte_size, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(registration_id, key) DO UPDATE SET
                     value_json = excluded.value_json,
                     byte_size = excluded.byte_size,
                     updated_at = excluded.updated_at",
                params![registration_id, key, value_json, new_size as i64, now],
            )
            .map_err(|e| PluginKvError::storage(DbError::from(e)))?;
            usage_tx(tx, registration_id)
        })
    }

    /// Delete a key. Deleting a missing key is idempotent.
    pub fn delete(&self, registration_id: &str, key: &str) -> Result<(), PluginKvError> {
        validate_kv_key(key)?;
        self.write_txn(|tx| {
            let state = load_registration_tx(tx, registration_id)?;
            require_permission(&state, registration_id, "storage")?;
            tx.execute(
                "DELETE FROM plugin_kv_storage WHERE registration_id = ?1 AND key = ?2",
                params![registration_id, key],
            )
            .map_err(|e| PluginKvError::storage(DbError::from(e)))?;
            Ok(())
        })
    }

    pub fn list_keys(&self, registration_id: &str) -> Result<Vec<String>, PluginKvError> {
        let sql = "SELECT r.permissions_json,
                          r.removed_at,
                          s.key AS entry_key
                   FROM registered_scripts r
                   LEFT JOIN plugin_kv_storage s ON s.registration_id = r.id
                   WHERE r.id = ?1
                   ORDER BY s.key";
        let rows = self
            .db
            .read_json(sql, &[&registration_id])
            .map_err(PluginKvError::storage)?;
        let Some(first) = rows.first() else {
            return Err(PluginKvError::new(
                PluginKvErrorCode::RegistrationNotFound,
                format!("registration `{registration_id}` was not found"),
            ));
        };
        if first.get("removed_at").and_then(Value::as_str).is_some() {
            return Err(PluginKvError::new(
                PluginKvErrorCode::RegistrationArchived,
                format!("registration `{registration_id}` is archived"),
            ));
        }
        let permissions: Vec<String> = first
            .get("permissions_json")
            .and_then(Value::as_str)
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default();
        if !permissions.iter().any(|p| p == "storage") {
            return Err(PluginKvError::new(
                PluginKvErrorCode::PermissionDenied,
                format!("registration `{registration_id}` does not have the `storage` permission"),
            ));
        }
        let mut keys = Vec::new();
        for row in rows {
            if let Some(key) = row.get("entry_key").and_then(Value::as_str) {
                keys.push(key.to_string());
            }
        }
        Ok(keys)
    }

    /// Current usage (requires `storage` permission).
    pub fn usage(&self, registration_id: &str) -> Result<KvUsage, PluginKvError> {
        let sql = "SELECT r.permissions_json,
                          r.removed_at,
                          COALESCE(SUM(s.byte_size), 0) AS used_bytes,
                          COUNT(s.key) AS entries
                   FROM registered_scripts r
                   LEFT JOIN plugin_kv_storage s ON s.registration_id = r.id
                   WHERE r.id = ?1
                   GROUP BY r.id";
        let rows = self
            .db
            .read_json(sql, &[&registration_id])
            .map_err(PluginKvError::storage)?;
        let row = rows.into_iter().next().ok_or_else(|| {
            PluginKvError::new(
                PluginKvErrorCode::RegistrationNotFound,
                format!("registration `{registration_id}` was not found"),
            )
        })?;
        if row.get("removed_at").and_then(Value::as_str).is_some() {
            return Err(PluginKvError::new(
                PluginKvErrorCode::RegistrationArchived,
                format!("registration `{registration_id}` is archived"),
            ));
        }
        let permissions: Vec<String> = row
            .get("permissions_json")
            .and_then(Value::as_str)
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default();
        if !permissions.iter().any(|p| p == "storage") {
            return Err(PluginKvError::new(
                PluginKvErrorCode::PermissionDenied,
                format!("registration `{registration_id}` does not have the `storage` permission"),
            ));
        }
        Ok(KvUsage {
            used_bytes: row.get("used_bytes").and_then(Value::as_i64).unwrap_or(0).max(0) as u64,
            max_bytes: MAX_KV_TOTAL_BYTES,
            entries: row.get("entries").and_then(Value::as_i64).unwrap_or(0).max(0) as u64,
        })
    }

    /// Host-initiated clear (confirmed downgrade / archive-with-clear). Does not
    /// require the `storage` permission and works for archived registrations.
    pub fn clear(&self, registration_id: &str) -> Result<usize, PluginKvError> {
        self.write_txn(|tx| {
            let exists: Option<String> = tx
                .query_row(
                    "SELECT id FROM registered_scripts WHERE id = ?1",
                    params![registration_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|e| PluginKvError::storage(DbError::from(e)))?;
            if exists.is_none() {
                return Err(PluginKvError::new(
                    PluginKvErrorCode::RegistrationNotFound,
                    format!("registration `{registration_id}` was not found"),
                ));
            }
            let deleted = tx
                .execute(
                    "DELETE FROM plugin_kv_storage WHERE registration_id = ?1",
                    params![registration_id],
                )
                .map_err(|e| PluginKvError::storage(DbError::from(e)))?;
            Ok(deleted)
        })
    }

    /// Standalone migration entry point (used by tests and maintenance). The
    /// hot-reload path calls [`apply_migrations_tx`] inside its own transaction
    /// instead.
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn migrate(
        &self,
        registration_id: &str,
        target_version: i64,
        migrations: &[StorageMigration],
        clear_on_downgrade: bool,
    ) -> Result<i64, PluginKvError> {
        self.write_txn(|tx| {
            let state = load_registration_tx(tx, registration_id)?;
            let version = apply_migrations_tx(
                tx,
                registration_id,
                state.kv_version,
                target_version,
                migrations,
                clear_on_downgrade,
            )?;
            tx.execute(
                "UPDATE registered_scripts SET kv_version = ?1, updated_at = ?2 WHERE id = ?3",
                params![version, now_rfc3339(), registration_id],
            )
            .map_err(|e| PluginKvError::storage(DbError::from(e)))?;
            Ok(version)
        })
    }
}

fn usage_tx(tx: &Transaction<'_>, registration_id: &str) -> Result<KvUsage, PluginKvError> {
    let (used, entries): (i64, i64) = tx
        .query_row(
            "SELECT COALESCE(SUM(byte_size), 0), COUNT(*)
             FROM plugin_kv_storage WHERE registration_id = ?1",
            params![registration_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|e| PluginKvError::storage(DbError::from(e)))?;
    Ok(KvUsage {
        used_bytes: used.max(0) as u64,
        max_bytes: MAX_KV_TOTAL_BYTES,
        entries: entries.max(0) as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::manifest_loader::StorageMigration;
    use serde_json::json;
    use std::collections::BTreeMap;

    fn setup(permissions: &[&str], kv_version: i64) -> Database {
        let db = Database::open_in_memory().unwrap();
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO registered_scripts
                     (id, path, manifest_id, name, version, kind, protocol_version,
                      manifest_json, trusted, auto_start, available, package_generation,
                      package_fingerprint, negotiation_summary, authorization_revision,
                      kv_version, contributions_json, permissions_json, enabled_slots_json,
                      widget_order_json, authorized_targets_json, allowed_media_roots_json,
                      dev_ui_url, action_concurrency_limit, removed_at, created_at, updated_at)
                 VALUES (?1, ?2, ?3, 'Plugin', '1.0.0', 'plugin', 1, '{}', 1, 0, 1, 1,
                         NULL, NULL, 0, ?4, '{}', ?5, '{}', '[]', '[]', '[]', NULL, NULL, NULL,
                         ?6, ?6)",
                params![
                    "reg-1",
                    "C:\\plugins\\one",
                    "test.plugin.one",
                    kv_version,
                    serde_json::to_string(permissions).unwrap(),
                    "2026-01-01T00:00:00.000Z",
                ],
            )?;
            Ok(())
        })
        .unwrap();
        db
    }

    fn migration(from: u32, pairs: &[(&str, &str)]) -> StorageMigration {
        let mut rename = BTreeMap::new();
        for (source, target) in pairs {
            rename.insert((*source).to_string(), (*target).to_string());
        }
        StorageMigration { from, rename }
    }

    #[test]
    fn set_get_list_delete_and_permission_gate() {
        let db = setup(&["storage", "actions"], 1);
        let store = PluginKvStore::new(&db);
        assert_eq!(store.get("reg-1", "missing").unwrap(), None);
        store.set("reg-1", "lastQuery", &json!({"q": "hello"})).unwrap();
        assert_eq!(
            store.get("reg-1", "lastQuery").unwrap(),
            Some(json!({"q": "hello"}))
        );
        store.set("reg-1", "count", &json!(3)).unwrap();
        assert_eq!(
            store.list_keys("reg-1").unwrap(),
            vec!["count".to_string(), "lastQuery".to_string()]
        );
        let usage = store.usage("reg-1").unwrap();
        assert_eq!(usage.entries, 2);
        assert_eq!(usage.max_bytes, MAX_KV_TOTAL_BYTES);
        let expected_bytes = ("count".len() + "3".len() + "lastQuery".len() + r#"{"q":"hello"}"#.len()) as u64;
        assert_eq!(usage.used_bytes, expected_bytes);

        // Updating an existing key reuses its old size instead of double counting.
        store.set("reg-1", "count", &json!(12345)).unwrap();
        let updated = store.usage("reg-1").unwrap();
        assert_eq!(
            updated.used_bytes,
            ("count".len() + "12345".len() + "lastQuery".len() + r#"{"q":"hello"}"#.len()) as u64
        );

        // Deleting is idempotent.
        store.delete("reg-1", "count").unwrap();
        store.delete("reg-1", "count").unwrap();
        assert_eq!(store.get("reg-1", "count").unwrap(), None);

        // Invalid keys and missing/archived registrations fail with stable codes.
        assert_eq!(
            store.set("reg-1", "", &json!(1)).unwrap_err().code,
            PluginKvErrorCode::InvalidKey
        );
        assert_eq!(
            store.get("missing-reg", "k").unwrap_err().code,
            PluginKvErrorCode::RegistrationNotFound
        );

        // Permission revocation blocks access but retains rows.
        db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE registered_scripts SET permissions_json = '[\"actions\"]' WHERE id = 'reg-1'",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        assert_eq!(
            store.get("reg-1", "lastQuery").unwrap_err().code,
            PluginKvErrorCode::PermissionDenied
        );
        assert_eq!(
            store.set("reg-1", "x", &json!(1)).unwrap_err().code,
            PluginKvErrorCode::PermissionDenied
        );
        assert_eq!(
            store.list_keys("reg-1").unwrap_err().code,
            PluginKvErrorCode::PermissionDenied
        );
        let count: i64 = db
            .read_json("SELECT COUNT(*) AS n FROM plugin_kv_storage WHERE registration_id = 'reg-1'", &[])
            .unwrap()[0]
            .get("n")
            .and_then(Value::as_i64)
            .unwrap();
        assert_eq!(count, 1, "revoking storage permission must not delete KV rows");

        // Host clear removes retained rows without needing the permission.
        assert_eq!(store.clear("reg-1").unwrap(), 1);
        assert_eq!(store.clear("reg-1").unwrap(), 0);
    }

    #[test]
    fn quota_accounts_utf8_key_and_value_bytes_and_rejects_overflow() {
        let db = setup(&["storage"], 1);
        let store = PluginKvStore::new(&db);
        let almost_full = "x".repeat(1000);
        let big = json!(almost_full);
        let big_size = "big".len() + serde_json::to_string(&big).unwrap().len();
        assert!(big_size < MAX_KV_TOTAL_BYTES as usize);
        store.set("reg-1", "big", &big).unwrap();
        // Fill remaining capacity down to one byte.
        let remaining = MAX_KV_TOTAL_BYTES as usize - big_size;
        // An entry's accounting is key bytes + value JSON bytes; use a 1-char key + a string value.
        let fill_len = remaining.saturating_sub(4); // key(1) + quotes(2) + 1 spare byte
        let fill = json!("f".repeat(fill_len));
        store.set("reg-1", "f", &fill).unwrap();
        let usage = store.usage("reg-1").unwrap();
        assert_eq!(usage.used_bytes, MAX_KV_TOTAL_BYTES - 1);
        // One more byte triggers quota_exceeded and leaves existing data intact.
        let overflow = store.set("reg-1", "g", &json!(1)).unwrap_err();
        assert_eq!(overflow.code, PluginKvErrorCode::QuotaExceeded);
        assert_eq!(store.get("reg-1", "g").unwrap(), None);
        // Updating the big value to the same size still fits.
        store.set("reg-1", "big", &big).unwrap();
        assert_eq!(
            store.get("reg-1", "big").unwrap(),
            Some(big),
            "failed write must roll back without disturbing existing values"
        );
    }

    #[test]
    fn migration_renames_keys_and_skips_missing_old_keys() {
        let db = setup(&["storage"], 1);
        let store = PluginKvStore::new(&db);
        store.set("reg-1", "lastQuery", &json!("hello")).unwrap();
        store.set("reg-1", "keep", &json!(true)).unwrap();
        let target = store
            .migrate(
                "reg-1",
                3,
                &[
                    migration(1, &[("lastQuery", "search.lastQuery"), ("missing", "never")]),
                    migration(2, &[("keep", "kept")]),
                ],
                false,
            )
            .unwrap();
        assert_eq!(target, 3);
        assert_eq!(store.get("reg-1", "lastQuery").unwrap(), None);
        assert_eq!(
            store.get("reg-1", "search.lastQuery").unwrap(),
            Some(json!("hello"))
        );
        assert_eq!(store.get("reg-1", "kept").unwrap(), Some(json!(true)));
        assert_eq!(
            store.list_keys("reg-1").unwrap(),
            vec!["kept".to_string(), "search.lastQuery".to_string()]
        );
        // Byte size reflects the new key length.
        let usage = store.usage("reg-1").unwrap();
        assert_eq!(
            usage.used_bytes,
            ("kept".len() + "true".len() + "search.lastQuery".len() + "\"hello\"".len()) as u64
        );
    }

    #[test]
    fn migration_conflict_missing_step_and_overflow_roll_back_entirely() {
        let db = setup(&["storage"], 1);
        let store = PluginKvStore::new(&db);
        store.set("reg-1", "a", &json!(1)).unwrap();
        store.set("reg-1", "b", &json!(2)).unwrap();
        store.set("reg-1", "occupied", &json!(3)).unwrap();

        // Conflict on the second rename must not keep the first rename.
        let err = store
            .migrate(
                "reg-1",
                2,
                &[migration(1, &[("a", "a2"), ("b", "occupied")])],
                false,
            )
            .unwrap_err();
        assert_eq!(err.code, PluginKvErrorCode::MigrationConflict);
        assert_eq!(store.get("reg-1", "a").unwrap(), Some(json!(1)));
        assert_eq!(store.get("reg-1", "b").unwrap(), Some(json!(2)));
        assert_eq!(store.get("reg-1", "a2").unwrap(), None);
        assert_eq!(store.get("reg-1", "occupied").unwrap(), Some(json!(3)));
        let version: i64 = db
            .read_json("SELECT kv_version FROM registered_scripts WHERE id = 'reg-1'", &[])
            .unwrap()[0]
            .get("kv_version")
            .and_then(Value::as_i64)
            .unwrap();
        assert_eq!(version, 1, "failed migration must not commit kv_version");

        // Missing step.
        let err = store.migrate("reg-1", 3, &[migration(1, &[("a", "a2")])], false).unwrap_err();
        assert_eq!(err.code, PluginKvErrorCode::MigrationStepMissing);
        assert_eq!(store.get("reg-1", "a").unwrap(), Some(json!(1)));

        // Overflow: a 10 MiB-1 value plus a rename to a much longer key.
        let value = json!("z".repeat(MAX_KV_TOTAL_BYTES as usize - 100));
        store.set("reg-1", "big", &value).unwrap();
        let long_target = "t".repeat(120);
        let err = store
            .migrate("reg-1", 2, &[migration(1, &[("big", &long_target)])], false)
            .unwrap_err();
        assert_eq!(err.code, PluginKvErrorCode::MigrationOverflow);
        assert!(store.get("reg-1", "big").unwrap().is_some());
        assert_eq!(store.get("reg-1", &long_target).unwrap(), None);
        let version: i64 = db
            .read_json("SELECT kv_version FROM registered_scripts WHERE id = 'reg-1'", &[])
            .unwrap()[0]
            .get("kv_version")
            .and_then(Value::as_i64)
            .unwrap();
        assert_eq!(version, 1);
    }

    #[test]
    fn downgrade_requires_explicit_clear_and_never_silently_discards_kv() {
        let db = setup(&["storage"], 3);
        let store = PluginKvStore::new(&db);
        store.set("reg-1", "key", &json!("value")).unwrap();

        let err = store.migrate("reg-1", 1, &[], false).unwrap_err();
        assert_eq!(err.code, PluginKvErrorCode::DowngradeRequiresClear);
        assert_eq!(store.get("reg-1", "key").unwrap(), Some(json!("value")));
        let version: i64 = db
            .read_json("SELECT kv_version FROM registered_scripts WHERE id = 'reg-1'", &[])
            .unwrap()[0]
            .get("kv_version")
            .and_then(Value::as_i64)
            .unwrap();
        assert_eq!(version, 3);

        let target = store.migrate("reg-1", 1, &[], true).unwrap();
        assert_eq!(target, 1);
        assert_eq!(store.get("reg-1", "key").unwrap(), None);
        assert_eq!(store.usage("reg-1").unwrap().entries, 0);
    }
}
