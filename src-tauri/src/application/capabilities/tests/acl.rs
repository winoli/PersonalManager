use super::audit_text;
use crate::application::ai_gateway::{GatewayAuditQuery, GatewayEntryType};
use crate::application::capabilities::test_support::{Harness, T0};
use crate::application::capabilities::CapabilityErrorCode;
use serde_json::{json, Map};

    #[test]
    fn capabilities_authenticate_external_callers_and_reject_run_tokens_or_revoked_callers() {
        let h = Harness::new("cap-auth");
        let bad = h
            .capabilities
            .authenticate("not-a-token", GatewayEntryType::HttpApi)
            .unwrap_err();
        assert_eq!(bad.code, CapabilityErrorCode::Unauthorized);
        assert_eq!(bad.status_code(), 401);

        let run_token = h
            .ai_gateway
            .issue_run_token(&h.task_registration, "run-cap")
            .unwrap()
            .token;
        for entry in [GatewayEntryType::HttpApi, GatewayEntryType::Mcp] {
            let error = h.capabilities.authenticate(&run_token, entry).unwrap_err();
            assert_eq!(error.code, CapabilityErrorCode::Forbidden);
            assert_eq!(error.status_code(), 403);
        }

        let caller = h
            .capabilities
            .authenticate(&h.caller_token, GatewayEntryType::HttpApi)
            .unwrap();
        assert_eq!(caller.caller_id, h.caller_id);
        assert_eq!(caller.name, "Bot");
        assert_eq!(caller.entry_type, GatewayEntryType::HttpApi);
        let mcp_caller = h
            .capabilities
            .authenticate(&h.caller_token, GatewayEntryType::Mcp)
            .unwrap();
        assert_eq!(mcp_caller.entry_type, GatewayEntryType::Mcp);

        // Disabled / revoked external caller is rejected immediately.
        h.ai_gateway
            .set_external_caller_enabled(&h.caller_id, false)
            .unwrap();
        let disabled = h
            .capabilities
            .authenticate(&h.caller_token, GatewayEntryType::HttpApi)
            .unwrap_err();
        assert_eq!(disabled.code, CapabilityErrorCode::Unauthorized);
        assert!(h.capabilities.targets(&caller).unwrap_err().code == CapabilityErrorCode::Unauthorized);

        // Failed auth attempts are audited without token material.
        let ledger = audit_text(&h);
        assert!(ledger.contains("authenticate"));
        assert!(!ledger.contains("not-a-token"));
        assert!(!ledger.contains(&run_token));
        assert!(!ledger.contains(&h.caller_token));
    }

    #[test]
    fn task_acl_triggers_reads_stops_ownership_and_audit_are_enforced() {
        let h = Harness::new("cap-task-acl");
        let caller = h
            .capabilities
            .authenticate(&h.caller_token, GatewayEntryType::HttpApi)
            .unwrap();
        let second = h
            .capabilities
            .authenticate(&h.second_caller_token, GatewayEntryType::Mcp)
            .unwrap();

        // Default deny: nothing listed, run/target denied with audit.
        assert!(h.capabilities.targets(&caller).unwrap().is_empty());
        let denied = h
            .capabilities
            .run_task(&caller, &h.task_registration, None, None)
            .unwrap_err();
        assert_eq!(denied.code, CapabilityErrorCode::AclDenied);
        let records = h
            .ai_gateway
            .list_gateway_audit(GatewayAuditQuery {
                principal_id: Some(h.caller_id.clone()),
                ..Default::default()
            })
            .unwrap();
        let rejection = records
            .iter()
            .find(|record| record.action == "task.run")
            .unwrap();
        assert_eq!(rejection.status_code, 403);
        assert_eq!(rejection.error_code.as_deref(), Some("acl_denied"));
        assert_eq!(
            rejection.target_registration_id.as_deref(),
            Some(h.task_registration.as_str())
        );
        assert_eq!(rejection.entry_type, GatewayEntryType::HttpApi);

        // Grant read + trigger only to task A.
        h.grant(&h.caller_id, &h.task_registration, true, true, false);
        let targets = h.capabilities.targets(&caller).unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].registration_id, h.task_registration);
        assert_eq!(targets[0].kind, "task");
        assert!(targets[0].grants.read && targets[0].grants.trigger);
        assert!(!targets[0].grants.stop);

        // Trigger with idempotency key and audited principal/target.
        let mut inputs = Map::new();
        inputs.insert("message".into(), json!("SECRET-TASK-INPUT-MARKER"));
        let receipt = h
            .capabilities
            .run_task(
                &caller,
                &h.task_registration,
                Some(inputs),
                Some("idem-cap-1"),
            )
            .unwrap();
        assert_eq!(receipt.outcome, "started");
        let execution_id = h.wait_execution_terminal(&receipt.request_id);
        assert_eq!(Some(execution_id.clone()), receipt.execution_id);

        let request_rows = h
            .db
            .read_json(
                "SELECT trigger_type, principal_type, principal_id
                 FROM task_requests WHERE id = ?1",
                &[&receipt.request_id],
            )
            .unwrap();
        assert_eq!(request_rows[0]["trigger_type"], "api");
        assert_eq!(request_rows[0]["principal_type"], "external_caller");
        assert_eq!(request_rows[0]["principal_id"], h.caller_id.as_str());

        let request = h
            .capabilities
            .get_request(&caller, &receipt.request_id)
            .unwrap();
        assert_eq!(request["requestId"], receipt.request_id);
        assert_eq!(request["status"], "started");
        assert_eq!(
            h.capabilities
                .get_execution(&caller, &execution_id)
                .unwrap()["executionId"],
            execution_id
        );
        let ledger = audit_text(&h);
        assert!(ledger.contains("\"action\":\"task.run\""));
        assert!(ledger.contains("\"status_code\":202"));
        assert!(ledger.contains(h.caller_id.as_str()));
        assert!(ledger.contains(h.task_registration.as_str()));
        assert!(!ledger.contains("SECRET-TASK-INPUT-MARKER"));
        assert!(!ledger.contains("idem-cap-1"));

        // Second caller has no grant: object existence is hidden (404).
        assert_eq!(
            h.capabilities
                .get_request(&second, &receipt.request_id)
                .unwrap_err()
                .code,
            CapabilityErrorCode::NotFound
        );
        assert_eq!(
            h.capabilities
                .get_execution(&second, &execution_id)
                .unwrap_err()
                .code,
            CapabilityErrorCode::NotFound
        );
        assert_eq!(
            h.capabilities
                .run_task(&second, &h.task_registration, None, None)
                .unwrap_err()
                .code,
            CapabilityErrorCode::AclDenied
        );
        assert_eq!(
            h.capabilities
                .run_task(&caller, &h.other_task_registration, None, None)
                .unwrap_err()
                .code,
            CapabilityErrorCode::AclDenied
        );

        // Trigger-only caller sees only its own requests/executions.
        h.grant(&h.second_caller_id, &h.task_registration, false, true, false);
        assert_eq!(
            h.capabilities
                .get_request(&second, &receipt.request_id)
                .unwrap_err()
                .code,
            CapabilityErrorCode::NotFound
        );
        assert_eq!(
            h.capabilities
                .get_execution(&second, &execution_id)
                .unwrap_err()
                .code,
            CapabilityErrorCode::NotFound
        );
        let own = h
            .capabilities
            .run_task(&second, &h.task_registration, None, None)
            .unwrap();
        let own_execution = h.wait_execution_terminal(&own.request_id);
        assert_eq!(
            h.capabilities
                .get_request(&second, &own.request_id)
                .unwrap()["requestId"],
            own.request_id
        );
        assert_eq!(
            h.capabilities
                .get_execution(&second, &own_execution)
                .unwrap()["executionId"],
            own_execution
        );
        let second_rows = h
            .db
            .read_json(
                "SELECT trigger_type FROM task_requests WHERE id = ?1",
                &[&own.request_id],
            )
            .unwrap();
        assert_eq!(second_rows[0]["trigger_type"], "mcp");

        // Stop/cancel requires an explicit stop grant.
        assert_eq!(
            h.capabilities
                .cancel_request(&second, &own.request_id)
                .unwrap_err()
                .code,
            CapabilityErrorCode::AclDenied
        );
        assert_eq!(
            h.capabilities
                .stop_execution(&second, &own_execution)
                .unwrap_err()
                .code,
            CapabilityErrorCode::AclDenied
        );
        h.grant(&h.second_caller_id, &h.task_registration, false, true, true);
        // Object is terminal now; authorization passed and TaskService returns conflict.
        assert_eq!(
            h.capabilities
                .cancel_request(&second, &own.request_id)
                .unwrap_err()
                .code,
            CapabilityErrorCode::Conflict
        );
        assert_eq!(
            h.capabilities
                .stop_execution(&second, &own_execution)
                .unwrap_err()
                .code,
            CapabilityErrorCode::Conflict
        );

        // Revocation immediately exposes nothing and blocks new triggers.
        h.grant(&h.caller_id, &h.task_registration, false, false, false);
        assert!(h.capabilities.targets(&caller).unwrap().is_empty());
        assert_eq!(
            h.capabilities
                .run_task(&caller, &h.task_registration, None, None)
                .unwrap_err()
                .code,
            CapabilityErrorCode::AclDenied
        );
        assert_eq!(
            h.capabilities
                .get_request(&caller, &receipt.request_id)
                .unwrap_err()
                .code,
            CapabilityErrorCode::NotFound
        );
        assert_eq!(
            h.capabilities
                .get_execution(&caller, &execution_id)
                .unwrap_err()
                .code,
            CapabilityErrorCode::NotFound
        );
        // Invalid idempotency key is rejected as invalid argument.
        h.grant(&h.caller_id, &h.task_registration, true, true, true);
        assert_eq!(
            h.capabilities
                .run_task(&caller, &h.task_registration, None, Some("bad key!"))
                .unwrap_err()
                .code,
            CapabilityErrorCode::InvalidArgument
        );
        let _ = T0;
    }
