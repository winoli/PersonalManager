use crate::application::ai_gateway::GatewayEntryType;
use crate::application::capabilities::test_support::Harness;
use crate::application::capabilities::CapabilityErrorCode;

    #[test]
    fn service_control_requires_grants_and_reuses_service_service_receipts() {
        let h = Harness::new("cap-service");
        let caller = h
            .capabilities
            .authenticate(&h.caller_token, GatewayEntryType::HttpApi)
            .unwrap();
        let second = h
            .capabilities
            .authenticate(&h.second_caller_token, GatewayEntryType::Mcp)
            .unwrap();
        assert_eq!(
            h.capabilities
                .service_start(&caller, &h.service_registration)
                .unwrap_err()
                .code,
            CapabilityErrorCode::AclDenied
        );
        h.grant(&h.caller_id, &h.service_registration, true, true, false);
        assert_eq!(
            h.capabilities
                .service_restart(&caller, &h.service_registration)
                .unwrap_err()
                .code,
            CapabilityErrorCode::AclDenied
        );
        assert_eq!(
            h.capabilities
                .service_stop(&caller, &h.service_registration)
                .unwrap_err()
                .code,
            CapabilityErrorCode::AclDenied
        );

        let started = h
            .capabilities
            .service_start(&caller, &h.service_registration)
            .unwrap();
        assert_eq!(started.outcome, "started");
        assert!(started.session_id.is_some());
        let again = h
            .capabilities
            .service_start(&caller, &h.service_registration)
            .unwrap();
        assert_eq!(again.outcome, "already_running");
        assert_eq!(again.session_id, started.session_id);
        let status = h
            .capabilities
            .service_status(&caller, &h.service_registration)
            .unwrap();
        assert_eq!(status["registrationId"], h.service_registration);
        assert_eq!(status["kind"], "service");
        assert!(status["state"].is_string());
        assert_eq!(status["sessionId"], started.session_id.clone().unwrap());

        // Trigger-only second caller cannot observe/claim another caller's session.
        h.grant(
            &h.second_caller_id,
            &h.service_registration,
            false,
            true,
            false,
        );
        assert_eq!(
            h.capabilities
                .service_status(&second, &h.service_registration)
                .unwrap_err()
                .code,
            CapabilityErrorCode::NotFound
        );
        assert_eq!(
            h.capabilities
                .service_stop(&second, &h.service_registration)
                .unwrap_err()
                .code,
            CapabilityErrorCode::AclDenied
        );

        // Restart requires trigger+stop and returns the shared receipt.
        h.grant(&h.caller_id, &h.service_registration, true, true, true);
        h.grant(
            &h.second_caller_id,
            &h.service_registration,
            false,
            true,
            true,
        );
        let restarted = h
            .capabilities
            .service_restart(&caller, &h.service_registration)
            .unwrap();
        assert_eq!(restarted.outcome, "restarted");
        assert!(restarted.session_id.is_some());
        let restarted_by_second = h
            .capabilities
            .service_restart(&second, &h.service_registration)
            .unwrap();
        assert_eq!(restarted_by_second.outcome, "restarted");

        h.grant(&h.caller_id, &h.service_registration, true, true, true);
        let stopped = h
            .capabilities
            .service_stop(&caller, &h.service_registration)
            .unwrap();
        assert_eq!(stopped.outcome, "stopped");
    }
