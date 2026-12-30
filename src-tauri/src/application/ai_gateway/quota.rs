//! Quota governance: RPM sliding windows, local-day request/token
//! reservations, usage summary and daily circuit breaking.

use super::*;
use super::policy::PrincipalPolicy;

/// Per-principal usage for the current local natural day (doc/04 §4.10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayPrincipalUsage {
    pub principal_id: String,
    pub principal_name: Option<String>,
    pub requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// `None` when unlimited or no quota policy is configured.
    pub daily_request_limit: Option<u64>,
    pub daily_token_limit: Option<u64>,
}

/// Today's forwarded request and token totals plus per-principal quota usage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayUsageSummary {
    pub date: String,
    pub total_requests: u64,
    pub error_requests: u64,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub principals: Vec<GatewayPrincipalUsage>,
}

pub(super) struct QuotaConfig {
    pub(super) default_model: Option<String>,
    pub(super) allowed_models: Vec<String>,
    pub(super) max_concurrent_streams: u32,
    pub(super) rpm_limit: u32,
    pub(super) daily_request_limit: u64,
    pub(super) daily_token_limit: u64,
    pub(super) max_tokens_per_request: u32,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn normalize_quota_config(
    enabled: bool,
    require_models_when_enabled: bool,
    default_model: Option<String>,
    allowed_models: Vec<String>,
    max_concurrent_streams: u32,
    rpm_limit: u32,
    daily_request_limit: u64,
    daily_token_limit: u64,
    max_tokens_per_request: u32,
) -> Result<QuotaConfig, AiGatewayError> {
    let mut models: Vec<String> = Vec::new();
    for raw in allowed_models {
        let model = raw.trim();
        if !is_valid_alias(model) {
            return Err(AiGatewayError::validation(format!(
                "allowedModels entry `{model}` must match ^[a-z][a-z0-9._-]{{0,63}}$"
            )));
        }
        if !models.iter().any(|existing| existing == model) {
            models.push(model.to_string());
        }
    }
    let default_model = match default_model {
        Some(raw) => {
            let trimmed = raw.trim();
            if !is_valid_alias(trimmed) {
                return Err(AiGatewayError::validation(format!(
                    "defaultModel `{trimmed}` must match ^[a-z][a-z0-9._-]{{0,63}}$"
                )));
            }
            if !models.iter().any(|existing| existing == trimmed) {
                return Err(AiGatewayError::validation(
                    "defaultModel must be part of allowedModels",
                ));
            }
            Some(trimmed.to_string())
        }
        None => None,
    };
    if enabled && require_models_when_enabled && models.is_empty() {
        return Err(AiGatewayError::validation(
            "an enabled policy requires at least one allowed model",
        ));
    }
    if !(1..=64).contains(&max_concurrent_streams) {
        return Err(AiGatewayError::validation(
            "maxConcurrentStreams must be within 1..=64",
        ));
    }
    if rpm_limit > 1_000_000 {
        return Err(AiGatewayError::validation(
            "rpmLimit must be within 0..=1000000",
        ));
    }
    if daily_request_limit > i64::MAX as u64 {
        return Err(AiGatewayError::validation(
            "dailyRequestLimit is too large",
        ));
    }
    if daily_token_limit > i64::MAX as u64 {
        return Err(AiGatewayError::validation("dailyTokenLimit is too large"));
    }
    if !(1..=1_000_000).contains(&max_tokens_per_request) {
        return Err(AiGatewayError::validation(
            "maxTokensPerRequest must be within 1..=1000000",
        ));
    }
    Ok(QuotaConfig {
        default_model,
        allowed_models: models,
        max_concurrent_streams,
        rpm_limit,
        daily_request_limit,
        daily_token_limit,
        max_tokens_per_request,
    })
}

pub(super) fn allow_sliding(
    buckets: &Mutex<HashMap<String, VecDeque<DateTime<Utc>>>>,
    key: &str,
    now: DateTime<Utc>,
    limit: usize,
) -> bool {
    let mut buckets = buckets
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let queue = buckets.entry(key.to_string()).or_default();
    while queue
        .front()
        .is_some_and(|stamp| now.signed_duration_since(*stamp) >= ChronoDuration::seconds(60))
    {
        queue.pop_front();
    }
    if queue.len() >= limit.max(1) {
        false
    } else {
        queue.push_back(now);
        true
    }
}

fn clear_sliding_key(buckets: &Mutex<HashMap<String, VecDeque<DateTime<Utc>>>>, key: &str) {
    let mut buckets = buckets
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    buckets.remove(key);
}

impl AiGateway {
    pub(super) fn reserve_daily(
        &self,
        policy: &PrincipalPolicy,
        day_start: &str,
        day_end: &str,
        reserved_tokens: u64,
    ) -> Result<(), Option<(&'static str, String)>> {
        let mut reservations = match self.inner.reservations.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let (used_requests, used_tokens) = match daily_usage(
            &self.inner.db,
            policy.audit_type,
            &policy.audit_id,
            day_start,
            day_end,
        ) {
            Ok(usage) => usage,
            Err(_) => return Err(None),
        };
        let reservation = reservations.entry(policy.quota_key.clone()).or_default();
        let active_requests = reservation.active_requests;
        let active_tokens = reservation.reserved_tokens;
        if policy.daily_request_limit > 0
            && used_requests.saturating_add(active_requests).saturating_add(1)
                > policy.daily_request_limit
        {
            return Err(Some((
                "daily_request_limit",
                "daily request quota exceeded".to_string(),
            )));
        }
        if policy.daily_token_limit > 0
            && used_tokens
                .saturating_add(active_tokens)
                .saturating_add(reserved_tokens)
                > policy.daily_token_limit
        {
            return Err(Some((
                "daily_token_limit",
                "daily token budget exceeded".to_string(),
            )));
        }
        reservation.active_requests = reservation.active_requests.saturating_add(1);
        reservation.reserved_tokens = reservation.reserved_tokens.saturating_add(reserved_tokens);
        Ok(())
    }

