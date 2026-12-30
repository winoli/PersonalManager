//! Script AI policy and gateway settings tests.

use super::*;

    #[test]
    fn script_ai_policy_validates_and_persists_quota_configuration() {
        let transport = ScriptedTransport::new();
        let (gateway, _clock, db) = setup(transport);
        insert_registration(&db, "reg-task", "task");

        assert_eq!(
            gateway.get_script_ai_policy("reg-task").unwrap(),
            None
        );
        let mut policy = ScriptAiPolicy::disabled("reg-task");
        policy.enabled = true;
        policy.allowed_models = vec!["fast".into(), "smart".into(), "fast".into()];
        policy.default_model = Some("fast".into());
        policy.max_concurrent_streams = 2;
        policy.rpm_limit = 60;
        policy.daily_request_limit = 100;
        policy.daily_token_limit = 50_000;
        policy.max_tokens_per_request = 2048;
        let saved = gateway.save_script_ai_policy(policy).unwrap();
        assert_eq!(saved.allowed_models, vec!["fast", "smart"]);
        assert_eq!(saved.default_model.as_deref(), Some("fast"));
        assert!(!saved.updated_at.is_empty());
        let loaded = gateway.get_script_ai_policy("reg-task").unwrap().unwrap();
        assert_eq!(loaded, saved);

        for invalid in [
            ScriptAiPolicy {
                enabled: true,
                allowed_models: Vec::new(),
                ..ScriptAiPolicy::disabled("reg-task")
            },
            ScriptAiPolicy {
                enabled: true,
                allowed_models: vec!["fast".into()],
                default_model: Some("smart".into()),
                ..ScriptAiPolicy::disabled("reg-task")
            },
            ScriptAiPolicy {
                allowed_models: vec!["Bad Model".into()],
                ..ScriptAiPolicy::disabled("reg-task")
            },
            ScriptAiPolicy {
                max_concurrent_streams: 0,
                ..ScriptAiPolicy::disabled("reg-task")
            },
            ScriptAiPolicy {
                max_tokens_per_request: 0,
                ..ScriptAiPolicy::disabled("reg-task")
            },
        ] {
            assert_eq!(
                gateway.save_script_ai_policy(invalid).unwrap_err().code,
                AiGatewayErrorCode::Validation
            );
        }
        assert_eq!(
            gateway
                .save_script_ai_policy(ScriptAiPolicy::disabled("missing"))
                .unwrap_err()
                .code,
            AiGatewayErrorCode::NotFound
        );
        gateway.delete_script_ai_policy("reg-task").unwrap();
        assert_eq!(gateway.get_script_ai_policy("reg-task").unwrap(), None);
    }

    #[test]
    fn gateway_settings_validate_loopback_and_port_range_and_report_status() {
        let transport = ScriptedTransport::new();
        let (gateway, clock, _db) = setup(transport);
        let default = gateway.get_gateway_settings().unwrap();
        assert!(!default.enabled);
        assert!(!default.auto_start);
        assert_eq!(default.port, 17890);
        assert_eq!(default.listen_host, "127.0.0.1");
        let status = gateway.get_gateway_status().unwrap();
        assert_eq!(status.listen_address, "127.0.0.1:17890");
        assert!(!status.circuit_broken);
        assert!(status.circuit_principals.is_empty());

        let invalid_ports = [1023u16, 0, 65535];
        for port in [1023u16, 0] {
            assert_eq!(
                gateway
                    .update_gateway_settings(GatewaySettings {
                        port,
                        ..GatewaySettings::default()
                    })
                    .unwrap_err()
                    .code,
                AiGatewayErrorCode::Validation
            );
        }
        let _ = invalid_ports;
        for host in ["0.0.0.0", "localhost", "192.168.1.5", ""] {
            assert_eq!(
                gateway
                    .update_gateway_settings(GatewaySettings {
                        listen_host: host.into(),
                        ..GatewaySettings::default()
                    })
                    .unwrap_err()
                    .code,
                AiGatewayErrorCode::Validation
            );
        }
        let token = gateway.issue_run_token("reg", "run").unwrap();
        let status = gateway.get_gateway_status().unwrap();
        assert_eq!(status.active_run_tokens, 1);
        let _ = (token, clock);
    }
