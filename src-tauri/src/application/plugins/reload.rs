use super::rows::{load_row_conn, require_live_row};
use super::slots::{declared_slot_ids, declared_targets};
use super::*;
use crate::application::plugin_kv::{self, PluginKvErrorCode};
use crate::application::registration_service::{
    insert_activity, now_rfc3339, RegistrationError, RegistrationErrorCode, RegistrationService,
};
use crate::infrastructure::db::DbError;
use crate::protocol::event_parser::ScriptKind;
use crate::protocol::manifest_loader::Manifest;
use rusqlite::params;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

// ---------------------------------------------------------------------------
// Authorization diff + atomic hot reload
// ---------------------------------------------------------------------------

fn command_signature(manifest: &Manifest) -> String {
    let entry = manifest.entry.as_ref().map(|entry| {
        json!({
            "executable": entry.executable,
            "args": entry.args,
            "workingDirectory": entry.working_directory,
        })
    });
    let actions: Vec<Value> = manifest
        .actions
        .iter()
        .map(|action| {
            json!({
                "id": action.id,
                "executable": action.executable,
                "args": action.args,
                "workingDirectory": action.working_directory,
            })
        })
        .collect();
    json!({"entry": entry, "actions": actions}).to_string()
}

fn target_set_diff(
    candidate: &SlotTargetView,
    old: Option<&SlotTargetView>,
) -> (SlotTargetView, bool) {
    let old_ids: BTreeSet<&String> = old
        .map(|value| value.manifest_ids.iter().collect())
        .unwrap_or_default();
    let old_kinds: BTreeSet<&String> = old
        .map(|value| value.kinds.iter().collect())
        .unwrap_or_default();
    let added_ids: Vec<String> = candidate
        .manifest_ids
        .iter()
        .filter(|id| !old_ids.contains(*id))
        .cloned()
        .collect();
    let added_kinds: Vec<String> = candidate
        .kinds
        .iter()
        .filter(|kind| !old_kinds.contains(*kind))
        .cloned()
        .collect();
    let expanded = !added_ids.is_empty() || !added_kinds.is_empty();
    (
        SlotTargetView {
            manifest_ids: added_ids,
            kinds: added_kinds,
        },
        expanded,
    )
}

fn declared_service_dependencies(manifest: &Manifest) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for dep in &manifest.service_dependencies {
        let canonical = json!({
            "manifestId": dep.manifest_id,
            "minVersion": dep.min_version,
            "maxVersionExclusive": dep.max_version_exclusive,
        })
        .to_string();
        map.insert(dep.manifest_id.clone(), canonical);
    }
    map
}

pub(crate) fn service_dependency_fingerprint(
    manifest_id: &str,
    min_version: Option<&str>,
    max_version_exclusive: Option<&str>,
) -> String {
    let canonical = json!({
        "manifestId": manifest_id,
        "minVersion": min_version,
        "maxVersionExclusive": max_version_exclusive,
    })
    .to_string();
    let digest = Sha256::digest(canonical.as_bytes());
    format!("sha256:{digest:x}")
}

