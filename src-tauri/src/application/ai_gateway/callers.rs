//! External callers, capability grants, bearer-token hashing and
//! script permission ACLs.

use super::quota::{allow_sliding, normalize_quota_config};
use super::*;

// ---------------------------------------------------------------------------
// External callers / permissions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalType {
    ExternalCaller,
    Plugin,
}

impl PrincipalType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExternalCaller => "external_caller",
            Self::Plugin => "plugin",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "external_caller" => Some(Self::ExternalCaller),
            "plugin" => Some(Self::Plugin),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum GatewayCapability {
    Read,
    Trigger,
    Stop,
}

impl GatewayCapability {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Trigger => "trigger",
            Self::Stop => "stop",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCallerInput {
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_control_rpm")]
    pub control_rpm_limit: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default)]
    pub allowed_models: Vec<String>,
    #[serde(default = "default_max_concurrent")]
    pub max_concurrent_streams: u32,
    #[serde(default = "no_u32")]
    pub rpm_limit: u32,
    #[serde(default = "no_u64")]
    pub daily_request_limit: u64,
    #[serde(default = "no_u64")]
    pub daily_token_limit: u64,
    #[serde(default = "default_max_tokens")]
    pub max_tokens_per_request: u32,
}

impl ExternalCallerInput {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            enabled: true,
            control_rpm_limit: DEFAULT_CONTROL_RPM_LIMIT,
            default_model: None,
            allowed_models: Vec::new(),
            max_concurrent_streams: DEFAULT_MAX_CONCURRENT_STREAMS,
            rpm_limit: 0,
            daily_request_limit: 0,
            daily_token_limit: 0,
            max_tokens_per_request: DEFAULT_MAX_TOKENS_PER_REQUEST,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCallerView {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub control_rpm_limit: u32,
    pub token_prefix: String,
    pub has_token: bool,
    pub default_model: Option<String>,
    pub allowed_models: Vec<String>,
    pub max_concurrent_streams: u32,
    pub rpm_limit: u32,
    pub daily_request_limit: u64,
    pub daily_token_limit: u64,
    pub max_tokens_per_request: u32,
    pub last_active_at: Option<String>,
    pub credentials_redacted: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CreatedExternalCaller {
    pub caller: ExternalCallerView,
    /// Plaintext bearer token shown exactly once; never persisted or logged.
    pub token: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CallerScriptPermissionInput {
    pub principal_type: PrincipalType,
    pub principal_id: String,
    pub registration_id: String,
    #[serde(default)]
    pub read: bool,
    #[serde(default)]
    pub trigger: bool,
    #[serde(default)]
    pub stop: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CallerScriptPermission {
    pub principal_type: PrincipalType,
    pub principal_id: String,
    pub registration_id: String,
    pub read: bool,
    pub trigger: bool,
    pub stop: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub(super) struct StoredCaller {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) enabled: bool,
    pub(super) token_hash: Option<String>,
    pub(super) token_prefix: String,
    pub(super) control_rpm_limit: u32,
    pub(super) default_model: Option<String>,
    pub(super) allowed_models: Vec<String>,
    pub(super) max_concurrent_streams: u32,
    pub(super) rpm_limit: u32,
    pub(super) daily_request_limit: u64,
    pub(super) daily_token_limit: u64,
    pub(super) max_tokens_per_request: u32,
    pub(super) last_active_at: Option<String>,
    pub(super) created_at: String,
    pub(super) updated_at: String,
}

impl StoredCaller {
    fn view(&self) -> ExternalCallerView {
        ExternalCallerView {
            id: self.id.clone(),
            name: self.name.clone(),
            enabled: self.enabled,
            control_rpm_limit: self.control_rpm_limit,
            token_prefix: self.token_prefix.clone(),
            has_token: self.token_hash.is_some(),
            default_model: self.default_model.clone(),
            allowed_models: self.allowed_models.clone(),
            max_concurrent_streams: self.max_concurrent_streams,
            rpm_limit: self.rpm_limit,
            daily_request_limit: self.daily_request_limit,
            daily_token_limit: self.daily_token_limit,
            max_tokens_per_request: self.max_tokens_per_request,
            last_active_at: self.last_active_at.clone(),
            credentials_redacted: true,
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.clone(),
        }
    }
}

fn caller_from_row(row: &ReadRow) -> Result<StoredCaller, AiGatewayError> {
    let models_value: Value =
        serde_json::from_str(&row_text(row, "allowed_models_json")).unwrap_or_else(|_| json!([]));
    let allowed_models = models_value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let token_hash = row_opt_text(row, "token_hash").filter(|value| !value.is_empty());
    Ok(StoredCaller {
        id: row_text(row, "id"),
        name: row_text(row, "name"),
        enabled: row_flag(row, "enabled"),
        token_hash,
        token_prefix: row_text(row, "token_prefix"),
        control_rpm_limit: row_i64(row, "control_rpm_limit").max(1) as u32,
        default_model: row_opt_text(row, "default_model"),
        allowed_models,
        max_concurrent_streams: row_i64(row, "max_concurrent_streams").max(1) as u32,
        rpm_limit: row_i64(row, "rpm_limit").max(0) as u32,
        daily_request_limit: row_i64(row, "daily_request_limit").max(0) as u64,
        daily_token_limit: row_i64(row, "daily_token_limit").max(0) as u64,
        max_tokens_per_request: row_i64(row, "max_tokens_per_request").max(1) as u32,
        last_active_at: row_opt_text(row, "last_active_at"),
        created_at: row_text(row, "created_at"),
        updated_at: row_text(row, "updated_at"),
    })
}

const CALLER_SELECT: &str = "SELECT id, name, enabled, COALESCE(token_hash, '') AS token_hash, \
    token_prefix, control_rpm_limit, default_model, allowed_models_json, \
    max_concurrent_streams, rpm_limit, daily_request_limit, daily_token_limit, \
    max_tokens_per_request, last_active_at, created_at, updated_at FROM external_callers";

fn load_callers(db: &Database) -> Result<Vec<StoredCaller>, AiGatewayError> {
    let sql = format!("{CALLER_SELECT} ORDER BY created_at, id");
    let rows = db.read_json(&sql, &[])?;
    rows.iter().map(caller_from_row).collect()
}

pub(super) fn load_caller(db: &Database, id: &str) -> Result<Option<StoredCaller>, AiGatewayError> {
    let sql = format!("{CALLER_SELECT} WHERE id = ?1");
    let rows = db.read_json(&sql, &[&id])?;
    match rows.first() {
        Some(row) => caller_from_row(row).map(Some),
        None => Ok(None),
    }
}

fn load_caller_by_token_hash(
    db: &Database,
    token_hash: &str,
) -> Result<Option<StoredCaller>, AiGatewayError> {
    let sql = format!("{CALLER_SELECT} WHERE token_hash = ?1");
    let rows = db.read_json(&sql, &[&token_hash])?;
    match rows.first() {
        Some(row) => caller_from_row(row).map(Some),
        None => Ok(None),
    }
}

fn permission_from_row(row: &ReadRow) -> Result<CallerScriptPermission, AiGatewayError> {
    let principal_raw = row_text(row, "principal_type");
    let principal_type = PrincipalType::parse(&principal_raw).ok_or_else(|| {
        AiGatewayError::storage(format!("invalid principal_type `{principal_raw}`"))
    })?;
    Ok(CallerScriptPermission {
        principal_type,
        principal_id: row_text(row, "principal_id"),
        registration_id: row_text(row, "registration_id"),
        read: row_flag(row, "can_read"),
        trigger: row_flag(row, "can_trigger"),
        stop: row_flag(row, "can_stop"),
        updated_at: row_text(row, "updated_at"),
    })
}

impl AiGateway {
    // -- External callers --------------------------------------------------

    pub fn list_external_callers(&self) -> Result<Vec<ExternalCallerView>, AiGatewayError> {
        Ok(load_callers(&self.inner.db)?
            .iter()
            .map(StoredCaller::view)
            .collect())
    }

    pub fn get_external_caller(&self, caller_id: &str) -> Result<ExternalCallerView, AiGatewayError> {
        let caller = load_caller(&self.inner.db, caller_id)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("external caller `{caller_id}` not found"))
        })?;
        Ok(caller.view())
    }

    pub fn create_external_caller(
        &self,
        input: ExternalCallerInput,
    ) -> Result<CreatedExternalCaller, AiGatewayError> {
        let normalized = validate_caller_input(input)?;
        let token = generate_token("pmx_")?;
        let token_hash = sha256_hex(&token);
        let token_prefix = token.chars().take(12).collect::<String>();
        let now = format_ts(self.inner.clock.now());
        let caller = StoredCaller {
            id: Uuid::new_v4().to_string(),
            name: normalized.name,
            enabled: normalized.enabled,
            token_hash: Some(token_hash),
            token_prefix,
            control_rpm_limit: normalized.control_rpm_limit,
            default_model: normalized.default_model,
            allowed_models: normalized.allowed_models,
            max_concurrent_streams: normalized.max_concurrent_streams,
            rpm_limit: normalized.rpm_limit,
            daily_request_limit: normalized.daily_request_limit,
            daily_token_limit: normalized.daily_token_limit,
            max_tokens_per_request: normalized.max_tokens_per_request,
            last_active_at: None,
            created_at: now.clone(),
            updated_at: now,
        };
        self.inner
            .db
            .with_write_txn(|tx| insert_caller_tx(tx, &caller).map_err(|e| DbError::Msg(e.to_string())))?;
        Ok(CreatedExternalCaller {
            caller: caller.view(),
            token,
        })
    }

    pub fn update_external_caller(
        &self,
        caller_id: &str,
        input: ExternalCallerInput,
    ) -> Result<ExternalCallerView, AiGatewayError> {
        let existing = load_caller(&self.inner.db, caller_id)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("external caller `{caller_id}` not found"))
        })?;
        let normalized = validate_caller_input(input)?;
        let updated = StoredCaller {
            id: existing.id,
            name: normalized.name,
            enabled: normalized.enabled,
            token_hash: existing.token_hash,
            token_prefix: existing.token_prefix,
            control_rpm_limit: normalized.control_rpm_limit,
            default_model: normalized.default_model,
            allowed_models: normalized.allowed_models,
            max_concurrent_streams: normalized.max_concurrent_streams,
            rpm_limit: normalized.rpm_limit,
            daily_request_limit: normalized.daily_request_limit,
            daily_token_limit: normalized.daily_token_limit,
            max_tokens_per_request: normalized.max_tokens_per_request,
            last_active_at: existing.last_active_at,
            created_at: existing.created_at,
            updated_at: format_ts(self.inner.clock.now()),
        };
        self.inner
            .db
            .with_write_txn(|tx| update_caller_tx(tx, &updated).map_err(|e| DbError::Msg(e.to_string())))?;
        self.refresh_circuit_recovery(
            &format!("caller:{caller_id}"),
            AuditPrincipalType::ExternalCaller,
            caller_id,
            updated.daily_request_limit,
            updated.daily_token_limit,
        )?;
        Ok(updated.view())
    }

    pub fn set_external_caller_enabled(
        &self,
        caller_id: &str,
        enabled: bool,
    ) -> Result<ExternalCallerView, AiGatewayError> {
        let existing = load_caller(&self.inner.db, caller_id)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("external caller `{caller_id}` not found"))
        })?;
        let updated_at = format_ts(self.inner.clock.now());
        self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE external_callers SET enabled = ?2, updated_at = ?3 WHERE id = ?1",
                params![caller_id, enabled as i64, updated_at],
            )?;
            Ok(())
        })?;
        let mut view = existing.view();
        view.enabled = enabled;
        view.updated_at = updated_at;
        Ok(view)
    }

    pub fn delete_external_caller(&self, caller_id: &str) -> Result<(), AiGatewayError> {
        load_caller(&self.inner.db, caller_id)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("external caller `{caller_id}` not found"))
        })?;
        self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "DELETE FROM caller_script_permissions
                 WHERE principal_type = 'external_caller' AND principal_id = ?1",
                params![caller_id],
            )?;
            tx.execute(
                "DELETE FROM external_callers WHERE id = ?1",
                params![caller_id],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    pub fn rotate_external_caller_token(
        &self,
        caller_id: &str,
    ) -> Result<CreatedExternalCaller, AiGatewayError> {
        let existing = load_caller(&self.inner.db, caller_id)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("external caller `{caller_id}` not found"))
        })?;
        let token = generate_token("pmx_")?;
        let token_hash = sha256_hex(&token);
        let token_prefix = token.chars().take(12).collect::<String>();
        let updated_at = format_ts(self.inner.clock.now());
        self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE external_callers
                 SET token_hash = ?2, token_prefix = ?3, updated_at = ?4
                 WHERE id = ?1",
                params![caller_id, token_hash, token_prefix, updated_at],
            )?;
            Ok(())
        })?;
        let mut view = existing.view();
        view.token_prefix = token_prefix;
        view.has_token = true;
        view.updated_at = updated_at;
        Ok(CreatedExternalCaller { caller: view, token })
    }

    pub fn revoke_external_caller_token(
        &self,
        caller_id: &str,
    ) -> Result<ExternalCallerView, AiGatewayError> {
        let existing = load_caller(&self.inner.db, caller_id)?.ok_or_else(|| {
            AiGatewayError::not_found(format!("external caller `{caller_id}` not found"))
        })?;
        let updated_at = format_ts(self.inner.clock.now());
        self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE external_callers
                 SET token_hash = NULL, token_prefix = '', updated_at = ?2
                 WHERE id = ?1",
                params![caller_id, updated_at],
            )?;
            Ok(())
        })?;
        let mut view = existing.view();
        view.token_prefix = String::new();
        view.has_token = false;
        view.updated_at = updated_at;
        Ok(view)
    }

    // -- Caller script permissions ----------------------------------------

    pub fn list_caller_script_permissions(
        &self,
        principal_type: PrincipalType,
        principal_id: &str,
    ) -> Result<Vec<CallerScriptPermission>, AiGatewayError> {
        let rows = self.inner.db.read_json(
            "SELECT principal_type, principal_id, registration_id, can_read,
                    can_trigger, can_stop, updated_at
             FROM caller_script_permissions
             WHERE principal_type = ?1 AND principal_id = ?2
             ORDER BY registration_id",
            &[&principal_type.as_str(), &principal_id],
        )?;
        rows.iter().map(permission_from_row).collect()
    }

    pub fn set_caller_script_permission(
        &self,
        input: CallerScriptPermissionInput,
    ) -> Result<CallerScriptPermission, AiGatewayError> {
        let principal_id = input.principal_id.trim().to_string();
        let registration_id = input.registration_id.trim().to_string();
        match input.principal_type {
            PrincipalType::ExternalCaller => {
                if load_caller(&self.inner.db, &principal_id)?.is_none() {
                    return Err(AiGatewayError::not_found(format!(
                        "external caller `{principal_id}` not found"
                    )));
                }
            }
            PrincipalType::Plugin => {
                let rows = self.inner.db.read_json(
                    "SELECT id FROM registered_scripts
                     WHERE id = ?1 AND kind = 'plugin' AND removed_at IS NULL",
                    &[&principal_id],
                )?;
                if rows.is_empty() {
                    return Err(AiGatewayError::not_found(format!(
                        "plugin registration `{principal_id}` not found"
                    )));
                }
            }
        }
        let registration = self.inner.db.read_json(
            "SELECT id FROM registered_scripts WHERE id = ?1 AND removed_at IS NULL",
            &[&registration_id],
        )?;
        if registration.is_empty() {
            return Err(AiGatewayError::not_found(format!(
                "registration `{registration_id}` not found"
            )));
        }
        let updated_at = format_ts(self.inner.clock.now());
        self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO caller_script_permissions
                     (principal_type, principal_id, registration_id, can_read,
                      can_trigger, can_stop, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)
                 ON CONFLICT(principal_type, principal_id, registration_id) DO UPDATE SET
                     can_read = excluded.can_read,
                     can_trigger = excluded.can_trigger,
                     can_stop = excluded.can_stop,
                     updated_at = excluded.updated_at",
                params![
                    input.principal_type.as_str(),
                    principal_id,
                    registration_id,
                    input.read as i64,
                    input.trigger as i64,
                    input.stop as i64,
                    updated_at,
                ],
            )?;
            Ok(())
        })?;
        Ok(CallerScriptPermission {
            principal_type: input.principal_type,
            principal_id,
            registration_id,
            read: input.read,
            trigger: input.trigger,
            stop: input.stop,
            updated_at,
        })
    }

    pub fn delete_caller_script_permission(
        &self,
        principal_type: PrincipalType,
        principal_id: &str,
        registration_id: &str,
    ) -> Result<(), AiGatewayError> {
        self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "DELETE FROM caller_script_permissions
                 WHERE principal_type = ?1 AND principal_id = ?2 AND registration_id = ?3",
                params![principal_type.as_str(), principal_id, registration_id],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    pub fn has_script_permission(
        &self,
        principal_type: PrincipalType,
        principal_id: &str,
        registration_id: &str,
        capability: GatewayCapability,
    ) -> Result<bool, AiGatewayError> {
        let rows = self.inner.db.read_json(
            "SELECT can_read, can_trigger, can_stop
             FROM caller_script_permissions
             WHERE principal_type = ?1 AND principal_id = ?2 AND registration_id = ?3",
            &[&principal_type.as_str(), &principal_id, &registration_id],
        )?;
        let Some(row) = rows.first() else {
            return Ok(false);
        };
        Ok(match capability {
            GatewayCapability::Read => row_flag(row, "can_read"),
            GatewayCapability::Trigger => row_flag(row, "can_trigger"),
            GatewayCapability::Stop => row_flag(row, "can_stop"),
        })
    }
}

