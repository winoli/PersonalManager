//! Capability service lifecycle control (start / stop / restart / status).

use super::{
    row_text, service_trigger_for, CapabilitiesService, CapabilityCaller, CapabilityError,
    GatewayCapabilityKind, ServiceControlReceipt,
};
use serde_json::{json, Value};
use std::time::Instant;

impl CapabilitiesService {
    // -- Service control ---------------------------------------------------

    pub fn service_start(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
    ) -> Result<ServiceControlReceipt, CapabilityError> {
        let started = Instant::now();
        let result = self.service_start_inner(caller, registration_id);
        self.audit_ok(
            caller,
            "service.start",
            Some(registration_id),
            202,
            result,
            started,
        )
    }

    fn service_start_inner(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
    ) -> Result<ServiceControlReceipt, CapabilityError> {
        let (registration, _) =
            self.require_target_grant(caller, registration_id, GatewayCapabilityKind::Trigger)?;
        if row_text(&registration, "kind") != "service" {
            return Err(CapabilityError::not_found(
                "service registration was not found",
            ));
        }
        let before = self.services.snapshot(registration_id)?;
        if let Some(before) = before.as_ref() {
            if service_is_running_or_starting(&before.state) {
                return Ok(ServiceControlReceipt {
                    outcome: "already_running".to_string(),
                    session_id: before.session_id.clone(),
                });
            }
        }
        let snapshot = self
            .services
            .start(registration_id, service_trigger_for(caller))?;
        Ok(ServiceControlReceipt {
            outcome: "started".to_string(),
            session_id: snapshot.session_id,
        })
    }

    pub fn service_stop(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
    ) -> Result<ServiceControlReceipt, CapabilityError> {
        let started = Instant::now();
        let result = self.service_stop_inner(caller, registration_id);
        self.audit_ok(
            caller,
            "service.stop",
            Some(registration_id),
            202,
            result,
            started,
        )
    }

    fn service_stop_inner(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
    ) -> Result<ServiceControlReceipt, CapabilityError> {
        let (registration, _) =
            self.require_target_grant(caller, registration_id, GatewayCapabilityKind::Stop)?;
        if row_text(&registration, "kind") != "service" {
            return Err(CapabilityError::not_found(
                "service registration was not found",
            ));
        }
        let snapshot = self.services.stop(registration_id)?;
        Ok(ServiceControlReceipt {
            outcome: "stopped".to_string(),
            session_id: snapshot.session_id,
        })
    }

    pub fn service_restart(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
    ) -> Result<ServiceControlReceipt, CapabilityError> {
        let started = Instant::now();
        let result = self.service_restart_inner(caller, registration_id);
        self.audit_ok(
            caller,
            "service.restart",
            Some(registration_id),
            202,
            result,
            started,
        )
    }

    fn service_restart_inner(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
    ) -> Result<ServiceControlReceipt, CapabilityError> {
        let (registration, _) =
            self.require_target_grant(caller, registration_id, GatewayCapabilityKind::Restart)?;
        if row_text(&registration, "kind") != "service" {
            return Err(CapabilityError::not_found(
                "service registration was not found",
            ));
        }
        let snapshot = self.services.restart(registration_id)?;
        Ok(ServiceControlReceipt {
            outcome: "restarted".to_string(),
            session_id: snapshot.session_id,
        })
    }

    pub fn service_status(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
    ) -> Result<Value, CapabilityError> {
        let started = Instant::now();
        let result = self.service_status_inner(caller, registration_id);
        self.audit_ok(
            caller,
            "service.status",
            Some(registration_id),
            200,
            result,
            started,
        )
    }

    fn service_status_inner(
        &self,
        caller: &CapabilityCaller,
        registration_id: &str,
    ) -> Result<Value, CapabilityError> {
        self.ensure_caller_active(caller)?;
        let registration = self.live_registration(registration_id)?;
        if row_text(&registration, "kind") != "service" {
            return Err(CapabilityError::not_found(
                "service registration was not found",
            ));
        }
        let grants = self.grants_for(caller, registration_id)?;
        if !grants.any() {
            return Err(CapabilityError::not_found(
                "service registration was not found",
            ));
        }
        let snapshot = self.services.snapshot(registration_id)?;
        if !grants.read {
            if !grants.trigger {
                return Err(CapabilityError::acl_denied());
            }
            let Some(snapshot) = snapshot.as_ref() else {
                return Err(CapabilityError::not_found(
                    "service registration was not found",
                ));
            };
            let Some(session_id) = snapshot.session_id.as_deref() else {
                return Err(CapabilityError::not_found(
                    "service registration was not found",
                ));
            };
            let rows = self.db.read_json(
                "SELECT caller_id FROM service_sessions WHERE id = ?1",
                &[&session_id],
            )?;
            let owned = rows
                .first()
                .and_then(|row| row.get("caller_id"))
                .and_then(Value::as_str)
                .is_some_and(|caller_id| caller_id == caller.caller_id);
            if !owned {
                return Err(CapabilityError::not_found(
                    "service registration was not found",
                ));
            }
        }
        let value = match snapshot {
            Some(snapshot) => json!({
                "registrationId": registration_id,
                "manifestId": row_text(&registration, "manifest_id"),
                "name": row_text(&registration, "name"),
                "kind": "service",
                "state": serde_json::to_value(snapshot.state).unwrap_or(Value::Null),
                "sessionId": snapshot.session_id,
                "readyUrl": snapshot.ready.as_ref().map(|ready| ready.url.clone()),
            }),
            None => json!({
                "registrationId": registration_id,
                "manifestId": row_text(&registration, "manifest_id"),
                "name": row_text(&registration, "name"),
                "kind": "service",
                "state": "stopped",
                "sessionId": Value::Null,
                "readyUrl": Value::Null,
            }),
        };
        Ok(value)
    }
}

fn service_is_running_or_starting(state: &crate::domain::service_state::ServiceState) -> bool {
    use crate::domain::service_state::ServiceState;
    matches!(
        state,
        ServiceState::Starting | ServiceState::Ready | ServiceState::RunningNotReady
    )
}