fn compute_reload_diff(
    old_manifest: &Manifest,
    old_contributions: &ContributionsView,
    old_targets: &[AuthorizedTarget],
    new_manifest: &Manifest,
    new_contributions: &ContributionsView,
) -> AuthorizationDiff {
    let old_declared: BTreeSet<&String> = old_manifest.permissions.iter().collect();
    let new_declared: BTreeSet<&String> = new_manifest.permissions.iter().collect();
    let added_permissions = new_declared
        .difference(&old_declared)
        .map(|p| (*p).clone())
        .collect();
    let removed_permissions = old_declared
        .difference(&new_declared)
        .map(|p| (*p).clone())
        .collect();

    let mut added_slots = Vec::new();
    let mut removed_slots = Vec::new();
    for slot_kind in PluginSlotKind::all() {
        let old_ids: BTreeSet<String> = declared_slot_ids(old_contributions, slot_kind)
            .into_iter()
            .collect();
        let new_ids: BTreeSet<String> = declared_slot_ids(new_contributions, slot_kind)
            .into_iter()
            .collect();
        for id in new_ids.difference(&old_ids) {
            added_slots.push(SlotRef {
                slot: slot_kind,
                id: id.clone(),
            });
        }
        for id in old_ids.difference(&new_ids) {
            removed_slots.push(SlotRef {
                slot: slot_kind,
                id: id.clone(),
            });
        }
    }

    let old_actions: BTreeSet<String> = old_manifest.actions.iter().map(|a| a.id.clone()).collect();
    let new_actions: BTreeSet<String> = new_manifest.actions.iter().map(|a| a.id.clone()).collect();
    let added_actions = new_actions.difference(&old_actions).cloned().collect();
    let removed_actions = old_actions.difference(&new_actions).cloned().collect();

    let old_declared_targets = declared_targets(old_contributions);
    let new_declared_targets = declared_targets(new_contributions);
    let mut added_targets = Vec::new();
    let mut removed_targets = Vec::new();
    for (slot_id, candidate) in &new_declared_targets {
        let old = old_declared_targets.get(slot_id);
        let (added, expanded) = target_set_diff(candidate, old);
        if old.is_some() {
            if expanded {
                added_targets.push(
                    AuthorizedTarget {
                        slot_id: slot_id.clone(),
                        manifest_ids: added.manifest_ids,
                        kinds: added.kinds,
                    }
                    .normalized(),
                );
            }
        } else {
            added_targets.push(
                AuthorizedTarget {
                    slot_id: slot_id.clone(),
                    manifest_ids: candidate.manifest_ids.clone(),
                    kinds: candidate.kinds.clone(),
                }
                .normalized(),
            );
        }
    }
    for target in old_targets {
        if !new_declared_targets.contains_key(&target.slot_id) {
            removed_targets.push(target.clone());
        }
    }

    let old_deps = declared_service_dependencies(old_manifest);
    let new_deps = declared_service_dependencies(new_manifest);
    let added_service_dependencies = new_deps
        .keys()
        .filter(|id| !old_deps.contains_key(*id))
        .cloned()
        .collect();
    let removed_service_dependencies = old_deps
        .keys()
        .filter(|id| !new_deps.contains_key(*id))
        .cloned()
        .collect();

    AuthorizationDiff {
        added_permissions,
        removed_permissions,
        added_slots,
        removed_slots,
        added_actions,
        removed_actions,
        added_targets,
        removed_targets,
        added_service_dependencies,
        removed_service_dependencies,
    }
}

fn resolved_authorized_targets(
    new_contributions: &ContributionsView,
    old_targets: &[AuthorizedTarget],
    diff: &AuthorizationDiff,
    approvals: bool,
) -> Vec<AuthorizedTarget> {
    let new_declared = declared_targets(new_contributions);
    let mut resolved = Vec::new();
    for (slot_id, declared) in &new_declared {
        let existing = old_targets.iter().find(|target| &target.slot_id == slot_id);
        let expanded = diff
            .added_targets
            .iter()
            .find(|target| &target.slot_id == slot_id);
        let target = if approvals && expanded.is_some() {
            Some(AuthorizedTarget {
                slot_id: slot_id.clone(),
                manifest_ids: declared.manifest_ids.clone(),
                kinds: declared.kinds.clone(),
            })
        } else {
            existing.map(|existing| AuthorizedTarget {
                slot_id: slot_id.clone(),
                manifest_ids: existing
                    .manifest_ids
                    .iter()
                    .filter(|id| declared.manifest_ids.contains(*id))
                    .cloned()
                    .collect(),
                kinds: existing
                    .kinds
                    .iter()
                    .filter(|kind| declared.kinds.contains(*kind))
                    .cloned()
                    .collect(),
            })
        };
        if let Some(mut target) = target {
            target = target.normalized();
            if !target.manifest_ids.is_empty() || !target.kinds.is_empty() {
                resolved.push(target);
            }
        }
    }
    resolved.sort_by(|a, b| a.slot_id.cmp(&b.slot_id));
    resolved
}