impl AiGateway {
    // -- Authentication ----------------------------------------------------

    pub fn authenticate_bearer(
        &self,
        bearer_token: &str,
        entry: GatewayEntryType,
    ) -> Result<GatewayPrincipal, AiGatewayError> {
        let token = bearer_token.trim();
        if token.is_empty() {
            return Err(AiGatewayError::unauthorized("bearer token is missing")
                .with_detail("invalid_token"));
        }
        let hash = sha256_hex(token);
        {
            let tokens = self
                .inner
                .run_tokens
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(entry_record) = tokens.get(&hash) {
                if entry_record.revoked {
                    return Err(AiGatewayError::unauthorized("run-scoped token was revoked")
                        .with_detail("token_revoked"));
                }
                if entry_record.expires_at <= self.inner.clock.now() {
                    return Err(AiGatewayError::unauthorized("run-scoped token expired")
                        .with_detail("token_expired"));
                }
                if entry != GatewayEntryType::AiProxy {
                    return Err(AiGatewayError::forbidden(
                        "PM_AI_TOKEN is restricted to /v1/* model proxy endpoints",
                    )
                    .with_detail("token_scope_forbidden"));
                }
                return Ok(GatewayPrincipal::RunScoped {
                    registration_id: entry_record.registration_id.clone(),
                    run_id: entry_record.run_id.clone(),
                });
            }
        }
        let Some(caller) = load_caller_by_token_hash(&self.inner.db, &hash)? else {
            return Err(AiGatewayError::unauthorized("bearer token is not recognized")
                .with_detail("invalid_token"));
        };
        if !caller.enabled {
            return Err(AiGatewayError::unauthorized("external caller is disabled")
                .with_detail("caller_disabled"));
        }
        let now_ts = format_ts(self.inner.clock.now());
        let _ = self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "UPDATE external_callers SET last_active_at = ?2 WHERE id = ?1",
                params![caller.id, now_ts],
            )?;
            Ok(())
        });
        Ok(GatewayPrincipal::ExternalCaller {
            caller_id: caller.id,
        })
    }

    /// Authenticate a control-plane request (HTTP API / MCP / plugin bridge).
    /// External caller control tokens share one `controlRpmLimit` bucket; a
    /// run-scoped `PM_AI_TOKEN` is rejected for these entry types.
    pub fn authorize_control_entry(
        &self,
        bearer_token: &str,
        entry: GatewayEntryType,
    ) -> Result<GatewayPrincipal, AiGatewayError> {
        let principal = self.authenticate_bearer(bearer_token, entry)?;
        if entry == GatewayEntryType::AiProxy {
            return Ok(principal);
        }
        if let GatewayPrincipal::ExternalCaller { caller_id } = &principal {
            let caller = load_caller(&self.inner.db, caller_id)?.ok_or_else(|| {
                AiGatewayError::unauthorized("external caller no longer exists")
                    .with_detail("invalid_token")
            })?;
            let now = self.inner.clock.now();
            let allowed = allow_sliding(
                &self.inner.control_rpm_buckets,
                caller_id,
                now,
                caller.control_rpm_limit as usize,
            );
            if !allowed {
                return Err(AiGatewayError::rate_limited(
                    "external caller control-plane rate limit exceeded",
                )
                .with_detail("control_rpm_limit"));
            }
        }
        Ok(principal)
    }
}

