use super::*;
pub(crate) fn live_registration_id_tx(
    tx: &Transaction<'_>,
    manifest_id: &str,
) -> Result<Option<String>, ConfigError> {
    tx.query_row(
        "SELECT id FROM registered_scripts
         WHERE manifest_id = ?1 AND removed_at IS NULL
         ORDER BY created_at, id LIMIT 1",
        params![manifest_id],
        |row| row.get(0),
    )
    .optional()
    .map_err(|error| ConfigError::storage(error.to_string()))
}

pub(crate) fn insert_registration_tx(
    tx: &Transaction<'_>,
    package: &PackageData,
    registration: &ParsedRegistration,
    auto_start: bool,
    ts: &str,
) -> Result<(), ConfigError> {
    if let Some(conflict) = conflict_by_path_tx(tx, &package.canonical_path, None)? {
        return Err(ConfigError::conflict(
            "path_conflict",
            format!(
                "canonical directory `{}` is already registered as `{}`",
                package.canonical_path, conflict
            ),
        ));
    }
    if let Some(conflict) = conflict_by_manifest_id_tx(tx, &registration.manifest_id, None)? {
        return Err(ConfigError::conflict(
            "manifest_id_conflict",
            format!(
                "manifest ID `{}` is already registered as `{}`",
                registration.manifest_id, conflict
            ),
        ));
    }
    let columns = new_registration_columns(registration, &package.manifest)?;
    let id = uuid::Uuid::now_v7().to_string();
    tx.execute(
        "INSERT INTO registered_scripts
             (id, path, manifest_id, name, version, kind, protocol_version,
              manifest_json, trusted, auto_start, available, package_generation,
              package_fingerprint, negotiation_summary, authorization_revision,
              kv_version, contributions_json, permissions_json, enabled_slots_json,
              widget_order_json, authorized_targets_json, allowed_media_roots_json,
              dev_ui_url, action_concurrency_limit, removed_at, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, ?9, 1, 1, ?10, ?11, 0, ?12,
                 ?13, ?14, ?15, ?16, ?17, ?18, ?19, NULL, NULL, ?20, ?20)",
        params![
            id,
            package.canonical_path,
            registration.manifest_id,
            registration.display_name,
            package.version,
            kind_str(package.kind),
            package.protocol_major,
            package.manifest_json,
            bool_i64(auto_start),
            package.package_fingerprint,
            package.negotiation_summary,
            columns.kv_version,
            columns.contributions_json,
            columns.permissions_json,
            columns.enabled_slots_json,
            columns.widget_order_json,
            columns.authorized_targets_json,
            columns.allowed_media_roots_json,
            columns.dev_ui_url,
            ts,
        ],
    )
    .map_err(|error| ConfigError::storage(error.to_string()))?;
    write_definition_tx(tx, &id, registration, Some(&registration.display_name), ts)?;
    write_schedule_tx(tx, &id, registration)?;
    sync_ai_policy_tx(tx, &id, registration.ai_policy.as_ref(), ts)?;
    Ok(())
}

