//! Audit ledger DTOs, row mapping, inserts and sanitized queries.

use super::*;

// ---------------------------------------------------------------------------
// Audit ledger
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum GatewayEntryType {
    AiProxy,
    HttpApi,
    Mcp,
    PluginBridge,
}

impl GatewayEntryType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AiProxy => "ai_proxy",
            Self::HttpApi => "http_api",
            Self::Mcp => "mcp",
            Self::PluginBridge => "plugin_bridge",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "ai_proxy" => Some(Self::AiProxy),
            "http_api" => Some(Self::HttpApi),
            "mcp" => Some(Self::Mcp),
            "plugin_bridge" => Some(Self::PluginBridge),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum AuditPrincipalType {
    RunScopedScript,
    ExternalCaller,
    Plugin,
    System,
}

impl AuditPrincipalType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RunScopedScript => "run_scoped_script",
            Self::ExternalCaller => "external_caller",
            Self::Plugin => "plugin",
            Self::System => "system",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "run_scoped_script" => Some(Self::RunScopedScript),
            "external_caller" => Some(Self::ExternalCaller),
            "plugin" => Some(Self::Plugin),
            "system" => Some(Self::System),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct GatewayAuditQuery {
    #[serde(default)]
    pub principal_id: Option<String>,
    #[serde(default)]
    pub entry_type: Option<GatewayEntryType>,
    #[serde(default)]
    pub only_errors: Option<bool>,
    #[serde(default)]
    pub before_id: Option<i64>,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct GatewayAuditRecord {
    pub id: i64,
    pub created_at: String,
    pub principal_type: AuditPrincipalType,
    pub principal_id: String,
    pub entry_type: GatewayEntryType,
    pub action: String,
    pub target_model: Option<String>,
    pub target_registration_id: Option<String>,
    pub upstream_provider: Option<String>,
    pub upstream_model: Option<String>,
    pub duration_ms: Option<u64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub status_code: u16,
    pub error_code: Option<String>,
}

fn audit_from_row(row: &ReadRow) -> Result<GatewayAuditRecord, AiGatewayError> {
    let principal_raw = row_text(row, "principal_type");
    let principal_type = AuditPrincipalType::parse(&principal_raw).ok_or_else(|| {
        AiGatewayError::storage(format!("invalid audit principal_type `{principal_raw}`"))
    })?;
    let entry_raw = row_text(row, "entry_type");
    let entry_type = GatewayEntryType::parse(&entry_raw).ok_or_else(|| {
        AiGatewayError::storage(format!("invalid audit entry_type `{entry_raw}`"))
    })?;
    let opt_u64 = |key: &str| -> Option<u64> {
        row.get(key)
            .and_then(Value::as_i64)
            .filter(|value| *value >= 0)
            .map(|value| value as u64)
    };
    Ok(GatewayAuditRecord {
        id: row_i64(row, "id"),
        created_at: row_text(row, "created_at"),
        principal_type,
        principal_id: row_text(row, "principal_id"),
        entry_type,
        action: row_text(row, "action"),
        target_model: row_opt_text(row, "target_model"),
        target_registration_id: row_opt_text(row, "target_registration_id"),
        upstream_provider: row_opt_text(row, "upstream_provider"),
        upstream_model: row_opt_text(row, "upstream_model"),
        duration_ms: opt_u64("duration_ms"),
        input_tokens: opt_u64("input_tokens"),
        output_tokens: opt_u64("output_tokens"),
        status_code: row_i64(row, "status_code").clamp(100, 599) as u16,
        error_code: row_opt_text(row, "error_code"),
    })
}

// ---------------------------------------------------------------------------
// Audit insert helper
// ---------------------------------------------------------------------------

pub(super) struct AuditInsert<'a> {
    pub(super) principal_type: AuditPrincipalType,
    pub(super) principal_id: &'a str,
    pub(super) entry_type: GatewayEntryType,
    pub(super) action: &'a str,
    pub(super) target_model: Option<&'a str>,
    pub(super) target_registration_id: Option<&'a str>,
    pub(super) upstream_provider: Option<&'a str>,
    pub(super) upstream_model: Option<&'a str>,
    pub(super) duration_ms: Option<u64>,
    pub(super) input_tokens: Option<u64>,
    pub(super) output_tokens: Option<u64>,
    pub(super) status_code: u16,
    pub(super) error_code: Option<&'a str>,
    pub(super) created_at: &'a str,
}