fn validate_caller_input(input: ExternalCallerInput) -> Result<ExternalCallerInput, AiGatewayError> {
    let name = input.name.trim().to_string();
    if name.is_empty() || name.chars().count() > MAX_CALLER_NAME_CHARS {
        return Err(AiGatewayError::validation(format!(
            "external caller name must contain 1..={MAX_CALLER_NAME_CHARS} characters"
        )));
    }
    if !(1..=1_000_000).contains(&input.control_rpm_limit) {
        return Err(AiGatewayError::validation(
            "controlRpmLimit must be within 1..=1000000",
        ));
    }
    let quota = normalize_quota_config(
        true,
        false,
        input.default_model,
        input.allowed_models,
        input.max_concurrent_streams,
        input.rpm_limit,
        input.daily_request_limit,
        input.daily_token_limit,
        input.max_tokens_per_request,
    )?;
    Ok(ExternalCallerInput {
        name,
        enabled: input.enabled,
        control_rpm_limit: input.control_rpm_limit,
        default_model: quota.default_model,
        allowed_models: quota.allowed_models,
        max_concurrent_streams: quota.max_concurrent_streams,
        rpm_limit: quota.rpm_limit,
        daily_request_limit: quota.daily_request_limit,
        daily_token_limit: quota.daily_token_limit,
        max_tokens_per_request: quota.max_tokens_per_request,
    })
}