pub(crate) fn apply_policy_update_tx(
    tx: &Transaction<'_>,
    registration_id: &str,
    manifest_json: &str,
    registration: &ParsedRegistration,
    auto_start: bool,
    ts: &str,
) -> Result<(), ConfigError> {
    let existing: Option<(String, String)> = tx
        .query_row(
            "SELECT id, kind FROM registered_scripts WHERE id = ?1 AND removed_at IS NULL",
            params![registration_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(|error| ConfigError::storage(error.to_string()))?;
    let Some((_, kind)) = existing else {
        return Err(ConfigError::conflict(
            "preview_stale",
            "registration disappeared before apply",
        ));
    };
    if kind != kind_str(registration.kind) {
        return Err(ConfigError::conflict(
            "preview_stale",
            "registration kind changed before apply",
        ));
    }
    let manifest = parse_manifest_bytes(manifest_json.as_bytes()).map_err(|error| {
        ConfigError::storage(format!(
            "invalid local package manifest snapshot: {}",
            error.message
        ))
    })?;
    validate_registration_config(registration, &manifest)?;
    write_definition_tx(tx, registration_id, registration, None, ts)?;
    tx.execute(
        "UPDATE registered_scripts SET auto_start = ?1, updated_at = ?2 WHERE id = ?3",
        params![bool_i64(auto_start), ts, registration_id],
    )
    .map_err(|error| ConfigError::storage(error.to_string()))?;
    let partial = desired_partial_columns(registration, &manifest)?;
    apply_partial_columns_tx(tx, registration_id, &partial, ts)?;
    sync_ai_policy_tx(tx, registration_id, registration.ai_policy.as_ref(), ts)?;
    if registration.schedule.is_some() {
        write_schedule_tx(tx, registration_id, registration)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn relocate_existing_tx(
    tx: &Transaction<'_>,
    registration_id: &str,
    package_generation: i64,
    package: &PackageData,
    registration: &ParsedRegistration,
    auto_start: bool,
    ts: &str,
) -> Result<(), ConfigError> {
    if let Some(conflict) =
        conflict_by_path_tx(tx, &package.canonical_path, Some(registration_id))?
    {
        return Err(ConfigError::conflict(
            "path_conflict",
            format!(
                "canonical directory `{}` is already registered as `{}`",
                package.canonical_path, conflict
            ),
        ));
    }
    if let Some(conflict) =
        conflict_by_manifest_id_tx(tx, &registration.manifest_id, Some(registration_id))?
    {
        return Err(ConfigError::conflict(
            "manifest_id_conflict",
            format!(
                "manifest ID `{}` is already registered as `{}`",
                registration.manifest_id, conflict
            ),
        ));
    }
    let columns = new_registration_columns(registration, &package.manifest)?;
    let generation = package_generation + 1;
    tx.execute(
        "UPDATE registered_scripts
         SET path = ?1, name = ?2, version = ?3, protocol_version = ?4, manifest_json = ?5,
             trusted = 1, auto_start = ?6, available = 1, package_generation = ?7,
             package_fingerprint = ?8, negotiation_summary = ?9,
             contributions_json = ?10, permissions_json = ?11, enabled_slots_json = ?12,
             widget_order_json = ?13, authorized_targets_json = ?14,
             allowed_media_roots_json = ?15, updated_at = ?16
         WHERE id = ?17 AND removed_at IS NULL",
        params![
            package.canonical_path,
            registration.display_name,
            package.version,
            package.protocol_major,
            package.manifest_json,
            bool_i64(auto_start),
            generation,
            package.package_fingerprint,
            package.negotiation_summary,
            columns.contributions_json,
            columns.permissions_json,
            columns.enabled_slots_json,
            columns.widget_order_json,
            columns.authorized_targets_json,
            columns.allowed_media_roots_json,
            ts,
            registration_id,
        ],
    )
    .map_err(|error| ConfigError::storage(error.to_string()))?;
    write_definition_tx(
        tx,
        registration_id,
        registration,
        Some(&registration.display_name),
        ts,
    )?;
    write_schedule_tx(tx, registration_id, registration)?;
    sync_ai_policy_tx(tx, registration_id, registration.ai_policy.as_ref(), ts)?;
    Ok(())
}

pub(crate) fn write_definition_tx(
    tx: &Transaction<'_>,
    registration_id: &str,
    registration: &ParsedRegistration,
    display_name_override: Option<&str>,
    ts: &str,
) -> Result<(), ConfigError> {
    let fallback_name: String = tx
        .query_row(
            "SELECT name FROM registered_scripts WHERE id = ?1",
            params![registration_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| ConfigError::storage(error.to_string()))?
        .unwrap_or_else(|| registration.display_name.clone());
    let display_name = display_name_override.unwrap_or(&fallback_name);
    let definition_id = uuid::Uuid::now_v7().to_string();
    match registration.kind {
        ScriptKind::Task => {
            let policy = registration.task_policy.clone().unwrap_or_default();
            let has_existing: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM task_definitions WHERE registration_id = ?1)",
                    params![registration_id],
                    |row| row.get(0),
                )
                .map_err(|error| ConfigError::storage(error.to_string()))?;
            if has_existing {
                if display_name_override.is_some() {
                    tx.execute(
                        "UPDATE task_definitions
                         SET display_name = ?1, timeout_seconds = ?2, max_retries = ?3,
                             retry_interval_seconds = ?4, stop_grace_seconds = ?5,
                             overlap_policy = ?6, max_parallel_executions = ?7, updated_at = ?8
                         WHERE registration_id = ?9",
                        params![
                            display_name,
                            policy.timeout_seconds.map(|v| v as i64),
                            policy.max_retries as i64,
                            policy.retry_interval_seconds as i64,
                            policy.stop_grace_seconds as i64,
                            overlap_policy_str(policy.overlap_policy),
                            policy.max_parallel_executions as i64,
                            ts,
                            registration_id,
                        ],
                    )
                    .map_err(|error| ConfigError::storage(error.to_string()))?;
                } else {
                    tx.execute(
                        "UPDATE task_definitions
                         SET timeout_seconds = ?1, max_retries = ?2,
                             retry_interval_seconds = ?3, stop_grace_seconds = ?4,
                             overlap_policy = ?5, max_parallel_executions = ?6, updated_at = ?7
                         WHERE registration_id = ?8",
                        params![
                            policy.timeout_seconds.map(|v| v as i64),
                            policy.max_retries as i64,
                            policy.retry_interval_seconds as i64,
                            policy.stop_grace_seconds as i64,
                            overlap_policy_str(policy.overlap_policy),
                            policy.max_parallel_executions as i64,
                            ts,
                            registration_id,
                        ],
                    )
                    .map_err(|error| ConfigError::storage(error.to_string()))?;
                }
            } else {
                tx.execute(
                    "INSERT INTO task_definitions
                         (id, registration_id, display_name, timeout_seconds, max_retries,
                          retry_interval_seconds, stop_grace_seconds, overlap_policy,
                          max_parallel_executions, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
                    params![
                        definition_id,
                        registration_id,
                        display_name,
                        policy.timeout_seconds.map(|v| v as i64),
                        policy.max_retries as i64,
                        policy.retry_interval_seconds as i64,
                        policy.stop_grace_seconds as i64,
                        overlap_policy_str(policy.overlap_policy),
                        policy.max_parallel_executions as i64,
                        ts,
                    ],
                )
                .map_err(|error| ConfigError::storage(error.to_string()))?;
            }
        }
        ScriptKind::Service => {
            let policy = registration.service_policy.clone().unwrap_or_default();
            let backoff = serde_json::to_string(&policy.restart_backoff_seconds)
                .unwrap_or_else(|_| "[]".to_string());
            let has_existing: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM service_definitions WHERE registration_id = ?1)",
                    params![registration_id],
                    |row| row.get(0),
                )
                .map_err(|error| ConfigError::storage(error.to_string()))?;
            if has_existing {
                if display_name_override.is_some() {
                    tx.execute(
                        "UPDATE service_definitions
                         SET display_name = ?1, ready_timeout_seconds = ?2, max_restarts = ?3,
                             auto_restart_enabled = ?4, restart_backoff_seconds_json = ?5,
                             stable_reset_seconds = ?6, stop_grace_seconds = ?7, updated_at = ?8
                         WHERE registration_id = ?9",
                        params![
                            display_name,
                            policy.ready_timeout_seconds as i64,
                            policy.max_restarts as i64,
                            bool_i64(policy.auto_restart_enabled),
                            backoff,
                            policy.stable_reset_seconds as i64,
                            policy.stop_grace_seconds as i64,
                            ts,
                            registration_id,
                        ],
                    )
                    .map_err(|error| ConfigError::storage(error.to_string()))?;
                } else {
                    tx.execute(
                        "UPDATE service_definitions
                         SET ready_timeout_seconds = ?1, max_restarts = ?2,
                             auto_restart_enabled = ?3, restart_backoff_seconds_json = ?4,
                             stable_reset_seconds = ?5, stop_grace_seconds = ?6, updated_at = ?7
                         WHERE registration_id = ?8",
                        params![
                            policy.ready_timeout_seconds as i64,
                            policy.max_restarts as i64,
                            bool_i64(policy.auto_restart_enabled),
                            backoff,
                            policy.stable_reset_seconds as i64,
                            policy.stop_grace_seconds as i64,
                            ts,
                            registration_id,
                        ],
                    )
                    .map_err(|error| ConfigError::storage(error.to_string()))?;
                }
            } else {
                tx.execute(
                    "INSERT INTO service_definitions
                         (id, registration_id, display_name, ready_timeout_seconds,
                          max_restarts, auto_restart_enabled, restart_backoff_seconds_json,
                          stable_reset_seconds, stop_grace_seconds, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
                    params![
                        definition_id,
                        registration_id,
                        display_name,
                        policy.ready_timeout_seconds as i64,
                        policy.max_restarts as i64,
                        bool_i64(policy.auto_restart_enabled),
                        backoff,
                        policy.stable_reset_seconds as i64,
                        policy.stop_grace_seconds as i64,
                        ts,
                    ],
                )
                .map_err(|error| ConfigError::storage(error.to_string()))?;
            }
        }
        ScriptKind::Plugin => {}
    }
    Ok(())
}

pub(crate) fn write_schedule_tx(
    tx: &Transaction<'_>,
    registration_id: &str,
    registration: &ParsedRegistration,
) -> Result<(), ConfigError> {
    if registration.kind != ScriptKind::Task {
        return Ok(());
    }
    let task_id: Option<String> = tx
        .query_row(
            "SELECT id FROM task_definitions WHERE registration_id = ?1 ORDER BY created_at DESC, rowid DESC LIMIT 1",
            params![registration_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| ConfigError::storage(error.to_string()))?;
    let Some(task_id) = task_id else {
        return Ok(());
    };
    let scheduled_inputs_json = match &registration.scheduled_inputs {
        Some(map) => Some(
            serde_json::to_string(&Value::Object(map.clone()))
                .map_err(|error| ConfigError::storage(format!("serialize scheduled inputs: {error}")))?,
        ),
        None => None,
    };
    match &registration.schedule {
        Some((spec, enabled)) => {
            let spec_json = serde_json::to_string(spec)
                .map_err(|error| ConfigError::storage(format!("serialize schedule: {error}")))?;
            let ts = now_rfc3339();
            let updated = tx
                .execute(
                    "UPDATE schedules
                     SET spec_json = ?1, enabled = ?2, scheduled_inputs_json = ?3,
                         next_occurrence_utc = NULL, updated_at = ?4
                     WHERE task_id = ?5",
                    params![
                        spec_json,
                        bool_i64(*enabled),
                        scheduled_inputs_json.as_deref(),
                        ts,
                        task_id
                    ],
                )
                .map_err(|error| ConfigError::storage(error.to_string()))?;
            if updated == 0 {
                tx.execute(
                    "INSERT INTO schedules
                         (id, task_id, spec_json, enabled, scheduled_inputs_json,
                          created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
                    params![
                        uuid::Uuid::now_v7().to_string(),
                        task_id,
                        spec_json,
                        bool_i64(*enabled),
                        scheduled_inputs_json.as_deref(),
                        ts
                    ],
                )
                .map_err(|error| ConfigError::storage(error.to_string()))?;
            }
        }
        None => {
            tx.execute("DELETE FROM schedules WHERE task_id = ?1", params![task_id])
                .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    Ok(())
}

pub(crate) fn conflict_by_path_tx(
    tx: &Transaction<'_>,
    path: &str,
    exclude_id: Option<&str>,
) -> Result<Option<String>, ConfigError> {
    let rows = {
        let mut stmt = tx
            .prepare(
                "SELECT id FROM registered_scripts
                 WHERE removed_at IS NULL AND path = ?1
                   AND (?2 IS NULL OR id <> ?2)
                 ORDER BY created_at, id LIMIT 1",
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mut mapped = stmt
            .query_map(params![path, exclude_id], |row| row.get::<_, String>(0))
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mut out = Vec::new();
        for row in mapped.by_ref() {
            out.push(row.map_err(|error| ConfigError::storage(error.to_string()))?);
        }
        out
    };
    Ok(rows.into_iter().next())
}

pub(crate) fn conflict_by_manifest_id_tx(
    tx: &Transaction<'_>,
    manifest_id: &str,
    exclude_id: Option<&str>,
) -> Result<Option<String>, ConfigError> {
    let rows = {
        let mut stmt = tx
            .prepare(
                "SELECT id FROM registered_scripts
                 WHERE removed_at IS NULL AND manifest_id = ?1
                   AND (?2 IS NULL OR id <> ?2)
                 ORDER BY created_at, id LIMIT 1",
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mut mapped = stmt
            .query_map(params![manifest_id, exclude_id], |row| row.get::<_, String>(0))
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mut out = Vec::new();
        for row in mapped.by_ref() {
            out.push(row.map_err(|error| ConfigError::storage(error.to_string()))?);
        }
        out
    };
    Ok(rows.into_iter().next())
}

// ---------------------------------------------------------------------------
// Free helpers
// ---------------------------------------------------------------------------

