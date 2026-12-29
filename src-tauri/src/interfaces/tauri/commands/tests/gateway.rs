use super::*;

    #[test]
    fn ai_gateway_configuration_and_audit_commands_round_trip() {
        let env = TestEnv::new("ai-gateway");
        insert_ai_registration(&env, "reg-ai", "task");

        // Gateway settings default off, loopback locked, port validated.
        let defaults = env.app.get_gateway_settings().unwrap();
        assert!(!defaults.enabled);
        assert!(!defaults.auto_start);
        assert_eq!(defaults.port, 17890);
        assert_eq!(defaults.listen_host, "127.0.0.1");
        let gateway_port = free_loopback_port();
        let settings = env
            .app
            .update_gateway_settings(GatewaySettings {
                enabled: true,
                auto_start: true,
                port: gateway_port,
                listen_host: "127.0.0.1".into(),
            })
            .unwrap();
        assert!(settings.enabled && settings.auto_start);
        assert_eq!(env.app.get_gateway_settings().unwrap(), settings);
        let status = env.app.get_gateway_status().unwrap();
        assert_eq!(status.listen_address, format!("127.0.0.1:{gateway_port}"));
        assert!(status.listening);
        assert!(!status.circuit_broken);
        let bad_settings = env
            .app
            .update_gateway_settings(GatewaySettings {
                port: 80,
                ..GatewaySettings::default()
            })
            .unwrap_err();
        assert_eq!(bad_settings.code, IpcErrorCode::Validation);
        let bad_host = env
            .app
            .update_gateway_settings(GatewaySettings {
                listen_host: "0.0.0.0".into(),
                ..GatewaySettings::default()
            })
            .unwrap_err();
        assert_eq!(bad_host.code, IpcErrorCode::Validation);

        // Provider CRUD with DPAPI-protected key and connectivity test.
        let secret_key = "sk-cmd-provider-secret";
        let mut provider_input =
            AiProviderInput::new("Primary", "https://primary.example.test/v1");
        provider_input.api_key = Some(secret_key.into());
        provider_input.timeout_seconds = 45;
        provider_input.models = vec!["gpt-4o-mini".into()];
        let provider = env.app.create_ai_provider(provider_input.clone()).unwrap();
        assert!(provider.has_api_key);
        assert!(provider.credentials_redacted);
        assert_eq!(provider.timeout_seconds, 45);
        assert!(!serde_json::to_string(&provider).unwrap().contains(secret_key));
        assert!(!env
            .app
            .export_config()
            .unwrap()
            .to_string()
            .contains(secret_key));
        assert_eq!(env.app.get_ai_provider(&provider.id).unwrap(), provider);
        assert_eq!(env.app.list_ai_providers().unwrap().len(), 1);

        env.transport.push(Ok(crate::infrastructure::channels::HttpResponse {
            status: 200,
            body: json!({"object": "list", "data": [{"id": "gpt-4o-mini"}]}).to_string(),
        }));
        let tested = env.app.test_ai_provider(&provider.id).unwrap();
        assert!(tested.ok);
        assert_eq!(tested.status_code, Some(200));
        let request = env.transport.calls().pop().unwrap();
        assert_eq!(request.url, "https://primary.example.test/v1/models");
        assert!(request
            .headers
            .iter()
            .any(|(name, value)| name == "Authorization" && value == &format!("Bearer {secret_key}")));
        env.transport.push(Err(TransportError::Timeout));
        let failed_test = env.app.test_ai_provider(&provider.id).unwrap();
        assert!(!failed_test.ok);
        assert!(failed_test
            .error_summary
            .as_deref()
            .unwrap()
            .contains("timed out"));
        assert!(!failed_test.error_summary.unwrap().contains(secret_key));

        let provider_update =
            AiProviderInput::new("Primary renamed", "https://primary.example.test/v1");
        let renamed = env.app.update_ai_provider(&provider.id, provider_update).unwrap();
        assert_eq!(renamed.name, "Primary renamed");
        assert!(renamed.has_api_key);
        let mut invalid_provider =
            AiProviderInput::new("Bad", "https://primary.example.test/v1");
        invalid_provider.api_key = Some("sk-x".into());
        invalid_provider.clear_api_key = true;
        let invalid = env.app.create_ai_provider(invalid_provider).unwrap_err();
        assert_eq!(invalid.code, IpcErrorCode::Validation);

        // Model route CRUD and alias conflict mapping.
        let route_input = ModelRouteInput {
            alias: "fast".into(),
            enabled: true,
            targets: vec![ModelTarget {
                provider_id: provider.id.clone(),
                model: "gpt-4o-mini".into(),
            }],
        };
        let route = env.app.create_ai_model_route(route_input.clone()).unwrap();
        assert_eq!(route.alias, "fast");
        assert_eq!(route.targets, route_input.targets);
        let duplicate = env.app.create_ai_model_route(route_input.clone()).unwrap_err();
        assert_eq!(duplicate.code, IpcErrorCode::Conflict);
        assert_eq!(duplicate.detail.as_deref(), Some("alias_exists"));
        assert_eq!(env.app.get_ai_model_route(&route.id).unwrap(), route);
        assert_eq!(env.app.list_ai_model_routes().unwrap().len(), 1);
        let route_updated = env
            .app
            .update_ai_model_route(
                &route.id,
                ModelRouteInput {
                    alias: "fast".into(),
                    enabled: false,
                    targets: route_input.targets.clone(),
                },
            )
            .unwrap();
        assert!(!route_updated.enabled);
        env.app
            .update_ai_model_route(
                &route.id,
                ModelRouteInput {
                    alias: "fast".into(),
                    enabled: true,
                    targets: route_input.targets.clone(),
                },
            )
            .unwrap();

        // Script AI policy round trip and validation.
        let mut policy = ScriptAiPolicy::disabled("reg-ai");
        policy.enabled = true;
        policy.default_model = Some("fast".into());
        policy.allowed_models = vec!["fast".into()];
        policy.max_concurrent_streams = 2;
        policy.rpm_limit = 60;
        policy.daily_request_limit = 2;
        policy.daily_token_limit = 10_000;
        policy.max_tokens_per_request = 256;
        let saved_policy = env.app.save_script_ai_policy(policy).unwrap();
        assert_eq!(env.app.get_script_ai_policy("reg-ai").unwrap(), Some(saved_policy.clone()));
        let invalid_policy = env
            .app
            .save_script_ai_policy(ScriptAiPolicy {
                enabled: true,
                allowed_models: Vec::new(),
                ..ScriptAiPolicy::disabled("reg-ai")
            })
            .unwrap_err();
        assert_eq!(invalid_policy.code, IpcErrorCode::Validation);

        // External caller lifecycle: token shown once, rotate/revoke/disable.
        let mut caller_input = ExternalCallerInput::new("Bot");
        caller_input.allowed_models = vec!["fast".into()];
        caller_input.default_model = Some("fast".into());
        caller_input.control_rpm_limit = 30;
        let created_caller = env.app.create_external_caller(caller_input.clone()).unwrap();
        assert!(created_caller.token.starts_with("pmx_"));
        assert!(created_caller.caller.has_token);
        assert!(!serde_json::to_string(&created_caller.caller)
            .unwrap()
            .contains(&created_caller.token));
        assert!(!serde_json::to_string(&created_caller.caller)
            .unwrap()
            .contains("tokenHash"));
        let caller_id = created_caller.caller.id.clone();
        assert_eq!(env.app.get_external_caller(&caller_id).unwrap(), created_caller.caller);
        assert_eq!(env.app.list_external_callers().unwrap().len(), 1);
        let rotated = env.app.rotate_external_caller_token(&caller_id).unwrap();
        assert_ne!(rotated.token, created_caller.token);
        assert!(env
            .app
            .ai_gateway()
            .authenticate_bearer(&created_caller.token, GatewayEntryType::AiProxy)
            .is_err());
        env.app
            .ai_gateway()
            .authenticate_bearer(&rotated.token, GatewayEntryType::AiProxy)
            .unwrap();
        let disabled = env.app.set_external_caller_enabled(&caller_id, false).unwrap();
        assert!(!disabled.enabled);
        assert!(env
            .app
            .ai_gateway()
            .authenticate_bearer(&rotated.token, GatewayEntryType::AiProxy)
            .is_err());
        env.app.set_external_caller_enabled(&caller_id, true).unwrap();
        let revoked = env.app.revoke_external_caller_token(&caller_id).unwrap();
        assert!(!revoked.has_token);
        assert_eq!(revoked.token_prefix, "");
        let rotated_again = env.app.rotate_external_caller_token(&caller_id).unwrap();
        env.app
            .ai_gateway()
            .authenticate_bearer(&rotated_again.token, GatewayEntryType::AiProxy)
            .unwrap();
        let updated_caller = env
            .app
            .update_external_caller(
                &caller_id,
                ExternalCallerInput {
                    name: "Bot renamed".into(),
                    ..caller_input.clone()
                },
            )
            .unwrap();
        assert_eq!(updated_caller.name, "Bot renamed");
        assert!(updated_caller.has_token);

        // Capability grants.
        assert!(env
            .app
            .list_caller_script_permissions(PrincipalType::ExternalCaller, &caller_id)
            .unwrap()
            .is_empty());
        let permission = env
            .app
            .set_caller_script_permission(CallerScriptPermissionInput {
                principal_type: PrincipalType::ExternalCaller,
                principal_id: caller_id.clone(),
                registration_id: "reg-ai".into(),
                read: true,
                trigger: true,
                stop: false,
            })
            .unwrap();
        assert!(permission.read && permission.trigger && !permission.stop);
        assert_eq!(
            env.app
                .list_caller_script_permissions(PrincipalType::ExternalCaller, &caller_id)
                .unwrap(),
            vec![permission]
        );
        env.app
            .delete_caller_script_permission(
                PrincipalType::ExternalCaller,
                &caller_id,
                "reg-ai",
            )
            .unwrap();
        assert!(env
            .app
            .list_caller_script_permissions(PrincipalType::ExternalCaller, &caller_id)
            .unwrap()
            .is_empty());

        // Proxy audit is queryable through the command and never stores prompts.
        let prompt_marker = "CMD-SECRET-PROMPT-MARKER";
        env.transport.push(Ok(ai_ok_reply("cmd-reply")));
        let run_token = env
            .app
            .ai_gateway()
            .issue_run_token("reg-ai", "run-cmd")
            .unwrap()
            .token;
        let response = env.app.ai_gateway().proxy_chat_completion(
            &run_token,
            json!({
                "model": "fast",
                "messages": [{"role": "user", "content": prompt_marker}]
            }),
        );
        assert_eq!(response.status_code, 200);
        assert_eq!(response.upstream_provider.as_deref(), Some("Primary renamed"));
        let audit = env
            .app
            .get_gateway_audit(GatewayAuditQuery {
                entry_type: Some(GatewayEntryType::AiProxy),
                limit: Some(10),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0].status_code, 200);
        assert_eq!(audit[0].principal_id, "reg-ai");
        assert_eq!(audit[0].input_tokens, Some(3));
        assert_eq!(audit[0].output_tokens, Some(4));
        assert!(!serde_json::to_string(&audit).unwrap().contains(prompt_marker));
        let errors = env
            .app
            .get_gateway_audit(GatewayAuditQuery {
                only_errors: Some(true),
                ..Default::default()
            })
            .unwrap();
        assert!(errors.is_empty());

        // Missing/bad ids map to stable IPC errors.
        assert_eq!(
            env.app.get_ai_provider("missing").unwrap_err().code,
            IpcErrorCode::NotFound
        );
        assert_eq!(
            env.app.get_external_caller("missing").unwrap_err().code,
            IpcErrorCode::NotFound
        );
        env.app.delete_script_ai_policy("reg-ai").unwrap();
        assert_eq!(env.app.get_script_ai_policy("reg-ai").unwrap(), None);
        assert_eq!(
            env.app.delete_ai_provider(&provider.id).unwrap_err().code,
            IpcErrorCode::Conflict
        );
        env.app.delete_ai_model_route(&route.id).unwrap();
        env.app.delete_ai_provider(&provider.id).unwrap();
        env.app.delete_external_caller(&caller_id).unwrap();
        assert!(env.app.list_external_callers().unwrap().is_empty());
    }

    #[test]
    fn gateway_listener_defaults_off_and_commands_start_stop_loopback_only() {
        let env = TestEnv::new("gateway-listener-cmd");
        let status = env.app.get_gateway_status().unwrap();
        assert!(!status.listening, "default gateway must not listen");
        assert_eq!(status.listen_address, "127.0.0.1:17890");
        assert!(status.bind_error.is_none());

        let port = free_loopback_port();
        env.app
            .update_gateway_settings(GatewaySettings {
                enabled: false,
                auto_start: false,
                port,
                listen_host: "127.0.0.1".into(),
            })
            .unwrap();
        let status = env.app.get_gateway_status().unwrap();
        assert!(!status.listening);
        assert_eq!(status.listen_address, format!("127.0.0.1:{port}"));

        let started = env.app.start_gateway().unwrap();
        assert!(started.listening);
        assert!(started.settings.enabled);
        assert_eq!(started.listen_address, format!("127.0.0.1:{port}"));
        drop(std::net::TcpStream::connect(("127.0.0.1", port)).unwrap());

        let stopped = env.app.stop_gateway().unwrap();
        assert!(!stopped.listening);
        assert!(!stopped.settings.enabled);
        assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());

        // update_gateway_settings synchronizes explicit enable / disable.
        env.app
            .update_gateway_settings(GatewaySettings {
                enabled: true,
                auto_start: false,
                port,
                listen_host: "127.0.0.1".into(),
            })
            .unwrap();
        assert!(env.app.get_gateway_status().unwrap().listening);
        env.app
            .update_gateway_settings(GatewaySettings {
                enabled: false,
                auto_start: false,
                port,
                listen_host: "127.0.0.1".into(),
            })
            .unwrap();
        assert!(!env.app.get_gateway_status().unwrap().listening);

        // Occupied port reports an explicit unavailable bind error and never
        // reports a false listening state.
        let occupied = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
        let error = env
            .app
            .update_gateway_settings(GatewaySettings {
                enabled: true,
                auto_start: false,
                port,
                listen_host: "127.0.0.1".into(),
            })
            .unwrap_err();
        assert_eq!(error.code, IpcErrorCode::Unavailable);
        assert_eq!(error.detail.as_deref(), Some("gateway_bind_failed"));
        let status = env.app.get_gateway_status().unwrap();
        assert!(!status.listening);
        assert!(status.bind_error.is_some());
        drop(occupied);
        let started = env.app.start_gateway().unwrap();
        assert!(started.listening);
        assert!(started.bind_error.is_none());
    }

    #[test]
    fn get_gateway_usage_summary_aggregates_today_and_quota_limits() {
        let env = TestEnv::new("gateway-usage-cmd");
        insert_ai_registration(&env, "reg-usage", "task");
        let provider = env
            .app
            .create_ai_provider(AiProviderInput::new(
                "Primary",
                "https://primary.example.test/v1",
            ))
            .unwrap();
        env.app
            .create_ai_model_route(ModelRouteInput {
                alias: "fast".into(),
                enabled: true,
                targets: vec![ModelTarget {
                    provider_id: provider.id.clone(),
                    model: "gpt-4o-mini".into(),
                }],
            })
            .unwrap();
        let mut policy = ScriptAiPolicy::disabled("reg-usage");
        policy.enabled = true;
        policy.default_model = Some("fast".into());
        policy.allowed_models = vec!["fast".into()];
        policy.daily_request_limit = 4;
        policy.daily_token_limit = 10_000;
        policy.max_tokens_per_request = 128;
        env.app.save_script_ai_policy(policy).unwrap();
        let mut caller_input = ExternalCallerInput::new("QQ Bot");
        caller_input.allowed_models = vec!["fast".into()];
        caller_input.default_model = Some("fast".into());
        caller_input.daily_request_limit = 9;
        caller_input.daily_token_limit = 0;
        let caller = env.app.create_external_caller(caller_input).unwrap();

        let run_token = env
            .app
            .ai_gateway()
            .issue_run_token("reg-usage", "run-usage")
            .unwrap()
            .token;
        let request = json!({
            "model": "fast",
            "messages": [{"role": "user", "content": "usage test"}]
        });
        env.transport.push(Ok(ai_ok_reply("ok")));
        assert_eq!(
            env.app
                .ai_gateway()
                .proxy_chat_completion(&run_token, request.clone())
                .status_code,
            200
        );
        // Forwarded upstream error still counts as a request and an error.
        env.transport.push(Ok(crate::infrastructure::channels::HttpResponse {
            status: 400,
            body: json!({"error": {"message": "bad upstream"}}).to_string(),
        }));
        assert_eq!(
            env.app
                .ai_gateway()
                .proxy_chat_completion(&run_token, request.clone())
                .status_code,
            400
        );
        env.transport.push(Ok(ai_ok_reply("caller ok")));
        assert_eq!(
            env.app
                .ai_gateway()
                .proxy_chat_completion(&caller.token, request)
                .status_code,
            200
        );

        let summary = env.app.get_gateway_usage_summary().unwrap();
        assert_eq!(
            summary.date,
            t0().with_timezone(&chrono::Local).format("%Y-%m-%d").to_string()
        );
        assert_eq!(summary.total_requests, 3);
        assert_eq!(summary.error_requests, 1);
        assert_eq!(summary.total_input_tokens, 6);
        assert_eq!(summary.total_output_tokens, 8);
        assert_eq!(summary.principals.len(), 2);
        let task = summary
            .principals
            .iter()
            .find(|principal| principal.principal_id == "reg-usage")
            .unwrap();
        assert_eq!(task.principal_name.as_deref(), Some("reg-usage"));
        assert_eq!(task.requests, 2);
        assert_eq!(task.input_tokens, 3);
        assert_eq!(task.output_tokens, 4);
        assert_eq!(task.daily_request_limit, Some(4));
        assert_eq!(task.daily_token_limit, Some(10_000));
        let caller_usage = summary
            .principals
            .iter()
            .find(|principal| principal.principal_id == caller.caller.id)
            .unwrap();
        assert_eq!(caller_usage.principal_name.as_deref(), Some("QQ Bot"));
        assert_eq!(caller_usage.requests, 1);
        assert_eq!(caller_usage.input_tokens, 3);
        assert_eq!(caller_usage.output_tokens, 4);
        assert_eq!(caller_usage.daily_request_limit, Some(9));
        assert_eq!(caller_usage.daily_token_limit, None);

        let json = serde_json::to_value(&summary).unwrap();
        assert_eq!(json["totalRequests"], 3);
        assert_eq!(json["errorRequests"], 1);
        assert_eq!(json["totalInputTokens"], 6);
        let task_json = json["principals"]
            .as_array()
            .unwrap()
            .iter()
            .find(|principal| principal["principalId"] == "reg-usage")
            .unwrap();
        assert_eq!(task_json["dailyRequestLimit"], 4);
        assert_eq!(task_json["dailyTokenLimit"], 10_000);
    }

    #[test]
    fn ai_gateway_error_mapping_is_stable() {
        let validation: IpcError = AiGatewayError::validation("bad").into();
        assert_eq!(validation.code, IpcErrorCode::Validation);
        assert_eq!(validation.detail.as_deref(), Some("validation"));
        let missing: IpcError = AiGatewayError::not_found("gone").into();
        assert_eq!(missing.code, IpcErrorCode::NotFound);
        assert_eq!(missing.detail.as_deref(), Some("not_found"));
        let conflict: IpcError = AiGatewayError::conflict("dup").into();
        assert_eq!(conflict.code, IpcErrorCode::Conflict);
        assert!(conflict.retryable);
        let forbidden: IpcError = AiGatewayError::forbidden("no").into();
        assert_eq!(forbidden.code, IpcErrorCode::Forbidden);
        let unauthorized: IpcError = AiGatewayError::unauthorized("who").into();
        assert_eq!(unauthorized.code, IpcErrorCode::Forbidden);
        assert_eq!(unauthorized.detail.as_deref(), Some("unauthorized"));
        let credential: IpcError =
            AiGatewayError::credential_unavailable("dpapi unavailable").into();
        assert_eq!(credential.code, IpcErrorCode::Unavailable);
        assert_eq!(credential.detail.as_deref(), Some("credential_unavailable"));
        let limited: IpcError = AiGatewayError::rate_limited("slow down").into();
        assert_eq!(limited.code, IpcErrorCode::Conflict);
        assert_eq!(limited.detail.as_deref(), Some("rate_limited"));
        assert!(limited.retryable);
        let storage: IpcError = AiGatewayError::storage("disk").into();
        assert_eq!(storage.code, IpcErrorCode::Storage);
        let _ = AiGatewayErrorCode::Unavailable;
    }

    #[test]
    fn ai_gateway_daily_circuit_warning_uses_activity_and_notification_pipeline() {
        let env = TestEnv::new("ai-circuit");
        insert_ai_registration(&env, "reg-ai", "task");
        let provider = env
            .app
            .create_ai_provider(AiProviderInput::new(
                "Primary",
                "https://primary.example.test/v1",
            ))
            .unwrap();
        env.app
            .create_ai_model_route(ModelRouteInput {
                alias: "fast".into(),
                enabled: true,
                targets: vec![ModelTarget {
                    provider_id: provider.id.clone(),
                    model: "gpt-4o-mini".into(),
                }],
            })
            .unwrap();
        let mut policy = ScriptAiPolicy::disabled("reg-ai");
        policy.enabled = true;
        policy.default_model = Some("fast".into());
        policy.allowed_models = vec!["fast".into()];
        policy.daily_request_limit = 1;
        env.app.save_script_ai_policy(policy).unwrap();
        let token = env
            .app
            .ai_gateway()
            .issue_run_token("reg-ai", "run-circuit")
            .unwrap()
            .token;
        let request = json!({
            "model": "fast",
            "messages": [{"role": "user", "content": "circuit test"}]
        });

        env.transport.push(Ok(ai_ok_reply("first")));
        assert_eq!(
            env.app
                .ai_gateway()
                .proxy_chat_completion(&token, request.clone())
                .status_code,
            200
        );
        let limited = env
            .app
            .ai_gateway()
            .proxy_chat_completion(&token, request.clone());
        assert_eq!(limited.status_code, 429);
        assert_eq!(limited.error_code.as_deref(), Some("daily_request_limit"));
        assert!(env.app.get_gateway_status().unwrap().circuit_broken);

        // Activity + notification centre receive the single daily warning.
        let activities = env
            .app
            .lifecycle()
            .database()
            .read_json(
                "SELECT entity_type, entity_id, kind, message, payload_json
                 FROM activities WHERE entity_type = 'notify' ORDER BY id",
                &[],
            )
            .unwrap();
        assert_eq!(activities.len(), 1);
        let payload = activities[0]["payload_json"].as_str().unwrap();
        assert!(payload.contains("AI gateway daily quota circuit broken"));
        assert!(payload.contains("\"level\":\"warning\""));
        let page = env
            .app
            .get_notifications(NotificationQuery {
                limit: Some(10),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert!(page.items[0].title.contains("AI gateway daily quota"));
        assert_eq!(page.items[0].level, crate::application::read_models::ActivitySeverity::Warning);

        // Further breaches in the same day do not spam Activity/notifications.
        let again = env
            .app
            .ai_gateway()
            .proxy_chat_completion(&token, request);
        assert_eq!(again.status_code, 429);
        let activities_after = env
            .app
            .lifecycle()
            .database()
            .read_json(
                "SELECT COUNT(*) AS n FROM activities WHERE entity_type = 'notify'",
                &[],
            )
            .unwrap();
        assert_eq!(activities_after[0]["n"], 1);
    }

    #[test]
    fn task_and_service_runs_inject_ai_token_and_revoke_on_exit() {
        let env = TestEnv::new("ai-run-inject");
        let gateway_port = free_loopback_port();
        env.app
            .update_gateway_settings(GatewaySettings {
                enabled: true,
                auto_start: false,
                port: gateway_port,
                listen_host: "127.0.0.1".into(),
            })
            .unwrap();
        let provider = env
            .app
            .create_ai_provider(AiProviderInput::new(
                "Primary",
                "https://primary.example.test/v1",
            ))
            .unwrap();
        env.app
            .create_ai_model_route(ModelRouteInput {
                alias: "fast".into(),
                enabled: true,
                targets: vec![ModelTarget {
                    provider_id: provider.id.clone(),
                    model: "gpt-4o-mini".into(),
                }],
            })
            .unwrap();
        let gateway = env.app.ai_gateway();

        // Task run: token injected into PM_AI_* env only, revoked on exit.
        let task_package = TempPackage::task("ai-task");
        let (task_registration, _task_id) =
            env.register_task(&task_package, OverlapPolicy::Skip);
        let mut task_policy = ScriptAiPolicy::disabled(&task_registration);
        task_policy.enabled = true;
        task_policy.default_model = Some("fast".into());
        task_policy.allowed_models = vec!["fast".into()];
        env.app.save_script_ai_policy(task_policy).unwrap();
        env.app.run_task(&task_registration, None, None).unwrap();
        let task_env = wait_until("task executor environment", || {
            env.executor
                .last_environment()
                .filter(|values| values.contains_key("PM_AI_TOKEN"))
        });
        assert_eq!(
            task_env["PM_AI_BASE_URL"],
            format!("http://127.0.0.1:{gateway_port}/v1")
        );
        assert_eq!(task_env["PM_AI_DEFAULT_MODEL"], "fast");
        let task_token = task_env["PM_AI_TOKEN"].clone();
        assert!(task_token.starts_with("pmai_"));
        wait_until("task run token revoked", || {
            (gateway.active_run_token_count() == 0).then_some(())
        });
        assert_eq!(
            gateway
                .authenticate_bearer(&task_token, GatewayEntryType::AiProxy)
                .unwrap_err()
                .detail
                .as_deref(),
            Some("token_revoked")
        );

        // Service run: token injected at launch and revoked on stop.
        let service_package = TempPackage::service("ai-service");
        let service_registration =
            env.register_service(&service_package, ServicePolicy::default());
        let mut service_policy = ScriptAiPolicy::disabled(&service_registration);
        service_policy.enabled = true;
        service_policy.default_model = Some("fast".into());
        service_policy.allowed_models = vec!["fast".into()];
        env.app.save_script_ai_policy(service_policy).unwrap();
        env.app.start_service(&service_registration).unwrap();
        let service_env = wait_until("service launch environment", || {
            env.factory
                .latest_environment()
                .filter(|values| values.contains_key("PM_AI_TOKEN"))
        });
        assert_eq!(
            service_env["PM_AI_BASE_URL"],
            format!("http://127.0.0.1:{gateway_port}/v1")
        );
        assert_eq!(service_env["PM_AI_DEFAULT_MODEL"], "fast");
        let service_token = service_env["PM_AI_TOKEN"].clone();
        assert!(service_token.starts_with("pmai_"));
        gateway
            .authenticate_bearer(&service_token, GatewayEntryType::AiProxy)
            .unwrap();
        env.app.stop_service(&service_registration).unwrap();
        wait_until("service run token revoked", || {
            (gateway.active_run_token_count() == 0).then_some(())
        });
        assert_eq!(
            gateway
                .authenticate_bearer(&service_token, GatewayEntryType::AiProxy)
                .unwrap_err()
                .detail
                .as_deref(),
            Some("token_revoked")
        );
    }
