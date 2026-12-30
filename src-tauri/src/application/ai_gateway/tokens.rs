//! Run-scoped `PM_AI_TOKEN` issuance, lease storage, preparation and
//! revocation.

use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunToken {
    pub token: String,
    pub token_hash: String,
    pub registration_id: String,
    pub run_id: String,
    pub issued_at: String,
    pub expires_at: String,
}

#[derive(Clone)]
pub struct PreparedRunGateway {
    pub context: AiGatewayContext,
    pub token: RunToken,
}

impl AiGateway {
    // -- Run-scoped tokens ------------------------------------------------

    pub fn issue_run_token(
        &self,
        registration_id: &str,
        run_id: &str,
    ) -> Result<RunToken, AiGatewayError> {
        let token = generate_token("pmai_")?;
        let token_hash = sha256_hex(&token);
        let issued_at = self.inner.clock.now();
        let ttl = ChronoDuration::from_std(self.inner.options.run_token_ttl)
            .unwrap_or_else(|_| ChronoDuration::seconds(DEFAULT_RUN_TOKEN_TTL_SECONDS as i64));
        let expires_at = issued_at + ttl;
        {
            let mut tokens = self
                .inner
                .run_tokens
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            // A re-issued run replaces previous live leases for the same run.
            for entry in tokens.values_mut() {
                if entry.run_id == run_id && entry.registration_id == registration_id {
                    entry.revoked = true;
                }
            }
            tokens.insert(
                token_hash.clone(),
                RunTokenEntry {
                    registration_id: registration_id.to_string(),
                    run_id: run_id.to_string(),
                    issued_at,
                    expires_at,
                    revoked: false,
                },
            );
        }
        Ok(RunToken {
            token,
            token_hash,
            registration_id: registration_id.to_string(),
            run_id: run_id.to_string(),
            issued_at: format_ts(issued_at),
            expires_at: format_ts(expires_at),
        })
    }

    pub fn revoke_run_token(&self, token: &str) -> bool {
        let hash = sha256_hex(token);
        let mut tokens = self
            .inner
            .run_tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match tokens.get_mut(&hash) {
            Some(entry) if !entry.revoked => {
                entry.revoked = true;
                true
            }
            _ => false,
        }
    }

    pub fn revoke_run(&self, run_id: &str) -> usize {
        let mut tokens = self
            .inner
            .run_tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut revoked = 0usize;
        for entry in tokens.values_mut() {
            if entry.run_id == run_id && !entry.revoked {
                entry.revoked = true;
                revoked += 1;
            }
        }
        revoked
    }

    pub fn revoke_registration(&self, registration_id: &str) -> usize {
        let mut tokens = self
            .inner
            .run_tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut revoked = 0usize;
        for entry in tokens.values_mut() {
            if entry.registration_id == registration_id && !entry.revoked {
                entry.revoked = true;
                revoked += 1;
            }
        }
        revoked
    }

    pub fn revoke_all_run_tokens(&self) -> usize {
        let mut tokens = self
            .inner
            .run_tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut revoked = 0usize;
        for entry in tokens.values_mut() {
            if !entry.revoked {
                entry.revoked = true;
                revoked += 1;
            }
        }
        revoked
    }

    pub fn active_run_token_count(&self) -> usize {
        let now = self.inner.clock.now();
        self.inner
            .run_tokens
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .filter(|entry| !entry.revoked && entry.expires_at > now)
            .count()
    }

    /// Prepare the optional AI gateway context/env material for a managed
    /// process run. Only active gateway settings + an enabled ScriptAiPolicy
    /// grant any token; the token is bound to this run/registration and is
    /// revoked on process exit / application shutdown.
    pub fn prepare_run_gateway(
        &self,
        registration_id: &str,
        run_id: &str,
        manifest_allows_gateway: bool,
    ) -> Option<PreparedRunGateway> {
        if !manifest_allows_gateway {
            return None;
        }
        let settings = self.get_gateway_settings().ok()?;
        if !settings.enabled {
            return None;
        }
        let policy = self.get_script_ai_policy(registration_id).ok()??;
        if !policy.enabled || policy.allowed_models.is_empty() {
            return None;
        }
        let token = self.issue_run_token(registration_id, run_id).ok()?;
        let allowed_refs: Vec<&str> = policy.allowed_models.iter().map(String::as_str).collect();
        let base_url = format!("http://127.0.0.1:{}/v1", settings.port);
        let context = AiGatewayContext::new(
            base_url,
            policy.default_model.as_deref(),
            &allowed_refs,
            Some(&token.token),
        );
        Some(PreparedRunGateway { context, token })
    }
}
