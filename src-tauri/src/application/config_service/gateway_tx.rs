use super::*;
pub(crate) fn sync_ai_policy_tx(
    tx: &Transaction<'_>,
    registration_id: &str,
    policy: Option<&ExportAiPolicy>,
    ts: &str,
) -> Result<(), ConfigError> {
    match policy {
        Some(policy) => {
            let models_json = serde_json::to_string(&policy.allowed_models)
                .map_err(|error| ConfigError::storage(error.to_string()))?;
            tx.execute(
                "INSERT INTO script_ai_policies
                     (registration_id, enabled, default_model, allowed_models_json,
                      max_concurrent_streams, rpm_limit, daily_request_limit,
                      daily_token_limit, max_tokens_per_request, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)
                 ON CONFLICT(registration_id) DO UPDATE SET
                     enabled = excluded.enabled,
                     default_model = excluded.default_model,
                     allowed_models_json = excluded.allowed_models_json,
                     max_concurrent_streams = excluded.max_concurrent_streams,
                     rpm_limit = excluded.rpm_limit,
                     daily_request_limit = excluded.daily_request_limit,
                     daily_token_limit = excluded.daily_token_limit,
                     max_tokens_per_request = excluded.max_tokens_per_request,
                     updated_at = excluded.updated_at",
                params![
                    registration_id,
                    bool_i64(policy.enabled),
                    policy.default_model.as_deref(),
                    models_json,
                    policy.max_concurrent_streams as i64,
                    policy.rpm_limit as i64,
                    policy.daily_request_limit as i64,
                    policy.daily_token_limit as i64,
                    policy.max_tokens_per_request as i64,
                    ts,
                ],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
        None => {
            tx.execute(
                "DELETE FROM script_ai_policies WHERE registration_id = ?1",
                params![registration_id],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    Ok(())
}


pub(crate) fn replace_registration_grants_tx(
    tx: &Transaction<'_>,
    registration_id: &str,
    grants: &[ExportGrant],
    ts: &str,
) -> Result<(), ConfigError> {
    tx.execute(
        "DELETE FROM caller_script_permissions WHERE registration_id = ?1",
        params![registration_id],
    )
    .map_err(|error| ConfigError::storage(error.to_string()))?;
    for grant in grants {
        let principal_id: Option<String> = match grant.principal_type.as_str() {
            "external_caller" => {
                let Some(name) = grant.external_caller_name.as_deref() else {
                    continue;
                };
                tx.query_row(
                    "SELECT id FROM external_callers WHERE name = ?1
                     ORDER BY created_at, id LIMIT 1",
                    params![name],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|error| ConfigError::storage(error.to_string()))?
            }
            "plugin" => {
                let Some(manifest_id) = grant.principal_manifest_id.as_deref() else {
                    continue;
                };
                tx.query_row(
                    "SELECT id FROM registered_scripts
                     WHERE manifest_id = ?1 AND kind = 'plugin' AND removed_at IS NULL
                     ORDER BY created_at, id LIMIT 1",
                    params![manifest_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(|error| ConfigError::storage(error.to_string()))?
            }
            _ => None,
        };
        let Some(principal_id) = principal_id else {
            continue;
        };
        tx.execute(
            "INSERT INTO caller_script_permissions
                 (principal_type, principal_id, registration_id, can_read, can_trigger,
                  can_stop, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
             ON CONFLICT(principal_type, principal_id, registration_id) DO UPDATE SET
                 can_read = excluded.can_read,
                 can_trigger = excluded.can_trigger,
                 can_stop = excluded.can_stop,
                 updated_at = excluded.updated_at",
            params![
                grant.principal_type,
                principal_id,
                registration_id,
                bool_i64(grant.grants.read),
                bool_i64(grant.grants.trigger),
                bool_i64(grant.grants.stop),
                ts,
            ],
        )
        .map_err(|error| ConfigError::storage(error.to_string()))?;
    }
    Ok(())
}

pub(crate) fn apply_ai_providers_tx(
    tx: &Transaction<'_>,
    providers: &[ExportAiProvider],
    ts: &str,
) -> Result<(), ConfigError> {
    let existing: Vec<(String, String, String)> = {
        let mut stmt = tx
            .prepare("SELECT id, name, created_at FROM ai_providers ORDER BY created_at, id")
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mapped = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| ConfigError::storage(error.to_string()))?
    };
    let mut matched = HashSet::new();
    for provider in providers {
        let models_json = serde_json::to_string(&provider.models)
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let existing_row = existing
            .iter()
            .find(|row| row.1 == provider.name && !matched.contains(&row.0));
        if let Some(row) = existing_row {
            matched.insert(row.0.clone());
            tx.execute(
                "UPDATE ai_providers
                 SET name = ?2, base_url = ?3, api_key_ciphertext = NULL,
                     timeout_seconds = ?4, enabled = ?5, models_json = ?6, updated_at = ?7
                 WHERE id = ?1",
                params![
                    row.0,
                    provider.name,
                    provider.base_url,
                    provider.timeout_seconds as i64,
                    bool_i64(provider.enabled),
                    models_json,
                    ts,
                ],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        } else {
            tx.execute(
                "INSERT INTO ai_providers
                     (id, name, base_url, api_key_ciphertext, timeout_seconds,
                      enabled, models_json, created_at, updated_at)
                 VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?7)",
                params![
                    uuid::Uuid::now_v7().to_string(),
                    provider.name,
                    provider.base_url,
                    provider.timeout_seconds as i64,
                    bool_i64(provider.enabled),
                    models_json,
                    ts,
                ],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    for row in &existing {
        if !matched.contains(&row.0) {
            tx.execute("DELETE FROM ai_providers WHERE id = ?1", params![row.0])
                .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    Ok(())
}

pub(crate) fn apply_model_routes_tx(
    tx: &Transaction<'_>,
    routes: &[ExportModelRoute],
    ts: &str,
) -> Result<(), ConfigError> {
    let provider_ids: HashMap<String, String> = {
        let mut stmt = tx
            .prepare("SELECT id, name FROM ai_providers ORDER BY created_at, id")
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mapped = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mut map = HashMap::new();
        for row in mapped {
            let (id, name) = row.map_err(|error| ConfigError::storage(error.to_string()))?;
            map.entry(name).or_insert(id);
        }
        map
    };
    let existing: Vec<(String, String)> = {
        let mut stmt = tx
            .prepare("SELECT id, alias FROM ai_model_routes ORDER BY created_at, id")
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mapped = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| ConfigError::storage(error.to_string()))?
    };
    let mut matched = HashSet::new();
    for route in routes {
        let mut targets = Vec::new();
        for target in &route.targets {
            let Some(provider_id) = provider_ids.get(&target.provider_name) else {
                return Err(ConfigError::validation(
                    "invalid_export",
                    format!(
                        "model route `{}` references unknown provider `{}`",
                        route.alias, target.provider_name
                    ),
                ));
            };
            targets.push(json!({
                "providerId": provider_id,
                "model": target.model,
            }));
        }
        let targets_json = serde_json::to_string(&targets)
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let existing_row = existing
            .iter()
            .find(|row| row.1 == route.alias && !matched.contains(&row.0));
        if let Some(row) = existing_row {
            matched.insert(row.0.clone());
            tx.execute(
                "UPDATE ai_model_routes
                 SET alias = ?2, targets_json = ?3, enabled = ?4, updated_at = ?5
                 WHERE id = ?1",
                params![
                    row.0,
                    route.alias,
                    targets_json,
                    bool_i64(route.enabled),
                    ts,
                ],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        } else {
            tx.execute(
                "INSERT INTO ai_model_routes
                     (id, alias, targets_json, enabled, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                params![
                    uuid::Uuid::now_v7().to_string(),
                    route.alias,
                    targets_json,
                    bool_i64(route.enabled),
                    ts,
                ],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    for row in &existing {
        if !matched.contains(&row.0) {
            tx.execute("DELETE FROM ai_model_routes WHERE id = ?1", params![row.0])
                .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    Ok(())
}

pub(crate) fn apply_external_callers_tx(
    tx: &Transaction<'_>,
    callers: &[ExportExternalCaller],
    ts: &str,
) -> Result<(), ConfigError> {
    let existing: Vec<(String, String)> = {
        let mut stmt = tx
            .prepare("SELECT id, name FROM external_callers ORDER BY created_at, id")
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let mapped = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| ConfigError::storage(error.to_string()))?
    };
    let mut matched = HashSet::new();
    for caller in callers {
        let allowed_models_json = serde_json::to_string(&caller.allowed_models)
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        let token_prefix = caller.token_prefix.clone().unwrap_or_default();
        let existing_row = existing
            .iter()
            .find(|row| row.1 == caller.name && !matched.contains(&row.0));
        if let Some(row) = existing_row {
            matched.insert(row.0.clone());
            tx.execute(
                "UPDATE external_callers
                 SET name = ?2, enabled = ?3, token_hash = NULL, token_prefix = ?4,
                     control_rpm_limit = ?5, default_model = ?6, allowed_models_json = ?7,
                     max_concurrent_streams = ?8, rpm_limit = ?9, daily_request_limit = ?10,
                     daily_token_limit = ?11, max_tokens_per_request = ?12, updated_at = ?13
                 WHERE id = ?1",
                params![
                    row.0,
                    caller.name,
                    bool_i64(caller.enabled),
                    token_prefix,
                    caller.control_rpm_limit as i64,
                    caller.default_model.as_deref(),
                    allowed_models_json,
                    caller.max_concurrent_streams as i64,
                    caller.rpm_limit as i64,
                    caller.daily_request_limit as i64,
                    caller.daily_token_limit as i64,
                    caller.max_tokens_per_request as i64,
                    ts,
                ],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        } else {
            tx.execute(
                "INSERT INTO external_callers
                     (id, name, enabled, token_hash, token_prefix, control_rpm_limit,
                      default_model, allowed_models_json, max_concurrent_streams,
                      rpm_limit, daily_request_limit, daily_token_limit,
                      max_tokens_per_request, last_active_at, created_at, updated_at)
                 VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
                         NULL, ?13, ?13)",
                params![
                    uuid::Uuid::now_v7().to_string(),
                    caller.name,
                    bool_i64(caller.enabled),
                    token_prefix,
                    caller.control_rpm_limit as i64,
                    caller.default_model.as_deref(),
                    allowed_models_json,
                    caller.max_concurrent_streams as i64,
                    caller.rpm_limit as i64,
                    caller.daily_request_limit as i64,
                    caller.daily_token_limit as i64,
                    caller.max_tokens_per_request as i64,
                    ts,
                ],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    for row in &existing {
        if !matched.contains(&row.0) {
            tx.execute(
                "DELETE FROM caller_script_permissions
                 WHERE principal_type = 'external_caller' AND principal_id = ?1",
                params![row.0],
            )
            .map_err(|error| ConfigError::storage(error.to_string()))?;
            tx.execute("DELETE FROM external_callers WHERE id = ?1", params![row.0])
                .map_err(|error| ConfigError::storage(error.to_string()))?;
        }
    }
    Ok(())
}

