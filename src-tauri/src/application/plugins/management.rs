use super::rows::{load_row_conn, require_live_row, PluginRow};
use super::slots::{declared_slot_ids, declared_targets};
use super::themes::{parse_theme_document, resolve_theme_path};
use super::*;
use crate::application::plugin_kv::{self, PluginKvStore};
use crate::application::registration_service::{
    insert_activity, now_rfc3339, RegistrationError, RegistrationErrorCode, RegistrationService,
};
use crate::infrastructure::db::{Database, DbError};
use crate::protocol::manifest_loader::Manifest;
use rusqlite::{params, Transaction};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

pub struct PluginHostService<'a> {
    pub(super) db: &'a Database,
}

impl<'a> PluginHostService<'a> {
    pub fn new(db: &'a Database) -> Self {
        Self { db }
    }

    pub fn package_detail(
        &self,
        registration_id: &str,
    ) -> Result<PluginPackageDetail, PluginError> {
        let row = require_live_row(self.db, registration_id)?;
        let manifest = row.manifest()?;
        let contributions = row.contributions(&manifest);
        let permissions = row.permissions(&manifest);
        let enabled = row.enabled_slots(&manifest);
        let widget_order = row.widget_order(&manifest);
        let targets = row.authorized_targets(&manifest);
        let mut themes = Vec::new();
        for theme in &contributions.themes {
            let spec = ThemeSpecView {
                id: theme.id.clone(),
                name: theme.name.clone(),
                appearance: theme.appearance.clone(),
                extends: theme.extends.clone(),
                file: theme.file.clone(),
            };
            let diagnostics =
                match resolve_theme_path(Path::new(&row.path), &theme.file).and_then(|path| {
                    let text = fs::read_to_string(&path)
                        .map_err(|error| format!("cannot read theme `{}`: {error}", theme.id))?;
                    let value: Value = serde_json::from_str(&text).map_err(|error| {
                        format!("theme `{}` is not strict JSON: {error}", theme.id)
                    })?;
                    parse_theme_document(&spec, &value).map(|validated| validated.diagnostics)
                }) {
                    Ok(diagnostics) => diagnostics,
                    Err(message) => ThemeDiagnostics {
                        warnings: vec![message],
                        contrast: Vec::new(),
                    },
                };
            themes.push(PluginThemeSummary {
                id: theme.id.clone(),
                global_id: format!("plugin:{}:{}", row.manifest_id, theme.id),
                name: theme.name.clone(),
                appearance: theme.appearance.clone(),
                extends: theme.extends.clone(),
                file: theme.file.clone(),
                enabled: enabled.is_enabled(PluginSlotKind::Themes, &theme.id),
                diagnostics,
            });
        }
        let kv_usage = PluginKvStore::new(self.db)
            .usage(registration_id)
            .unwrap_or(KvUsage {
                used_bytes: 0,
                max_bytes: plugin_kv::MAX_KV_TOTAL_BYTES,
                entries: 0,
            });
        Ok(PluginPackageDetail {
            registration_id: row.id.clone(),
            manifest_id: row.manifest_id.clone(),
            name: row.name.clone(),
            version: row.version.clone(),
            kind: row.kind.clone(),
            path: row.path.clone(),
            trusted: row.trusted,
            available: row.available,
            package_generation: row.package_generation,
            authorization_revision: row.authorization_revision,
            kv_version: row.kv_version,
            kv_usage,
            contributions,
            declared_permissions: manifest.permissions.clone(),
            permissions,
            enabled_slots: enabled,
            widget_order,
            authorized_targets: targets,
            allowed_media_roots: row.allowed_media_roots(),
            dev_ui_url: row.dev_ui_url.clone(),
            action_concurrency_limit: row
                .action_concurrency_limit
                .and_then(|v| u8::try_from(v).ok()),
            effective_action_concurrency_limit: row.effective_action_concurrency(),
            action_ids: manifest.actions.iter().map(|a| a.id.clone()).collect(),
            service_dependencies: manifest
                .service_dependencies
                .iter()
                .map(|dep| ServiceDependencyView {
                    manifest_id: dep.manifest_id.clone(),
                    min_version: dep.min_version.clone(),
                    max_version_exclusive: dep.max_version_exclusive.clone(),
                })
                .collect(),
            themes,
            updated_at: row.updated_at.clone(),
        })
    }

