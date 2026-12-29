//! Capability audit ledger helpers (`gateway_audit_ledger`).

use super::{
    format_ts, sanitize_audit_text, CapabilitiesService, CapabilityCaller, CapabilityError,
};
use crate::application::ai_gateway::GatewayEntryType;
use std::time::Instant;

impl CapabilitiesService {
    pub(super) fn audit_auth_failure(&self, entry: GatewayEntryType, error: &CapabilityError) {
        let started = Instant::now();
        let _ = self.insert_audit(
            "system",
            "unauthenticated",
            entry,
            "authenticate",
            None,
            None,
            error.status_code(),
            Some(error.code.as_str()),
            started,
        );
    }

    // -- Audit -------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn insert_audit(
        &self,
        principal_type: &str,
        principal_id: &str,
        entry: GatewayEntryType,
        action: &str,
        target_registration_id: Option<&str>,
        target_model: Option<&str>,
        status_code: u16,
        error_code: Option<&str>,
        started: Instant,
    ) -> Result<i64, CapabilityError> {
        let created_at = format_ts(self.clock.now());
        let duration_ms = started.elapsed().as_millis().min(i64::MAX as u128) as i64;
        let action = sanitize_audit_text(action, 100);
        let action = if action.is_empty() {
            "unknown".to_string()
        } else {
            action
        };
        let principal_id = sanitize_audit_text(principal_id, 128);
        let target_registration = target_registration_id.map(|text| sanitize_audit_text(text, 128));
        let target_model = target_model.map(|text| sanitize_audit_text(text, 64));
        let error_code = error_code.map(|text| sanitize_audit_text(text, 100));
        let id = self
            .db
            .with_write_txn(|tx| {
                tx.execute(
                    "INSERT INTO gateway_audit_ledger
                         (created_at, principal_type, principal_id, entry_type, action,
                          target_model, target_registration_id, upstream_provider,
                          upstream_model, duration_ms, input_tokens, output_tokens,
                          status_code, error_code)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, NULL, ?8, NULL, NULL, ?9, ?10)",
                    rusqlite::params![
                        created_at,
                        principal_type,
                        principal_id,
                        entry.as_str(),
                        action,
                        target_model,
                        target_registration,
                        duration_ms,
                        status_code as i64,
                        error_code,
                    ],
                )?;
                Ok(tx.last_insert_rowid())
            })
            .map_err(|error| CapabilityError::internal(error.to_string()))?;
        Ok(id)
    }

    fn audit_result<T>(
        &self,
        caller: &CapabilityCaller,
        action: &str,
        target_registration_id: Option<&str>,
        success_status: u16,
        result: &Result<T, CapabilityError>,
        started: Instant,
    ) {
        let (status, error_code) = match result {
            Ok(_) => (success_status, None),
            Err(error) => (error.status_code(), Some(error.code.as_str())),
        };
        if let Err(error) = self.insert_audit(
            caller.principal_type.as_str(),
            &caller.caller_id,
            caller.entry_type,
            action,
            target_registration_id,
            None,
            status,
            error_code,
            started,
        ) {
            tracing::warn!(%error, action, "failed to append gateway audit ledger entry");
        }
    }

    pub(super) fn audit_ok<T>(
        &self,
        caller: &CapabilityCaller,
        action: &str,
        target_registration_id: Option<&str>,
        success_status: u16,
        result: Result<T, CapabilityError>,
        started: Instant,
    ) -> Result<T, CapabilityError> {
        self.audit_result(
            caller,
            action,
            target_registration_id,
            success_status,
            &result,
            started,
        );
        result
    }
}
