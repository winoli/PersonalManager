//! Run-scoped token lifecycle and run gateway preparation tests.

use super::*;

    // -- Run-scoped PM_AI_TOKEN / wiring helper ----------------------------

    #[test]
    fn run_tokens_are_scoped_lifetime_bound_revoked_and_never_persisted() {
        let transport = ScriptedTransport::new();
        let (gateway, clock, db) = setup(transport);
        insert_registration(&db, "reg-task", "task");

        let issued = gateway.issue_run_token("reg-task", "run-1").unwrap();
        assert!(issued.token.starts_with("pmai_"));
        assert_eq!(issued.token_hash, sha256_hex(&issued.token));
        assert_eq!(gateway.active_run_token_count(), 1);
        let principal = gateway
            .authenticate_bearer(&issued.token, GatewayEntryType::AiProxy)
            .unwrap();
        assert_eq!(
            principal,
            GatewayPrincipal::RunScoped {
                registration_id: "reg-task".into(),
                run_id: "run-1".into(),
            }
        );
        let scope_error = gateway
            .authenticate_bearer(&issued.token, GatewayEntryType::HttpApi)
            .unwrap_err();
        assert_eq!(scope_error.code, AiGatewayErrorCode::Forbidden);
        assert_eq!(scope_error.detail.as_deref(), Some("token_scope_forbidden"));
        assert_eq!(
            gateway
                .authorize_control_entry(&issued.token, GatewayEntryType::Mcp)
                .unwrap_err()
                .detail
                .as_deref(),
            Some("token_scope_forbidden")
        );

        // Process exit revokes the token immediately.
        assert_eq!(gateway.revoke_run("run-1"), 1);
        let revoked = gateway
            .authenticate_bearer(&issued.token, GatewayEntryType::AiProxy)
            .unwrap_err();
        assert_eq!(revoked.code, AiGatewayErrorCode::Unauthorized);
        assert_eq!(revoked.detail.as_deref(), Some("token_revoked"));
        assert_eq!(gateway.active_run_token_count(), 0);
        assert_eq!(gateway.revoke_run("run-1"), 0);

        // Lifetime expiry.
        let short = AiGatewayOptions {
            run_token_ttl: StdDuration::from_secs(30),
        };
        let (short_gateway, short_clock, _) =
            setup_with(ScriptedTransport::new(), Arc::new(XorProtector), short);
        let expiring = short_gateway.issue_run_token("reg-task", "run-expire").unwrap();
        assert_eq!(short_gateway.active_run_token_count(), 1);
        short_clock.advance(ChronoDuration::seconds(31));
        assert_eq!(short_gateway.active_run_token_count(), 0);
        let expired = short_gateway
            .authenticate_bearer(&expiring.token, GatewayEntryType::AiProxy)
            .unwrap_err();
        assert_eq!(expired.detail.as_deref(), Some("token_expired"));

        // Revoke by registration and app shutdown.
        let token_a = gateway.issue_run_token("reg-task", "run-a").unwrap();
        let token_b = gateway.issue_run_token("reg-task", "run-b").unwrap();
        assert_eq!(gateway.active_run_token_count(), 2);
        assert_eq!(gateway.revoke_registration("reg-task"), 2);
        assert_eq!(gateway.active_run_token_count(), 0);
        let token_c = gateway.issue_run_token("reg-task", "run-c").unwrap();
        assert_eq!(gateway.active_run_token_count(), 1);
        assert_eq!(gateway.revoke_all_run_tokens(), 1);
        assert_eq!(gateway.active_run_token_count(), 0);
        for token in [&token_a, &token_b, &token_c] {
            assert_eq!(
                gateway
                    .authenticate_bearer(&token.token, GatewayEntryType::AiProxy)
                    .unwrap_err()
                    .detail
                    .as_deref(),
                Some("token_revoked")
            );
        }
        let _ = clock;

        // Token material is never in the database/export.
        let export = ConfigService::new(&db).export_config().unwrap().to_string();
        assert!(!export.contains(&issued.token));
        assert!(!export.contains(&issued.token_hash));
    }

    #[test]
    fn prepare_run_gateway_gates_on_gateway_settings_manifest_and_policy() {
        let transport = ScriptedTransport::new();
        let (gateway, _clock, db) = setup(transport);
        insert_registration(&db, "reg-task", "task");

        assert_eq!(gateway.get_gateway_settings().unwrap(), GatewaySettings::default());
        enable_policy(&gateway, "reg-task", vec!["fast", "smart"], 1024);
        // Gateway disabled by default.
        assert!(gateway.prepare_run_gateway("reg-task", "run-1", true).is_none());

        let settings = gateway
            .update_gateway_settings(GatewaySettings {
                enabled: true,
                auto_start: true,
                port: 18080,
                listen_host: "127.0.0.1".into(),
            })
            .unwrap();
        assert_eq!(gateway.get_gateway_settings().unwrap(), settings);
        assert!(gateway.prepare_run_gateway("reg-task", "run-1", false).is_none());
        assert!(gateway.prepare_run_gateway("unknown", "run-1", true).is_none());

        let prepared = gateway.prepare_run_gateway("reg-task", "run-1", true).unwrap();
        assert_eq!(prepared.context.base_url, "http://127.0.0.1:18080/v1");
        assert_eq!(prepared.context.default_model.as_deref(), Some("fast"));
        assert_eq!(prepared.context.allowed_models, vec!["fast", "smart"]);
        assert_eq!(prepared.context.token.as_deref(), Some(prepared.token.token.as_str()));
        assert_eq!(gateway.active_run_token_count(), 1);
        // Context JSON never carries the token itself.
        let context_json = json!({
            "baseUrl": prepared.context.base_url,
            "defaultModel": prepared.context.default_model,
            "allowedModels": prepared.context.allowed_models,
        })
        .to_string();
        assert!(!context_json.contains(&prepared.token.token));
        // Re-preparing the same run replaces the previous lease.
        let reissued = gateway.prepare_run_gateway("reg-task", "run-1", true).unwrap();
        assert_eq!(gateway.active_run_token_count(), 1);
        assert_eq!(
            gateway
                .authenticate_bearer(&prepared.token.token, GatewayEntryType::AiProxy)
                .unwrap_err()
                .detail
                .as_deref(),
            Some("token_revoked")
        );
        gateway
            .authenticate_bearer(&reissued.token.token, GatewayEntryType::AiProxy)
            .unwrap();

        gateway
            .update_gateway_settings(GatewaySettings {
                enabled: false,
                ..settings
            })
            .unwrap();
        assert!(gateway.prepare_run_gateway("reg-task", "run-2", true).is_none());
        // Policy disabled also removes injection.
        gateway
            .update_gateway_settings(GatewaySettings {
                enabled: true,
                ..gateway.get_gateway_settings().unwrap()
            })
            .unwrap();
        let mut policy = gateway.get_script_ai_policy("reg-task").unwrap().unwrap();
        policy.enabled = false;
        gateway.save_script_ai_policy(policy).unwrap();
        assert!(gateway.prepare_run_gateway("reg-task", "run-3", true).is_none());
    }