fn insert_caller_tx(conn: &Connection, caller: &StoredCaller) -> Result<(), AiGatewayError> {
    conn.execute(
        "INSERT INTO external_callers
             (id, name, enabled, token_hash, token_prefix, control_rpm_limit,
              default_model, allowed_models_json, max_concurrent_streams,
              rpm_limit, daily_request_limit, daily_token_limit,
              max_tokens_per_request, last_active_at, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
        params![
            caller.id,
            caller.name,
            caller.enabled as i64,
            caller.token_hash,
            caller.token_prefix,
            caller.control_rpm_limit as i64,
            caller.default_model,
            serde_json::to_string(&caller.allowed_models).unwrap_or_else(|_| "[]".into()),
            caller.max_concurrent_streams as i64,
            caller.rpm_limit as i64,
            caller.daily_request_limit as i64,
            caller.daily_token_limit as i64,
            caller.max_tokens_per_request as i64,
            caller.last_active_at,
            caller.created_at,
            caller.updated_at,
        ],
    )?;
    Ok(())
}

fn update_caller_tx(conn: &Connection, caller: &StoredCaller) -> Result<(), AiGatewayError> {
    let changed = conn.execute(
        "UPDATE external_callers
         SET name = ?2, enabled = ?3, control_rpm_limit = ?4, default_model = ?5,
             allowed_models_json = ?6, max_concurrent_streams = ?7, rpm_limit = ?8,
             daily_request_limit = ?9, daily_token_limit = ?10,
             max_tokens_per_request = ?11, updated_at = ?12
         WHERE id = ?1",
        params![
            caller.id,
            caller.name,
            caller.enabled as i64,
            caller.control_rpm_limit as i64,
            caller.default_model,
            serde_json::to_string(&caller.allowed_models).unwrap_or_else(|_| "[]".into()),
            caller.max_concurrent_streams as i64,
            caller.rpm_limit as i64,
            caller.daily_request_limit as i64,
            caller.daily_token_limit as i64,
            caller.max_tokens_per_request as i64,
            caller.updated_at,
        ],
    )?;
    if changed != 1 {
        return Err(AiGatewayError::not_found("external caller not found"));
    }
    Ok(())
}