    pub fn set_slot_enabled(
        &self,
        registration_id: &str,
        slot: PluginSlotKind,
        slot_id: &str,
        enabled: bool,
    ) -> Result<PluginPackageDetail, PluginError> {
        let result = self.mutate_plugin(registration_id, "plugin_slot_updated", |tx, row, manifest| {
            let contributions = row.contributions(manifest);
            let declared = declared_slot_ids(&contributions, slot);
            if !declared.iter().any(|id| id == slot_id) {
                return Err(PluginError::new(
                    PluginErrorCode::InvalidSlot,
                    format!(
                        "slot `{}` `{slot_id}` is not declared by this package",
                        slot.as_str()
                    ),
                ));
            }
            let mut slots = row.enabled_slots(manifest);
            slots.map_mut(slot).insert(slot_id.to_string(), enabled);
            let ts = now_rfc3339();
            tx.execute(
                "UPDATE registered_scripts SET enabled_slots_json = ?1, updated_at = ?2 WHERE id = ?3",
                params![
                    serde_json::to_string(&slots).unwrap_or_else(|_| "{}".to_string()),
                    ts,
                    registration_id
                ],
            )
            .map_err(|error| PluginError::storage(DbError::from(error)))?;
            Ok((
                format!("Plugin slot `{}` `{slot_id}` enabled = {enabled}", slot.as_str()),
                json!({"slot": slot.as_str(), "id": slot_id, "enabled": enabled}),
            ))
        });
        result?;
        self.package_detail(registration_id)
    }

    pub fn set_widget_order(
        &self,
        registration_id: &str,
        order: &[String],
    ) -> Result<PluginPackageDetail, PluginError> {
        self.mutate_plugin(registration_id, "plugin_widget_order_updated", |tx, row, manifest| {
            let contributions = row.contributions(manifest);
            let declared: Vec<String> = contributions
                .dashboard_widgets
                .iter()
                .map(|slot| slot.id.clone())
                .collect();
            let unique: BTreeSet<&String> = order.iter().collect();
            if order.len() != declared.len()
                || unique.len() != order.len()
                || !declared.iter().all(|id| unique.contains(id))
            {
                return Err(PluginError::new(
                    PluginErrorCode::InvalidWidgetOrder,
                    "widgetOrder must be a permutation of the declared dashboardWidgets ids",
                ));
            }
            let ts = now_rfc3339();
            tx.execute(
                "UPDATE registered_scripts SET widget_order_json = ?1, updated_at = ?2 WHERE id = ?3",
                params![
                    serde_json::to_string(order).unwrap_or_else(|_| "[]".to_string()),
                    ts,
                    registration_id
                ],
            )
            .map_err(|error| PluginError::storage(DbError::from(error)))?;
            Ok((
                "Widget order updated".to_string(),
                json!({"widgetOrder": order}),
            ))
        })?;
        self.package_detail(registration_id)
    }

    pub fn set_permissions(
        &self,
        registration_id: &str,
        permissions: &[String],
        confirmed: bool,
    ) -> Result<PluginPackageDetail, PluginError> {
        self.mutate_plugin(
            registration_id,
            "plugin_authorization_updated",
            |tx, row, manifest| {
                let current = row.permissions(manifest);
                let declared = manifest.permissions.clone();
                for permission in permissions {
                    if !declared.iter().any(|p| p == permission) {
                        return Err(PluginError::new(
                            PluginErrorCode::InvalidArgument,
                            format!("permission `{permission}` is not declared by the manifest"),
                        ));
                    }
                }
                let desired: BTreeSet<&String> = permissions.iter().collect();
                let current_set: BTreeSet<&String> = current.iter().collect();
                let added: Vec<String> = desired
                    .difference(&current_set)
                    .map(|value| (*value).clone())
                    .collect();
                let removed: Vec<String> = current_set
                    .difference(&desired)
                    .map(|value| (*value).clone())
                    .collect();
                if !added.is_empty() && !confirmed {
                    return Err(PluginError::new(
                        PluginErrorCode::AuthorizationConfirmationRequired,
                        "granting additional plugin permissions requires explicit confirmation",
                    )
                    .with_detail(json!({
                        "addedPermissions": added,
                        "removedPermissions": removed,
                    })));
                }
                let ordered: Vec<String> = declared
                    .iter()
                    .filter(|permission| desired.contains(permission))
                    .cloned()
                    .collect();
                let ts = now_rfc3339();
                tx.execute(
                    "UPDATE registered_scripts
                 SET permissions_json = ?1,
                     authorization_revision = authorization_revision + 1,
                     updated_at = ?2
                 WHERE id = ?3",
                    params![
                        serde_json::to_string(&ordered).unwrap_or_else(|_| "[]".to_string()),
                        ts,
                        registration_id
                    ],
                )
                .map_err(|error| PluginError::storage(DbError::from(error)))?;
                Ok((
                    "Plugin permissions updated".to_string(),
                    json!({
                        "permissions": ordered,
                        "added": added,
                        "removed": removed,
                        "confirmed": confirmed,
                    }),
                ))
            },
        )?;
        self.package_detail(registration_id)
    }