    pub(super) fn release_daily(&self, quota_key: &str, reserved_tokens: u64) {
        let mut reservations = self
            .inner
            .reservations
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(reservation) = reservations.get_mut(quota_key) {
            reservation.active_requests = reservation.active_requests.saturating_sub(1);
            reservation.reserved_tokens = reservation.reserved_tokens.saturating_sub(reserved_tokens);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn trigger_if_exceeded_after_settlement(
        &self,
        policy: &PrincipalPolicy,
        audit_type: AuditPrincipalType,
        audit_id: &str,
        now: DateTime<Utc>,
        day_key: &str,
        day_start: &str,
        day_end: &str,
    ) -> Result<(), AiGatewayError> {
        let (used_requests, used_tokens) =
            daily_usage(&self.inner.db, audit_type, audit_id, day_start, day_end)?;
        let request_breach =
            policy.daily_request_limit > 0 && used_requests > policy.daily_request_limit;
        let token_breach = policy.daily_token_limit > 0 && used_tokens > policy.daily_token_limit;
        let code = if request_breach {
            "daily_request_limit"
        } else if token_breach {
            "daily_token_limit"
        } else {
            return Ok(());
        };
        self.trigger_circuit_break(
            audit_type,
            audit_id,
            &policy.quota_key,
            now,
            day_key,
            code,
        )
    }

    // -- Usage summary -----------------------------------------------------

    /// Aggregates the current local natural day's forwarded requests
    /// (`entry_type = 'ai_proxy'` with an upstream provider; both successful
    /// and upstream-failed forwards are counted) from `gateway_audit_ledger`.
    /// Quota limits come from `script_ai_policies` / `external_callers`; a
    /// configured limit of `0` means unlimited and maps to `None`.
    pub fn usage_summary(&self) -> Result<GatewayUsageSummary, AiGatewayError> {
        let now = self.inner.clock.now();
        let (date, day_start, day_end) = local_day_info(now);
        let rows = self.inner.db.read_json(
            "SELECT principal_type AS principal_type, principal_id AS principal_id,
                    COUNT(*) AS requests,
                    COALESCE(SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END), 0)
                        AS error_requests,
                    COALESCE(SUM(COALESCE(input_tokens, 0)), 0) AS input_tokens,
                    COALESCE(SUM(COALESCE(output_tokens, 0)), 0) AS output_tokens
             FROM gateway_audit_ledger
             WHERE entry_type = 'ai_proxy' AND upstream_provider IS NOT NULL
               AND created_at >= ?1 AND created_at < ?2
             GROUP BY principal_type, principal_id
             ORDER BY principal_id",
            &[&day_start, &day_end],
        )?;

        let caller_rows = self.inner.db.read_json(
            "SELECT id, name, daily_request_limit, daily_token_limit
             FROM external_callers",
            &[],
        )?;
        let mut callers: HashMap<String, (String, Option<u64>, Option<u64>)> = HashMap::new();
        for row in &caller_rows {
            callers.insert(
                row_text(row, "id"),
                (
                    row_text(row, "name"),
                    positive_limit(row_i64(row, "daily_request_limit")),
                    positive_limit(row_i64(row, "daily_token_limit")),
                ),
            );
        }
        let script_rows = self.inner.db.read_json(
            "SELECT r.id AS id, r.name AS name,
                    p.daily_request_limit AS daily_request_limit,
                    p.daily_token_limit AS daily_token_limit
             FROM registered_scripts r
             LEFT JOIN script_ai_policies p ON p.registration_id = r.id",
            &[],
        )?;
        let mut scripts: HashMap<String, (String, Option<u64>, Option<u64>)> = HashMap::new();
        for row in &script_rows {
            scripts.insert(
                row_text(row, "id"),
                (
                    row_text(row, "name"),
                    positive_limit(row_i64(row, "daily_request_limit")),
                    positive_limit(row_i64(row, "daily_token_limit")),
                ),
            );
        }

        let mut principals = Vec::with_capacity(rows.len());
        let mut total_requests = 0u64;
        let mut error_requests = 0u64;
        let mut total_input_tokens = 0u64;
        let mut total_output_tokens = 0u64;
        for row in &rows {
            let principal_type = row_text(row, "principal_type");
            let principal_id = row_text(row, "principal_id");
            let requests = row_i64(row, "requests").max(0) as u64;
            let errors = row_i64(row, "error_requests").max(0) as u64;
            let input_tokens = row_i64(row, "input_tokens").max(0) as u64;
            let output_tokens = row_i64(row, "output_tokens").max(0) as u64;
            let (principal_name, daily_request_limit, daily_token_limit) = match principal_type
                .as_str()
            {
                "external_caller" => callers
                    .get(&principal_id)
                    .map(|(name, request_limit, token_limit)| {
                        (Some(name.clone()), *request_limit, *token_limit)
                    })
                    .unwrap_or((None, None, None)),
                "run_scoped_script" | "plugin" => scripts
                    .get(&principal_id)
                    .map(|(name, request_limit, token_limit)| {
                        (Some(name.clone()), *request_limit, *token_limit)
                    })
                    .unwrap_or((None, None, None)),
                _ => (None, None, None),
            };
            total_requests = total_requests.saturating_add(requests);
            error_requests = error_requests.saturating_add(errors);
            total_input_tokens = total_input_tokens.saturating_add(input_tokens);
            total_output_tokens = total_output_tokens.saturating_add(output_tokens);
            principals.push(GatewayPrincipalUsage {
                principal_id,
                principal_name,
                requests,
                input_tokens,
                output_tokens,
                daily_request_limit,
                daily_token_limit,
            });
        }
        principals.sort_by(|left, right| left.principal_id.cmp(&right.principal_id));
        Ok(GatewayUsageSummary {
            date,
            total_requests,
            error_requests,
            total_input_tokens,
            total_output_tokens,
            principals,
        })
    }

    // -- Circuit state -----------------------------------------------------

    pub(super) fn load_circuit_state(&self) -> Result<HashMap<String, CircuitEntry>, AiGatewayError> {
        let rows = self.inner.db.read_json(
            "SELECT value_json FROM settings WHERE key = ?1",
            &[&CIRCUIT_STATE_KEY],
        )?;
        let Some(raw) = rows
            .first()
            .and_then(|row| row.get("value_json"))
            .and_then(Value::as_str)
        else {
            return Ok(HashMap::new());
        };
        Ok(serde_json::from_str::<HashMap<String, CircuitEntry>>(raw).unwrap_or_default())
    }

    fn save_circuit_state(
        &self,
        state: &HashMap<String, CircuitEntry>,
    ) -> Result<(), AiGatewayError> {
        let encoded = serde_json::to_string(state)
            .map_err(|error| AiGatewayError::storage(error.to_string()))?;
        self.inner.db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO settings (key, value_json) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
                params![CIRCUIT_STATE_KEY, encoded],
            )?;
            Ok(())
        })?;
        Ok(())
    }

    pub(super) fn trigger_circuit_break(
        &self,
        audit_type: AuditPrincipalType,
        audit_id: &str,
        quota_key: &str,
        _now: DateTime<Utc>,
        day_key: &str,
        reason_code: &str,
    ) -> Result<(), AiGatewayError> {
        let mut state = self.load_circuit_state()?;
        let already_alerted = state
            .get(quota_key)
            .is_some_and(|entry| entry.day == day_key && entry.broken);
        if already_alerted {
            return Ok(());
        }
        state.insert(
            quota_key.to_string(),
            CircuitEntry {
                day: day_key.to_string(),
                broken: true,
            },
        );
        self.save_circuit_state(&state)?;
        let reason = if reason_code == "daily_token_limit" {
            "token budget"
        } else {
            "request quota"
        };
        let event = NotificationEvent {
            source: NotificationSource::System,
            level: NotificationLevel::Warning,
            title: "AI gateway daily quota circuit broken".to_string(),
            message: format!(
                "Daily {reason} exceeded for {} ({audit_type})",
                sanitize_text(audit_id, 64),
                audit_type = audit_type.as_str()
            ),
            activation: NotificationActivation::new(
                NotificationEntityType::Gateway,
                "gateway",
                None,
            ),
        };
        let sink = self
            .inner
            .notification_sink
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(sink) = sink {
            sink.publish(event);
        }
        Ok(())
    }

    pub(super) fn refresh_circuit_recovery(
        &self,
        quota_key: &str,
        audit_type: AuditPrincipalType,
        audit_id: &str,
        daily_request_limit: u64,
        daily_token_limit: u64,
    ) -> Result<(), AiGatewayError> {
        let now = self.inner.clock.now();
        let (day_key, day_start, day_end) = local_day_info(now);
        let mut state = self.load_circuit_state()?;
        let Some(entry) = state.get(quota_key).cloned() else {
            return Ok(());
        };
        let recovered = if entry.day != day_key || !entry.broken {
            true
        } else {
            let (requests, tokens) =
                daily_usage(&self.inner.db, audit_type, audit_id, &day_start, &day_end)?;
            let request_ok = daily_request_limit == 0 || requests <= daily_request_limit;
            let token_ok = daily_token_limit == 0 || tokens <= daily_token_limit;
            request_ok && token_ok
        };
        if recovered {
            state.remove(quota_key);
            self.save_circuit_state(&state)?;
        }
        Ok(())
    }
}

fn positive_limit(value: i64) -> Option<u64> {
    (value > 0).then_some(value as u64)
}

fn daily_usage(
    db: &Database,
    audit_type: AuditPrincipalType,
    audit_id: &str,
    day_start: &str,
    day_end: &str,
) -> Result<(u64, u64), AiGatewayError> {
    let rows = db.read_json(
        "SELECT COUNT(*) AS requests,
                COALESCE(SUM(COALESCE(input_tokens, 0) + COALESCE(output_tokens, 0)), 0) AS tokens
         FROM gateway_audit_ledger
         WHERE principal_type = ?1 AND principal_id = ?2
           AND entry_type = 'ai_proxy' AND upstream_provider IS NOT NULL
           AND created_at >= ?3 AND created_at < ?4",
        &[&audit_type.as_str(), &audit_id, &day_start, &day_end],
    )?;
    let Some(row) = rows.first() else {
        return Ok((0, 0));
    };
    Ok((
        row_i64(row, "requests").max(0) as u64,
        row_i64(row, "tokens").max(0) as u64,
    ))
}
