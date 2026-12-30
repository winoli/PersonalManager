//! Per-registration `ScriptAiPolicy` persistence and per-principal
//! admission policy resolution.

use super::*;
use super::callers::StoredCaller;
use super::quota::normalize_quota_config;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ScriptAiPolicy {
    pub registration_id: String,
    #[serde(default)]
    pub enabled: bool,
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
    #[serde(default)]
    pub updated_at: String,
}

impl ScriptAiPolicy {
    pub fn disabled(registration_id: impl Into<String>) -> Self {
        Self {
            registration_id: registration_id.into(),
            enabled: false,
            default_model: None,
            allowed_models: Vec::new(),
            max_concurrent_streams: DEFAULT_MAX_CONCURRENT_STREAMS,
            rpm_limit: 0,
            daily_request_limit: 0,
            daily_token_limit: 0,
            max_tokens_per_request: DEFAULT_MAX_TOKENS_PER_REQUEST,
            updated_at: String::new(),
        }
    }
}

fn policy_from_row(row: &ReadRow) -> Result<ScriptAiPolicy, AiGatewayError> {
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
    Ok(ScriptAiPolicy {
        registration_id: row_text(row, "registration_id"),
        enabled: row_flag(row, "enabled"),
        default_model: row_opt_text(row, "default_model"),
        allowed_models,
        max_concurrent_streams: row_i64(row, "max_concurrent_streams").max(1) as u32,
        rpm_limit: row_i64(row, "rpm_limit").max(0) as u32,
        daily_request_limit: row_i64(row, "daily_request_limit").max(0) as u64,
        daily_token_limit: row_i64(row, "daily_token_limit").max(0) as u64,
        max_tokens_per_request: row_i64(row, "max_tokens_per_request").max(1) as u32,
        updated_at: row_text(row, "updated_at"),
    })
}

pub(super) fn load_policy(
    db: &Database,
    registration_id: &str,
) -> Result<Option<ScriptAiPolicy>, AiGatewayError> {
    let rows = db.read_json(
        "SELECT registration_id, enabled, default_model, allowed_models_json,
                max_concurrent_streams, rpm_limit, daily_request_limit,
                daily_token_limit, max_tokens_per_request, updated_at
         FROM script_ai_policies WHERE registration_id = ?1",
        &[&registration_id],
    )?;
    match rows.first() {
        Some(row) => policy_from_row(row).map(Some),
        None => Ok(None),
    }
}

impl AiGateway {
    // -- Script AI policies ------------------------------------------------

    pub fn get_script_ai_policy(
        &self,
        registration_id: &str,
    ) -> Result<Option<ScriptAiPolicy>, AiGatewayError> {
        load_policy(&self.inner.db, registration_id)
    }

    pub fn save_script_ai_policy(
        &self,
        policy: ScriptAiPolicy,
    ) -> Result<ScriptAiPolicy, AiGatewayError> {
        let registration_id = policy.registration_id.trim().to_string();
        let exists = self.inner.db.read_json(
            "SELECT id FROM registered_scripts WHERE id = ?1 AND removed_at IS NULL",
            &[&registration_id],
        )?;
        if exists.is_empty() {
            return Err(AiGatewayError::not_found(format!(
                "registration `{registration_id}` not found"
            )));
        }
        let quota = normalize_quota_config(
            policy.enabled,
            true,
            policy.default_model,
            policy.allowed_models,
            policy.max_concurrent_streams,
            policy.rpm_limit,
            policy.daily_request_limit,
            policy.daily_token_limit,
            policy.max_tokens_per_request,
        )?;
        let updated_at = format_ts(self.inner.clock.now());
        let saved = ScriptAiPolicy {
            registration_id: registration_id.clone(),
            enabled: policy.enabled,
            default_model: quota.default_model,
            allowed_models: quota.allowed_models,
            max_concurrent_streams: quota.max_concurrent_streams,
            rpm_limit: quota.rpm_limit,
            daily_request_limit: quota.daily_request_limit,
            daily_token_limit: quota.daily_token_limit,
            max_tokens_per_request: quota.max_tokens_per_request,
            updated_at: updated_at.clone(),
        };
        self.inner.db.with_write_txn(|tx| {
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
                    saved.registration_id,
                    saved.enabled as i64,
                    saved.default_model,
                    serde_json::to_string(&saved.allowed_models).unwrap_or_else(|_| "[]".into()),
                    saved.max_concurrent_streams as i64,
                    saved.rpm_limit as i64,
                    saved.daily_request_limit as i64,
                    saved.daily_token_limit as i64,
                    saved.max_tokens_per_request as i64,
                    updated_at,
                ],
            )?;
            Ok(())
        })?;
        self.refresh_circuit_recovery(
            &format!("registration:{registration_id}"),
            AuditPrincipalType::RunScopedScript,
            &registration_id,
            saved.daily_request_limit,
            saved.daily_token_limit,
        )?;
        Ok(saved)
    }

    pub fn delete_script_ai_policy(&self, registration_id: &str) -> Result<(), AiGatewayError> {
        self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "DELETE FROM script_ai_policies WHERE registration_id = ?1",
                params![registration_id],
            )?;
            Ok(())
        })?;
        Ok(())
    }
}

pub(super) struct PrincipalPolicy {
    pub(super) audit_type: AuditPrincipalType,
    pub(super) audit_id: String,
    pub(super) quota_key: String,
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub(super) target_registration_id: Option<String>,
    pub(super) allowed_models: Vec<String>,
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub(super) default_model: Option<String>,
    pub(super) max_concurrent_streams: u32,
    pub(super) rpm_limit: u32,
    pub(super) daily_request_limit: u64,
    pub(super) daily_token_limit: u64,
    pub(super) max_tokens_per_request: u32,
}

impl PrincipalPolicy {
    pub(super) fn from_script(registration_id: &str, policy: ScriptAiPolicy) -> Self {
        Self {
            audit_type: AuditPrincipalType::RunScopedScript,
            audit_id: registration_id.to_string(),
            quota_key: format!("registration:{registration_id}"),
            target_registration_id: Some(registration_id.to_string()),
            allowed_models: policy.allowed_models,
            default_model: policy.default_model,
            max_concurrent_streams: policy.max_concurrent_streams,
            rpm_limit: policy.rpm_limit,
            daily_request_limit: policy.daily_request_limit,
            daily_token_limit: policy.daily_token_limit,
            max_tokens_per_request: policy.max_tokens_per_request,
        }
    }

    pub(super) fn from_plugin(registration_id: &str, policy: ScriptAiPolicy) -> Self {
        let mut result = Self::from_script(registration_id, policy);
        result.audit_type = AuditPrincipalType::Plugin;
        result
    }

    pub(super) fn from_caller(caller: StoredCaller) -> Self {
        Self {
            audit_type: AuditPrincipalType::ExternalCaller,
            audit_id: caller.id.clone(),
            quota_key: format!("caller:{}", caller.id),
            target_registration_id: None,
            allowed_models: caller.allowed_models,
            default_model: caller.default_model,
            max_concurrent_streams: caller.max_concurrent_streams,
            rpm_limit: caller.rpm_limit,
            daily_request_limit: caller.daily_request_limit,
            daily_token_limit: caller.daily_token_limit,
            max_tokens_per_request: caller.max_tokens_per_request,
        }
    }
}