    pub fn set_authorized_targets(
        &self,
        registration_id: &str,
        targets: &[AuthorizedTarget],
    ) -> Result<PluginPackageDetail, PluginError> {
        self.mutate_plugin(registration_id, "plugin_authorization_updated", |tx, row, manifest| {
            let contributions = row.contributions(manifest);
            let declared = declared_targets(&contributions);
            let mut normalized = Vec::new();
            for target in targets {
                let Some(declared_target) = declared.get(&target.slot_id) else {
                    return Err(PluginError::new(
                        PluginErrorCode::InvalidArgument,
                        format!("slot `{}` has no declared target", target.slot_id),
                    ));
                };
                for manifest_id in &target.manifest_ids {
                    if !declared_target.manifest_ids.contains(manifest_id) {
                        return Err(PluginError::new(
                            PluginErrorCode::InvalidArgument,
                            format!(
                                "target manifestId `{manifest_id}` exceeds the declared target for `{}`",
                                target.slot_id
                            ),
                        ));
                    }
                }
                for kind in &target.kinds {
                    if !declared_target.kinds.contains(kind) {
                        return Err(PluginError::new(
                            PluginErrorCode::InvalidArgument,
                            format!(
                                "target kind `{kind}` exceeds the declared target for `{}`",
                                target.slot_id
                            ),
                        ));
                    }
                }
                let normalized_target = AuthorizedTarget {
                    slot_id: target.slot_id.clone(),
                    manifest_ids: target.manifest_ids.clone(),
                    kinds: target.kinds.clone(),
                }
                .normalized();
                if !normalized_target.manifest_ids.is_empty() || !normalized_target.kinds.is_empty() {
                    normalized.push(normalized_target);
                }
            }
            normalized.sort_by(|a, b| a.slot_id.cmp(&b.slot_id));
            let ts = now_rfc3339();
            tx.execute(
                "UPDATE registered_scripts
                 SET authorized_targets_json = ?1,
                     authorization_revision = authorization_revision + 1,
                     updated_at = ?2
                 WHERE id = ?3",
                params![
                    serde_json::to_string(&normalized).unwrap_or_else(|_| "[]".to_string()),
                    ts,
                    registration_id
                ],
            )
            .map_err(|error| PluginError::storage(DbError::from(error)))?;
            Ok((
                "Plugin authorized targets updated".to_string(),
                json!({"authorizedTargets": normalized}),
            ))
        })?;
        self.package_detail(registration_id)
    }

    pub fn set_allowed_media_roots(
        &self,
        registration_id: &str,
        roots: &[String],
    ) -> Result<PluginPackageDetail, PluginError> {
        self.mutate_plugin(
            registration_id,
            "plugin_authorization_updated",
            |tx, row, manifest| {
                let mut normalized = Vec::new();
                for root in roots {
                    let trimmed = root.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    crate::protocol::path_resolver::validate_local_drive_absolute_path(trimmed)
                        .map_err(|error| {
                            PluginError::new(
                                PluginErrorCode::InvalidMediaRoot,
                                format!("`{trimmed}` is not a valid local absolute root: {error}"),
                            )
                        })?;
                    let canonical = fs::canonicalize(trimmed).map_err(|error| {
                        PluginError::new(
                            PluginErrorCode::InvalidMediaRoot,
                            format!("`{trimmed}` cannot be resolved: {error}"),
                        )
                    })?;
                    if !canonical.is_dir() {
                        return Err(PluginError::new(
                            PluginErrorCode::InvalidMediaRoot,
                            format!("`{trimmed}` is not a directory"),
                        ));
                    }
                    let text = canonical.to_string_lossy().into_owned();
                    if !normalized.contains(&text) {
                        normalized.push(text);
                    }
                }
                let ts = now_rfc3339();
                tx.execute(
                    "UPDATE registered_scripts
                 SET allowed_media_roots_json = ?1,
                     authorization_revision = authorization_revision + 1,
                     updated_at = ?2
                 WHERE id = ?3",
                    params![
                        serde_json::to_string(&normalized).unwrap_or_else(|_| "[]".to_string()),
                        ts,
                        registration_id
                    ],
                )
                .map_err(|error| PluginError::storage(DbError::from(error)))?;
                let _ = manifest;
                let _ = row;
                Ok((
                    "Plugin allowed media roots updated".to_string(),
                    json!({"allowedMediaRoots": normalized}),
                ))
            },
        )?;
        self.package_detail(registration_id)
    }