fn merged_enabled_slots(old: &EnabledSlots, contributions: &ContributionsView) -> EnabledSlots {
    let mut merged = EnabledSlots::default();
    for kind in PluginSlotKind::all() {
        for id in declared_slot_ids(contributions, kind) {
            let enabled = old.is_enabled(kind, &id);
            // A newly declared slot defaults to enabled; retained slots keep
            // the user's explicit toggle.
            let enabled = if old.map(kind).contains_key(&id) {
                enabled
            } else {
                true
            };
            merged.map_mut(kind).insert(id, enabled);
        }
    }
    merged
}

fn merged_widget_order(old: &[String], contributions: &ContributionsView) -> Vec<String> {
    let declared: Vec<String> = contributions
        .dashboard_widgets
        .iter()
        .map(|slot| slot.id.clone())
        .collect();
    let mut order: Vec<String> = old
        .iter()
        .filter(|id| declared.contains(id))
        .cloned()
        .collect();
    for id in declared {
        if !order.contains(&id) {
            order.push(id);
        }
    }
    order
}

impl<'a> PluginHostService<'a> {
    fn mark_reload_failure(
        &self,
        registration_id: &str,
        update: FailureUpdate,
        activity_kind: &str,
        message: &str,
        payload: Value,
    ) -> Result<(), PluginError> {
        let registration = RegistrationService::new(self.db);
        let _ = registration.write_txn(|tx| {
            let Some(current) = load_row_conn(tx, registration_id).map_err(|error| {
                RegistrationError::new(RegistrationErrorCode::Storage, error.message)
            })?
            else {
                return Ok(());
            };
            if current.removed_at.is_some() {
                return Ok(());
            }
            let new_available = match update {
                FailureUpdate::KeepStatus => return Ok(()),
                FailureUpdate::UnavailableOnly => false,
                FailureUpdate::UnavailableAndUntrusted => false,
            };
            let new_trusted = match update {
                FailureUpdate::UnavailableAndUntrusted => false,
                _ => current.trusted,
            };
            if !current.available && current.trusted == new_trusted {
                return Ok(());
            }
            let ts = now_rfc3339();
            tx.execute(
                "UPDATE registered_scripts
                 SET available = ?1, trusted = ?2, updated_at = ?3
                 WHERE id = ?4 AND removed_at IS NULL",
                params![
                    i64::from(new_available),
                    i64::from(new_trusted),
                    ts,
                    registration_id
                ],
            )
            .map_err(|error| RegistrationError::storage(DbError::from(error)))?;
            insert_activity(
                tx,
                "plugin",
                registration_id,
                activity_kind,
                message,
                Some(&payload),
                &ts,
            )
            .map_err(RegistrationError::storage)?;
            Ok(())
        });
        Ok(())
    }