pub(super) fn insert_audit(db: &Database, insert: &AuditInsert<'_>) -> Result<i64, AiGatewayError> {
    let model = insert.target_model.map(|text| sanitize_text(text, 64));
    let registration = insert
        .target_registration_id
        .map(|text| sanitize_text(text, 128));
    let provider = insert.upstream_provider.map(|text| sanitize_text(text, 100));
    let upstream_model = insert.upstream_model.map(|text| sanitize_text(text, 200));
    let action = sanitize_text(insert.action, 100);
    let action = if action.is_empty() {
        "unknown".to_string()
    } else {
        action
    };
    let principal_id = sanitize_text(insert.principal_id, 128);
    let error_code = insert.error_code.map(|text| sanitize_text(text, 100));
    let id = db.with_write_txn(|tx| {
        tx.execute(
            "INSERT INTO gateway_audit_ledger
                 (created_at, principal_type, principal_id, entry_type, action,
                  target_model, target_registration_id, upstream_provider,
                  upstream_model, duration_ms, input_tokens, output_tokens,
                  status_code, error_code)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                insert.created_at,
                insert.principal_type.as_str(),
                principal_id,
                insert.entry_type.as_str(),
                action,
                model,
                registration,
                provider,
                upstream_model,
                insert.duration_ms.map(|value| value as i64),
                insert.input_tokens.map(|value| value as i64),
                insert.output_tokens.map(|value| value as i64),
                insert.status_code as i64,
                error_code,
            ],
        )?;
        Ok(tx.last_insert_rowid())
    })?;
    Ok(id)
}

impl AiGateway {
    // -- Audit query -------------------------------------------------------

    pub fn list_gateway_audit(
        &self,
        query: GatewayAuditQuery,
    ) -> Result<Vec<GatewayAuditRecord>, AiGatewayError> {
        let limit = query.limit.unwrap_or(DEFAULT_AUDIT_LIMIT).clamp(1, MAX_AUDIT_LIMIT);
        let mut sql = String::from(
            "SELECT id, created_at, principal_type, principal_id, entry_type, action,
                    target_model, target_registration_id, upstream_provider,
                    upstream_model, duration_ms, input_tokens, output_tokens,
                    status_code, error_code
             FROM gateway_audit_ledger WHERE 1 = 1",
        );
        let mut binds: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(principal_id) = &query.principal_id {
            sql.push_str(" AND principal_id = ?");
            binds.push(rusqlite::types::Value::Text(principal_id.clone()));
        }
        if let Some(entry_type) = query.entry_type {
            sql.push_str(" AND entry_type = ?");
            binds.push(rusqlite::types::Value::Text(entry_type.as_str().to_string()));
        }
        if query.only_errors.unwrap_or(false) {
            sql.push_str(" AND status_code >= 400");
        }
        if let Some(before_id) = query.before_id {
            sql.push_str(" AND id < ?");
            binds.push(rusqlite::types::Value::Integer(before_id));
        }
        sql.push_str(" ORDER BY id DESC LIMIT ?");
        binds.push(rusqlite::types::Value::Integer(limit as i64));
        let refs: Vec<&dyn rusqlite::ToSql> = binds
            .iter()
            .map(|value| value as &dyn rusqlite::ToSql)
            .collect();
        let rows = self.inner.db.read_json(&sql, &refs)?;
        rows.iter().map(audit_from_row).collect()
    }
}