    pub fn set_dev_ui_url(
        &self,
        registration_id: &str,
        dev_ui_url: Option<&str>,
        gateway_port: u16,
    ) -> Result<PluginPackageDetail, PluginError> {
        let validated = match dev_ui_url.map(str::trim).filter(|value| !value.is_empty()) {
            Some(raw) => Some(validate_dev_ui_url(raw, gateway_port)?),
            None => None,
        };
        self.mutate_plugin(
            registration_id,
            "plugin_dev_ui_url_updated",
            |tx, _row, _manifest| {
                let ts = now_rfc3339();
                tx.execute(
                    "UPDATE registered_scripts SET dev_ui_url = ?1, updated_at = ?2 WHERE id = ?3",
                    params![validated, ts, registration_id],
                )
                .map_err(|error| PluginError::storage(DbError::from(error)))?;
                Ok((
                    "Plugin local dev server URL updated".to_string(),
                    json!({"devUiUrl": validated}),
                ))
            },
        )?;
        self.package_detail(registration_id)
    }

    pub fn set_action_concurrency_limit(
        &self,
        registration_id: &str,
        limit: Option<u8>,
    ) -> Result<PluginPackageDetail, PluginError> {
        if let Some(value) = limit {
            if !(1..=MAX_ACTION_CONCURRENCY).contains(&value) {
                return Err(PluginError::new(
                    PluginErrorCode::InvalidArgument,
                    format!("action concurrency limit must be within 1..=8, got {value}"),
                ));
            }
        }
        self.mutate_plugin(registration_id, "plugin_action_concurrency_updated", |tx, _row, _manifest| {
            let ts = now_rfc3339();
            tx.execute(
                "UPDATE registered_scripts SET action_concurrency_limit = ?1, updated_at = ?2 WHERE id = ?3",
                params![limit.map(i64::from), ts, registration_id],
            )
            .map_err(|error| PluginError::storage(DbError::from(error)))?;
            Ok((
                "Plugin action concurrency updated".to_string(),
                json!({"actionConcurrencyLimit": limit}),
            ))
        })?;
        self.package_detail(registration_id)
    }

    fn mutate_plugin(
        &self,
        registration_id: &str,
        activity_kind: &str,
        f: impl FnOnce(&Transaction<'_>, &PluginRow, &Manifest) -> Result<(String, Value), PluginError>,
    ) -> Result<(), PluginError> {
        let registration = RegistrationService::new(self.db);
        let mut captured: Option<PluginError> = None;
        let result = registration.write_txn(|tx| {
            let row = match load_row_conn(tx, registration_id) {
                Ok(Some(row)) if row.removed_at.is_none() => row,
                Ok(Some(_)) => {
                    let error = PluginError::new(
                        PluginErrorCode::RegistrationArchived,
                        format!("registration `{registration_id}` is archived"),
                    );
                    captured = Some(error.clone());
                    return Err(RegistrationError::new(
                        RegistrationErrorCode::RegistrationArchived,
                        error.message,
                    ));
                }
                Ok(None) => {
                    let error = PluginError::new(
                        PluginErrorCode::RegistrationNotFound,
                        format!("registration `{registration_id}` was not found"),
                    );
                    captured = Some(error.clone());
                    return Err(RegistrationError::new(
                        RegistrationErrorCode::RegistrationNotFound,
                        error.message,
                    ));
                }
                Err(error) => {
                    captured = Some(error.clone());
                    return Err(RegistrationError::new(
                        RegistrationErrorCode::Storage,
                        error.message,
                    ));
                }
            };
            let manifest = match row.manifest() {
                Ok(manifest) => manifest,
                Err(error) => {
                    captured = Some(error.clone());
                    return Err(RegistrationError::new(
                        RegistrationErrorCode::InvalidManifest,
                        error.message,
                    ));
                }
            };
            match f(tx, &row, &manifest) {
                Ok((message, payload)) => {
                    let ts = now_rfc3339();
                    if let Err(error) = insert_activity(
                        tx,
                        "plugin",
                        registration_id,
                        activity_kind,
                        &message,
                        Some(&payload),
                        &ts,
                    ) {
                        captured = Some(PluginError::new(
                            PluginErrorCode::Storage,
                            error.to_string(),
                        ));
                        return Err(RegistrationError::storage(error));
                    }
                    Ok(())
                }
                Err(error) => {
                    captured = Some(error.clone());
                    Err(RegistrationError::new(
                        RegistrationErrorCode::InvalidPolicy,
                        error.message,
                    ))
                }
            }
        });
        match result {
            Ok(()) => Ok(()),
            Err(error) => match captured {
                Some(error) => Err(error),
                None => Err(PluginError::from_registration(error)),
            },
        }
    }
}