    pub fn reload_plugin(
        &self,
        request: &PluginReloadRequest,
    ) -> Result<PluginReloadOutcome, PluginError> {
        let registration_id = request.registration_id.as_str();
        let row = require_live_row(self.db, registration_id)?;
        let old_manifest = row.manifest()?;
        let old_contributions = row.contributions(&old_manifest);
        let old_permissions = row.permissions(&old_manifest);
        let old_enabled = row.enabled_slots(&old_manifest);
        let old_widgets = row.widget_order(&old_manifest);
        let old_targets = row.authorized_targets(&old_manifest);
        let old_kind = row.kind_enum()?;

        let registration = RegistrationService::new(self.db);
        let prepared = match registration.prepare_candidate(Path::new(&row.path)) {
            Ok(prepared) => prepared,
            Err(error) => {
                let activity_kind = if error.code == RegistrationErrorCode::InvalidDirectory {
                    "registration_unavailable"
                } else {
                    "registration_validation_failed"
                };
                let _ = self.mark_reload_failure(
                    registration_id,
                    FailureUpdate::UnavailableOnly,
                    activity_kind,
                    &format!("Plugin validation failed: {}", error.message),
                    json!({
                        "manifestId": row.manifest_id,
                        "errorCode": format!("{:?}", error.code),
                        "message": error.message,
                    }),
                );
                return Err(PluginError::from_registration(error));
            }
        };
        let manifest = &prepared.manifest;

        let identity_changed = manifest.id != row.manifest_id
            || manifest.kind != old_kind
            || row.manifest_json.as_deref().is_some_and(|raw| {
                serde_json::from_str::<Value>(raw)
                    .ok()
                    .and_then(|v| {
                        v.get("protocolVersion")
                            .and_then(Value::as_str)
                            .map(protocol_major)
                    })
                    .is_some_and(|old_major| old_major != manifest.protocol_version.major)
            });
        if identity_changed {
            let _ = self.mark_reload_failure(
                registration_id,
                FailureUpdate::UnavailableAndUntrusted,
                "registration_identity_changed",
                "Package identity/kind/major protocol changed; in-place upgrade is forbidden",
                json!({
                    "manifestId": row.manifest_id,
                    "candidateManifestId": manifest.id,
                    "kind": row.kind,
                    "candidateKind": prefixed_kind(manifest.kind),
                }),
            );
            return Err(PluginError::new(
                PluginErrorCode::IdentityChanged,
                format!(
                    "package identity changed from `{}` ({}) to `{}` ({})",
                    row.manifest_id,
                    row.kind,
                    manifest.id,
                    prefixed_kind(manifest.kind)
                ),
            ));
        }

        let old_command = command_signature(&old_manifest);
        let new_command = command_signature(manifest);
        let command_changed = old_command != new_command;
        let path_changed = prepared.canonical_path != row.path;
        let trust_required = command_changed || path_changed;
        if trust_required && !request.trust_confirmed {
            let _ = self.mark_reload_failure(
                registration_id,
                FailureUpdate::UnavailableAndUntrusted,
                "registration_trust_required",
                "Package entry/action command or location changed; trust confirmation required",
                json!({
                    "manifestId": row.manifest_id,
                    "commandChanged": command_changed,
                    "pathChanged": path_changed,
                }),
            );
            return Err(PluginError::new(
                PluginErrorCode::TrustRequired,
                "package entry/action command or location changed; re-confirm code trust",
            ));
        }

        let new_contributions = ContributionsView::from_manifest(manifest);
        let diff = compute_reload_diff(
            &old_manifest,
            &old_contributions,
            &old_targets,
            manifest,
            &new_contributions,
        );
        if diff.requires_confirmation() && !request.approve_authorization_changes {
            return Err(PluginError::new(
                PluginErrorCode::AuthorizationConfirmationRequired,
                "reload expands plugin permissions or cross-registration targets; confirm the authorization diff",
            )
            .with_detail(serde_json::to_value(&diff).unwrap_or(Value::Null)));
        }

        if old_kind == ScriptKind::Plugin {
            let active: i64 = self
                .db
                .read_json(
                    "SELECT COUNT(*) AS n FROM plugin_action_runs
                     WHERE registration_id = ?1 AND state = 'running'",
                    &[&registration_id],
                )
                .map_err(PluginError::storage)?
                .first()
                .and_then(|row| row.get("n"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if active > 0 {
                return Err(PluginError::new(
                    PluginErrorCode::ActiveRuns,
                    format!(
                        "plugin has {active} active action run(s); wait for them to finish before reloading"
                    ),
                )
                .with_detail(json!({"activeRuns": active})));
            }
        }

        let new_permissions: Vec<String> = manifest
            .permissions
            .iter()
            .filter(|permission| {
                old_permissions.contains(permission)
                    || (request.approve_authorization_changes
                        && diff.added_permissions.contains(permission))
            })
            .cloned()
            .collect();
        let new_enabled = merged_enabled_slots(&old_enabled, &new_contributions);
        let new_widgets = merged_widget_order(&old_widgets, &new_contributions);
        let new_targets = resolved_authorized_targets(
            &new_contributions,
            &old_targets,
            &diff,
            request.approve_authorization_changes,
        );
        let permissions_changed = new_permissions != old_permissions;
        let targets_changed = new_targets != old_targets;
        let authorization_changed = permissions_changed || targets_changed;

        let contributions_json = manifest.contributions.as_ref().map(|_| {
            serde_json::to_string(&new_contributions).unwrap_or_else(|_| "{}".to_string())
        });
        let enabled_slots_json = serde_json::to_string(&new_enabled).unwrap_or_default();
        let widget_order_json = serde_json::to_string(&new_widgets).unwrap_or_default();
        let authorized_targets_json = serde_json::to_string(&new_targets).unwrap_or_default();
        let permissions_json =
            serde_json::to_string(&new_permissions).unwrap_or_else(|_| "[]".to_string());

        let content_changed = row.manifest_json.as_deref() != Some(prepared.snapshot.as_str())
            || row.package_fingerprint.as_deref() != Some(prepared.fingerprint.as_str());
        let metadata_changed = content_changed
            || row.negotiation_summary.as_deref() != Some(prepared.negotiation_summary.as_str())
            || row.version.as_deref() != Some(manifest.version.as_str())
            || row.contributions_json != contributions_json
            || row.enabled_slots_json.as_deref() != Some(enabled_slots_json.as_str())
            || row.widget_order_json.as_deref() != Some(widget_order_json.as_str())
            || row.authorized_targets_json.as_deref() != Some(authorized_targets_json.as_str())
            || row.permissions_json.as_deref() != Some(permissions_json.as_str())
            || row.path != prepared.canonical_path
            || !row.trusted
            || !row.available;

        let storage_declared = manifest
            .permissions
            .iter()
            .any(|permission| permission == "storage");
        let target_kv =
            storage_declared.then(|| manifest.storage_version.map(i64::from).unwrap_or(1));
        let kv_migration = target_kv
            .filter(|target| *target != row.kv_version)
            .map(|to_version| KvMigrationPlan {
                from_version: row.kv_version,
                to_version,
                downgrade: to_version < row.kv_version,
                requires_clear: to_version < row.kv_version,
            });
        if let Some(plan) = &kv_migration {
            if plan.downgrade && !request.clear_kv_on_downgrade {
                return Err(PluginError::from_kv(PluginKvError::new(
                    PluginKvErrorCode::DowngradeRequiresClear,
                    format!(
                        "KV version downgrade {} -> {} requires explicit confirmation to clear plugin storage",
                        plan.from_version, plan.to_version
                    ),
                ))
                .with_detail(serde_json::to_value(plan).unwrap_or(Value::Null)));
            }
        }

        let prepared_snapshot = prepared.snapshot.clone();
        let prepared_fingerprint = prepared.fingerprint.clone();
        let prepared_negotiation = prepared.negotiation_summary.clone();
        let prepared_path = prepared.canonical_path.clone();
        let manifest_id = manifest.id.clone();
        let version = manifest.version.clone();
        let protocol_major = manifest.protocol_version.major as i64;
        let migrations = manifest.storage_migrations.clone();
        let clear_kv = request.clear_kv_on_downgrade;

        let mut captured: Option<PluginError> = None;
        let mut captured_kv: Option<PluginKvError> = None;
        let mut removed_bindings = 0usize;
        let mut final_generation = row.package_generation;
        let mut final_kv_version = row.kv_version;
        let mut final_authorization_revision = row.authorization_revision;
        let mut reloaded = false;

        if metadata_changed || kv_migration.is_some() {
            let result = registration.write_txn(|tx| {
                let current = match load_row_conn(tx, registration_id) {
                    Ok(Some(current)) if current.removed_at.is_none() => current,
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
                if current.authorization_revision != row.authorization_revision
                    || current.package_generation != row.package_generation
                    || current.manifest_json != row.manifest_json
                    || current.package_fingerprint != row.package_fingerprint
                {
                    let error = PluginError::new(
                        PluginErrorCode::Conflict,
                        "registration changed concurrently; re-run reload validation",
                    );
                    captured = Some(error.clone());
                    return Err(RegistrationError::new(
                        RegistrationErrorCode::InvalidPolicy,
                        error.message,
                    ));
                }
                if old_kind == ScriptKind::Plugin {
                    let active: i64 = tx
                        .query_row(
                            "SELECT COUNT(*) FROM plugin_action_runs
                             WHERE registration_id = ?1 AND state = 'running'",
                            params![registration_id],
                            |row| row.get(0),
                        )
                        .map_err(|error| {
                            RegistrationError::new(
                                RegistrationErrorCode::Storage,
                                error.to_string(),
                            )
                        })?;
                    if active > 0 {
                        let error = PluginError::new(
                            PluginErrorCode::ActiveRuns,
                            format!(
                                "plugin has {active} active action run(s); wait for them to finish before reloading"
                            ),
                        );
                        captured = Some(error.clone());
                        return Err(RegistrationError::new(
                            RegistrationErrorCode::ActiveRuns,
                            error.message,
                        ));
                    }
                }

                // Remove service bindings whose declaration changed or vanished.
                let bindings: Vec<(String, String, Option<String>)> = {
                    let mut stmt = tx
                        .prepare(
                            "SELECT id, service_manifest_id, declared_fingerprint
                             FROM service_bindings WHERE plugin_registration_id = ?1",
                        )
                        .map_err(|error| {
                            RegistrationError::new(
                                RegistrationErrorCode::Storage,
                                error.to_string(),
                            )
                        })?;
                    let rows = stmt
                        .query_map(params![registration_id], |row| {
                            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                        })
                        .map_err(|error| {
                            RegistrationError::new(
                                RegistrationErrorCode::Storage,
                                error.to_string(),
                            )
                        })?;
                    rows.collect::<Result<Vec<_>, _>>().map_err(|error| {
                        RegistrationError::new(
                            RegistrationErrorCode::Storage,
                            error.to_string(),
                        )
                    })?
                };
                for (binding_id, service_manifest_id, binding_fingerprint) in bindings {
                    let keep = manifest
                        .service_dependencies
                        .iter()
                        .find(|dep| dep.manifest_id == service_manifest_id)
                        .is_some_and(|dep| {
                            let expected = service_dependency_fingerprint(
                                &dep.manifest_id,
                                dep.min_version.as_deref(),
                                dep.max_version_exclusive.as_deref(),
                            );
                            binding_fingerprint.as_deref() == Some(expected.as_str())
                        });
                    if !keep {
                        tx.execute(
                            "DELETE FROM service_bindings WHERE id = ?1",
                            params![binding_id],
                        )
                        .map_err(|error| {
                            RegistrationError::new(
                                RegistrationErrorCode::Storage,
                                error.to_string(),
                            )
                        })?;
                        removed_bindings += 1;
                    }
                }

                let new_kv_version = match target_kv {
                    Some(target) => match plugin_kv::apply_migrations_tx(
                        tx,
                        registration_id,
                        current.kv_version,
                        target,
                        &migrations,
                        clear_kv,
                    ) {
                        Ok(version) => version,
                        Err(error) => {
                            captured_kv = Some(error.clone());
                            return Err(RegistrationError::new(
                                RegistrationErrorCode::Storage,
                                error.message,
                            ));
                        }
                    },
                    None => current.kv_version,
                };

                let ts = now_rfc3339();
                let generation = current.package_generation + i64::from(content_changed);
                let authorization_revision =
                    current.authorization_revision + i64::from(authorization_changed);
                tx.execute(
                    "UPDATE registered_scripts
                     SET path = ?1, version = ?2, protocol_version = ?3, manifest_json = ?4,
                         trusted = 1, available = 1, package_generation = ?5,
                         package_fingerprint = ?6, negotiation_summary = ?7,
                         kv_version = ?8, contributions_json = ?9, permissions_json = ?10,
                         enabled_slots_json = ?11, widget_order_json = ?12,
                         authorized_targets_json = ?13, authorization_revision = ?14,
                         updated_at = ?15
                     WHERE id = ?16 AND removed_at IS NULL",
                    params![
                        prepared_path,
                        version,
                        protocol_major,
                        prepared_snapshot,
                        generation,
                        prepared_fingerprint,
                        prepared_negotiation,
                        new_kv_version,
                        contributions_json,
                        permissions_json,
                        enabled_slots_json,
                        widget_order_json,
                        authorized_targets_json,
                        authorization_revision,
                        ts,
                        registration_id,
                    ],
                )
                .map_err(|error| {
                    RegistrationError::new(RegistrationErrorCode::Storage, error.to_string())
                })?;

                let activity_kind = if content_changed {
                    "plugin_reloaded"
                } else if !current.trusted {
                    "plugin_trust_confirmed"
                } else {
                    "plugin_available"
                };
                let payload = json!({
                    "manifestId": manifest_id,
                    "version": version,
                    "generation": generation,
                    "previousGeneration": current.package_generation,
                    "kvVersion": new_kv_version,
                    "authorizationRevision": authorization_revision,
                    "authorizationDiff": diff,
                    "removedServiceBindings": removed_bindings,
                    "trustConfirmed": request.trust_confirmed,
                    "approvedAuthorizationChanges": request.approve_authorization_changes,
                });
                insert_activity(
                    tx,
                    "plugin",
                    registration_id,
                    activity_kind,
                    &format!("Plugin reloaded: {manifest_id}"),
                    Some(&payload),
                    &ts,
                )
                .map_err(RegistrationError::storage)?;
                final_generation = generation;
                final_kv_version = new_kv_version;
                final_authorization_revision = authorization_revision;
                reloaded = true;
                Ok(())
            });
            if let Err(error) = result {
                if let Some(kv_error) = captured_kv {
                    return Err(PluginError::from_kv(kv_error));
                }
                return Err(match captured {
                    Some(error) => error,
                    None => PluginError::from_registration(error),
                });
            }
        }

        let themes = self.package_detail(registration_id)?.themes;
        let warnings = themes
            .iter()
            .flat_map(|theme| {
                theme
                    .diagnostics
                    .warnings
                    .iter()
                    .map(move |warning| format!("{}: {warning}", theme.id))
            })
            .collect();
        Ok(PluginReloadOutcome {
            registration_id: registration_id.to_string(),
            manifest_id,
            version: Some(version),
            package_generation: final_generation,
            kv_version: final_kv_version,
            authorization_revision: final_authorization_revision,
            authorization_diff: diff,
            permissions: new_permissions,
            enabled_slots: new_enabled,
            authorized_targets: new_targets,
            kv_migration,
            removed_service_bindings: removed_bindings,
            warnings,
            reloaded,
        })
    }
}

enum FailureUpdate {
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    KeepStatus,
    UnavailableOnly,
    UnavailableAndUntrusted,
}

fn protocol_major(raw: &str) -> u32 {
    raw.split('.')
        .next()
        .and_then(|part| part.parse::<u32>().ok())
        .unwrap_or(0)
}

fn prefixed_kind(kind: ScriptKind) -> &'static str {
    match kind {
        ScriptKind::Task => "task",
        ScriptKind::Service => "service",
        ScriptKind::Plugin => "plugin",
    }
}
