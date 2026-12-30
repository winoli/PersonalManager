//! External caller token lifecycle, control RPM and ACL tests.

use super::*;

    // -- External callers / permissions ------------------------------------

    #[test]
    fn external_caller_token_lifecycle_and_capability_permissions() {
        let transport = ScriptedTransport::new();
        let (gateway, _clock, db) = setup(transport);
        insert_registration(&db, "reg-task", "task");
        insert_registration(&db, "reg-plugin", "plugin");

        let mut input = ExternalCallerInput::new("QQ Bot");
        input.allowed_models = vec!["fast".into()];
        input.default_model = Some("fast".into());
        input.control_rpm_limit = 60;
        let created = gateway.create_external_caller(input.clone()).unwrap();
        let token = created.token.clone();
        let caller_id = created.caller.id.clone();
        assert!(token.starts_with("pmx_"));
        assert_eq!(created.caller.token_prefix, token.chars().take(12).collect::<String>());
        assert!(created.caller.has_token);
        assert!(created.caller.credentials_redacted);
        assert!(!serde_json::to_string(&created.caller).unwrap().contains(&token));

        let rows = db
            .read_json(
                "SELECT COALESCE(token_hash, '') AS hash, token_prefix FROM external_callers WHERE id = ?1",
                &[&caller_id],
            )
            .unwrap();
        assert_eq!(rows[0]["hash"].as_str().unwrap(), sha256_hex(&token));
        assert_ne!(rows[0]["hash"].as_str().unwrap(), token);
        assert!(!rows[0]["hash"].as_str().unwrap().contains(&token));

        let principal = gateway
            .authenticate_bearer(&token, GatewayEntryType::AiProxy)
            .unwrap();
        assert_eq!(
            principal,
            GatewayPrincipal::ExternalCaller {
                caller_id: caller_id.clone()
            }
        );
        let caller = gateway.get_external_caller(&caller_id).unwrap();
        assert!(caller.last_active_at.is_some());
        assert_eq!(
            gateway
                .authenticate_bearer("pmx_wrong", GatewayEntryType::AiProxy)
                .unwrap_err()
                .detail
                .as_deref(),
            Some("invalid_token")
        );

        // Update preserves the token; rotation invalidates the old token.
        let mut update = input.clone();
        update.name = "QQ Bot Renamed".into();
        update.control_rpm_limit = 120;
        let updated = gateway.update_external_caller(&caller_id, update).unwrap();
        assert_eq!(updated.name, "QQ Bot Renamed");
        assert_eq!(updated.control_rpm_limit, 120);
        assert!(updated.has_token);
        gateway
            .authenticate_bearer(&token, GatewayEntryType::Mcp)
            .unwrap();

        let rotated = gateway.rotate_external_caller_token(&caller_id).unwrap();
        assert_ne!(rotated.token, token);
        assert!(rotated.caller.has_token);
        assert_eq!(
            gateway
                .authenticate_bearer(&token, GatewayEntryType::AiProxy)
                .unwrap_err()
                .detail
                .as_deref(),
            Some("invalid_token")
        );
        gateway
            .authenticate_bearer(&rotated.token, GatewayEntryType::AiProxy)
            .unwrap();

        // Disable/revoke/delete all invalidate authentication.
        gateway.set_external_caller_enabled(&caller_id, false).unwrap();
        assert_eq!(
            gateway
                .authenticate_bearer(&rotated.token, GatewayEntryType::AiProxy)
                .unwrap_err()
                .detail
                .as_deref(),
            Some("caller_disabled")
        );
        gateway.set_external_caller_enabled(&caller_id, true).unwrap();
        gateway
            .authenticate_bearer(&rotated.token, GatewayEntryType::AiProxy)
            .unwrap();
        let revoked = gateway.revoke_external_caller_token(&caller_id).unwrap();
        assert!(!revoked.has_token);
        assert_eq!(revoked.token_prefix, "");
        assert_eq!(
            gateway
                .authenticate_bearer(&rotated.token, GatewayEntryType::AiProxy)
                .unwrap_err()
                .detail
                .as_deref(),
            Some("invalid_token")
        );

        // Default deny, explicit grants per registration, delete cascade.
        assert!(!gateway
            .has_script_permission(
                PrincipalType::ExternalCaller,
                &caller_id,
                "reg-task",
                GatewayCapability::Read
            )
            .unwrap());
        let permission = gateway
            .set_caller_script_permission(CallerScriptPermissionInput {
                principal_type: PrincipalType::ExternalCaller,
                principal_id: caller_id.clone(),
                registration_id: "reg-task".into(),
                read: true,
                trigger: true,
                stop: false,
            })
            .unwrap();
        assert!(permission.read && permission.trigger && !permission.stop);
        assert!(gateway
            .has_script_permission(
                PrincipalType::ExternalCaller,
                &caller_id,
                "reg-task",
                GatewayCapability::Trigger
            )
            .unwrap());
        assert!(!gateway
            .has_script_permission(
                PrincipalType::ExternalCaller,
                &caller_id,
                "reg-task",
                GatewayCapability::Stop
            )
            .unwrap());
        let permissions = gateway
            .list_caller_script_permissions(PrincipalType::ExternalCaller, &caller_id)
            .unwrap();
        assert_eq!(permissions.len(), 1);
        assert_eq!(permissions[0].registration_id, "reg-task");

        // Plugin principals and unknown ids.
        let plugin_permission = gateway
            .set_caller_script_permission(CallerScriptPermissionInput {
                principal_type: PrincipalType::Plugin,
                principal_id: "reg-plugin".into(),
                registration_id: "reg-task".into(),
                read: true,
                trigger: false,
                stop: false,
            })
            .unwrap();
        assert_eq!(plugin_permission.principal_type, PrincipalType::Plugin);
        assert_eq!(
            gateway
                .set_caller_script_permission(CallerScriptPermissionInput {
                    principal_type: PrincipalType::ExternalCaller,
                    principal_id: "missing".into(),
                    registration_id: "reg-task".into(),
                    read: true,
                    trigger: false,
                    stop: false,
                })
                .unwrap_err()
                .code,
            AiGatewayErrorCode::NotFound
        );
        gateway
            .delete_caller_script_permission(
                PrincipalType::ExternalCaller,
                &caller_id,
                "reg-task",
            )
            .unwrap();
        assert!(gateway
            .list_caller_script_permissions(PrincipalType::ExternalCaller, &caller_id)
            .unwrap()
            .is_empty());
        gateway
            .set_caller_script_permission(CallerScriptPermissionInput {
                principal_type: PrincipalType::ExternalCaller,
                principal_id: caller_id.clone(),
                registration_id: "reg-task".into(),
                read: true,
                trigger: true,
                stop: true,
            })
            .unwrap();
        gateway.delete_external_caller(&caller_id).unwrap();
        let remaining: i64 = db
            .read_json(
                "SELECT COUNT(*) AS n FROM caller_script_permissions
                 WHERE principal_type = 'external_caller' AND principal_id = ?1",
                &[&caller_id],
            )
            .unwrap()[0]["n"]
            .as_i64()
            .unwrap();
        assert_eq!(remaining, 0);
        assert_eq!(
            gateway.get_external_caller(&caller_id).unwrap_err().code,
            AiGatewayErrorCode::NotFound
        );

        // Validation.
        let mut bad = ExternalCallerInput::new("   ");
        bad.allowed_models = Vec::new();
        assert_eq!(
            gateway.create_external_caller(bad).unwrap_err().code,
            AiGatewayErrorCode::Validation
        );
        let mut bad_rpm = ExternalCallerInput::new("Bad RPM");
        bad_rpm.control_rpm_limit = 0;
        assert_eq!(
            gateway.create_external_caller(bad_rpm).unwrap_err().code,
            AiGatewayErrorCode::Validation
        );
        let mut bad_default = ExternalCallerInput::new("Bad default");
        bad_default.default_model = Some("fast".into());
        assert_eq!(
            gateway.create_external_caller(bad_default).unwrap_err().code,
            AiGatewayErrorCode::Validation
        );
    }

    #[test]
    fn external_caller_control_rpm_limit_is_shared_between_control_entries() {
        let transport = ScriptedTransport::new();
        let (gateway, _clock, db) = setup(transport.clone());
        let caller = gateway.create_external_caller(ExternalCallerInput::new("Bot")).unwrap();
        let mut update = ExternalCallerInput::new("Bot");
        update.control_rpm_limit = 2;
        gateway
            .update_external_caller(&caller.caller.id, update)
            .unwrap();

        gateway
            .authorize_control_entry(&caller.token, GatewayEntryType::HttpApi)
            .unwrap();
        gateway
            .authorize_control_entry(&caller.token, GatewayEntryType::Mcp)
            .unwrap();
        let limited = gateway
            .authorize_control_entry(&caller.token, GatewayEntryType::HttpApi)
            .unwrap_err();
        assert_eq!(limited.code, AiGatewayErrorCode::RateLimited);
        assert_eq!(limited.detail.as_deref(), Some("control_rpm_limit"));
        // The shared control bucket is exhausted for MCP too.
        assert_eq!(
            gateway
                .authorize_control_entry(&caller.token, GatewayEntryType::Mcp)
                .unwrap_err()
                .code,
            AiGatewayErrorCode::RateLimited
        );

        // Model proxy requests use their own model rpm bucket instead.
        insert_registration(&db, "reg-task", "task");
        let provider = add_provider(&gateway, "P", "https://p.example.test/v1", None);
        add_route(&gateway, "fast", vec![(&provider.id, "m")]);
        let mut caller_update = ExternalCallerInput::new("Bot");
        caller_update.allowed_models = vec!["fast".into()];
        gateway
            .update_external_caller(&caller.caller.id, caller_update)
            .unwrap();
        for _ in 0..3 {
            transport.push(ok_json("m", 1, 1, "ok"));
            let response = gateway.proxy_chat_completion(
                &caller.token,
                chat_request("fast", "hello", None, false),
            );
            assert_eq!(response.status_code, 200);
        }
    }
