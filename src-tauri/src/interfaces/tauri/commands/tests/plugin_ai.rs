use super::*;

    fn enable_plugin_ai_gateway(env: &TestEnv) {
        env.lifecycle
            .ai_gateway()
            .update_gateway_settings(GatewaySettings {
                enabled: true,
                auto_start: false,
                port: 17890,
                listen_host: "127.0.0.1".into(),
            })
            .unwrap();
    }

    fn seed_plugin_ai_route(env: &TestEnv, alias: &str, enabled: bool) {
        let provider = env
            .app
            .create_ai_provider(AiProviderInput::new(
                "Primary",
                "https://primary.example.test/v1",
            ))
            .unwrap();
        env.app
            .create_ai_model_route(ModelRouteInput {
                alias: alias.to_string(),
                enabled,
                targets: vec![ModelTarget {
                    provider_id: provider.id,
                    model: "gpt-4o-mini".into(),
                }],
            })
            .unwrap();
    }

    fn enabled_plugin_ai_policy(registration_id: &str) -> ScriptAiPolicy {
        let mut policy = ScriptAiPolicy::disabled(registration_id);
        policy.enabled = true;
        policy.default_model = Some("fast".into());
        policy.allowed_models = vec!["fast".into(), "slow".into()];
        policy.max_concurrent_streams = 4;
        policy.rpm_limit = 0;
        policy.daily_request_limit = 0;
        policy.daily_token_limit = 0;
        policy.max_tokens_per_request = 128;
        policy
    }

    #[test]
    fn plugin_ai_bridge_enforces_permission_gateway_policy_models_and_quota() {
        let env = TestEnv::new("plugin-ai-policy");
        let (_no_perm_pkg, no_permission) =
            bridge_plugin_fixture(&env, "ai-no-perm", &["storage"]);
        let denied = env.app.plugin_ai_models(&no_permission).unwrap_err();
        assert_eq!(denied.code, IpcErrorCode::Forbidden);
        assert_eq!(denied.detail.as_deref(), Some("forbidden"));
        let denied_chat = env
            .app
            .plugin_ai_chat(
                &no_permission,
                json!({"model": "fast", "messages": [{"role": "user", "content": "hi"}]}),
            )
            .unwrap_err();
        assert_eq!(denied_chat.code, IpcErrorCode::Forbidden);

        let (_pkg, registration_id) = bridge_plugin_fixture(&env, "ai-policy", &["ai.gateway"]);
        // Gateway disabled -> unavailable/gateway_unavailable.
        let disabled_gateway = env.app.plugin_ai_models(&registration_id).unwrap_err();
        assert_eq!(disabled_gateway.code, IpcErrorCode::Unavailable);
        assert_eq!(disabled_gateway.detail.as_deref(), Some("gateway_unavailable"));
        let disabled_chat = env
            .app
            .plugin_ai_chat_stream(
                &registration_id,
                json!({"model": "fast", "messages": [{"role": "user", "content": "hi"}]}),
            )
            .unwrap_err();
        assert_eq!(disabled_chat.code, IpcErrorCode::Unavailable);

        enable_plugin_ai_gateway(&env);
        // No policy / disabled policy -> forbidden.
        let no_policy = env.app.plugin_ai_models(&registration_id).unwrap_err();
        assert_eq!(no_policy.code, IpcErrorCode::Forbidden);
        let mut disabled_policy = ScriptAiPolicy::disabled(&registration_id);
        disabled_policy.enabled = false;
        disabled_policy.allowed_models = vec!["fast".into()];
        env.app.save_script_ai_policy(disabled_policy).unwrap();
        let disabled_policy_err = env
            .app
            .plugin_ai_chat(
                &registration_id,
                json!({"model": "fast", "messages": [{"role": "user", "content": "hi"}]}),
            )
            .unwrap_err();
        assert_eq!(disabled_policy_err.code, IpcErrorCode::Forbidden);

        seed_plugin_ai_route(&env, "fast", true);
        seed_plugin_ai_route(&env, "slow", false);
        env.app
            .save_script_ai_policy(enabled_plugin_ai_policy(&registration_id))
            .unwrap();
        let models = env.app.plugin_ai_models(&registration_id).unwrap();
        assert_eq!(models.default_model.as_deref(), Some("fast"));
        assert_eq!(
            models.models.iter().map(|m| m.alias.as_str()).collect::<Vec<_>>(),
            vec!["fast"]
        );

        // Default model resolution and request validation.
        let mut no_default = enabled_plugin_ai_policy(&registration_id);
        no_default.default_model = None;
        no_default.allowed_models = vec!["fast".into()];
        env.app.save_script_ai_policy(no_default).unwrap();
        let missing_default = env
            .app
            .plugin_ai_chat(
                &registration_id,
                json!({"messages": [{"role": "user", "content": "hi"}]}),
            )
            .unwrap_err();
        assert_eq!(missing_default.code, IpcErrorCode::Validation);
        assert_eq!(missing_default.detail.as_deref(), Some("invalid_argument"));
        for bad in [
            json!({"messages": []}),
            json!({"messages": [{"role": "tool", "content": "x"}]}),
            json!({"messages": [{"role": "user", "content": 1}]}),
            json!({"messages": "nope"}),
            json!({"messages": [{"role": "user", "content": "x"}], "unknown": true}),
        ] {
            let error = env.app.plugin_ai_chat(&registration_id, bad).unwrap_err();
            assert_eq!(error.code, IpcErrorCode::Validation);
            assert_eq!(error.detail.as_deref(), Some("invalid_argument"));
        }

        // Model allowlist and per-request maxTokens cap reject before upstream.
        env.app
            .save_script_ai_policy(enabled_plugin_ai_policy(&registration_id))
            .unwrap();
        let forbidden_model = env
            .app
            .plugin_ai_chat(
                &registration_id,
                json!({"model": "smart", "messages": [{"role": "user", "content": "hi"}]}),
            )
            .unwrap_err();
        assert_eq!(forbidden_model.code, IpcErrorCode::Forbidden);
        assert!(env.transport.calls().is_empty());
        let too_many = env
            .app
            .plugin_ai_chat(
                &registration_id,
                json!({
                    "model": "fast",
                    "messages": [{"role": "user", "content": "hi"}],
                    "max_tokens": 129
                }),
            )
            .unwrap_err();
        assert_eq!(too_many.code, IpcErrorCode::Validation);
        assert_eq!(too_many.detail.as_deref(), Some("invalid_argument"));
        assert!(env.transport.calls().is_empty());

        // Nominal success is audited under the plugin principal.
        env.transport.push(Ok(ai_ok_reply("ok")));
        let response = env
            .app
            .plugin_ai_chat(
                &registration_id,
                json!({"messages": [{"role": "user", "content": "hi"}]}),
            )
            .unwrap();
        assert_eq!(response.content, "ok");
        assert_eq!(response.model, "fast");
        assert_eq!(response.usage.as_ref().map(|u| u.total_tokens), Some(7));
        let audit = env
            .app
            .get_gateway_audit(GatewayAuditQuery {
                principal_id: Some(registration_id.clone()),
                ..Default::default()
            })
            .unwrap();
        assert!(audit.iter().any(|record| {
            record.action == "chat.completions"
                && record.status_code == 200
                && record.principal_type
                    == crate::application::ai_gateway::AuditPrincipalType::Plugin
                && record.upstream_provider.is_some()
        }));
        assert_eq!(env.transport.calls().len(), 1);

        // RPM quota -> quota_exceeded.
        let mut rpm_limited = enabled_plugin_ai_policy(&registration_id);
        rpm_limited.rpm_limit = 1;
        env.app.save_script_ai_policy(rpm_limited).unwrap();
        env.transport.push(Ok(ai_ok_reply("rpm ok")));
        env.app
            .plugin_ai_chat(
                &registration_id,
                json!({"model": "fast", "messages": [{"role": "user", "content": "once"}]}),
            )
            .unwrap();
        assert_eq!(env.transport.calls().len(), 2);
        let rpm_error = env
            .app
            .plugin_ai_chat(
                &registration_id,
                json!({"model": "fast", "messages": [{"role": "user", "content": "again"}]}),
            )
            .unwrap_err();
        assert_eq!(rpm_error.code, IpcErrorCode::QuotaExceeded);
        assert_eq!(rpm_error.detail.as_deref(), Some("quota_exceeded"));
        assert_eq!(env.transport.calls().len(), 2);

        // Daily request quota also maps to quota_exceeded.
        let mut daily_limited = enabled_plugin_ai_policy(&registration_id);
        daily_limited.daily_request_limit = 1;
        env.app.save_script_ai_policy(daily_limited).unwrap();
        let daily_error = env
            .app
            .plugin_ai_chat(
                &registration_id,
                json!({"model": "fast", "messages": [{"role": "user", "content": "again"}]}),
            )
            .unwrap_err();
        assert_eq!(daily_error.code, IpcErrorCode::QuotaExceeded);
        assert_eq!(daily_error.detail.as_deref(), Some("quota_exceeded"));
        assert_eq!(env.transport.calls().len(), 2);
    }

    #[test]
    fn plugin_ai_chat_stream_returns_chunks_audits_and_aborts() {
        let env = TestEnv::new("plugin-ai-chat");
        let (_pkg, registration_id) = bridge_plugin_fixture(&env, "ai-chat", &["ai.gateway"]);
        enable_plugin_ai_gateway(&env);
        seed_plugin_ai_route(&env, "fast", true);
        let mut policy = enabled_plugin_ai_policy(&registration_id);
        policy.allowed_models = vec!["fast".into()];
        env.app.save_script_ai_policy(policy).unwrap();

        // Non-streaming completion.
        env.transport.push(Ok(ai_ok_reply("你好")));
        let response = env
            .app
            .plugin_ai_chat(
                &registration_id,
                json!({"model": "fast", "messages": [{"role": "user", "content": "hi"}]}),
            )
            .unwrap();
        assert_eq!(response.id, "chatcmpl-cmd");
        assert_eq!(response.model, "fast");
        assert_eq!(response.content, "你好");
        assert_eq!(response.finish_reason, None);
        let usage = response.usage.expect("usage");
        assert_eq!((usage.prompt_tokens, usage.completion_tokens, usage.total_tokens), (3, 4, 7));
        let first_call = &env.transport.calls()[0];
        let first_body: Value = serde_json::from_slice(&first_call.body).unwrap();
        assert_eq!(first_body["model"], "gpt-4o-mini");
        assert_eq!(first_body["messages"][0]["role"], "user");
        assert_eq!(first_body.get("stream"), None);

        // Streaming completion: buffered SSE is parsed into ordered chunks.
        let sse = format!(
            "data: {}\n\ndata: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
            json!({"id": "chatcmpl-stream", "choices": [{"delta": {"content": "你"}}]}),
            json!({"choices": [{"delta": {"content": "好"}, "finish_reason": "stop"}]}),
            json!({"choices": [], "usage": {"prompt_tokens": 2, "completion_tokens": 3, "total_tokens": 5}})
        );
        env.transport.push(Ok(crate::infrastructure::channels::HttpResponse {
            status: 200,
            body: sse,
        }));
        let streamed = env
            .app
            .plugin_ai_chat_stream(
                &registration_id,
                json!({"model": "fast", "messages": [{"role": "user", "content": "hi"}]}),
            )
            .unwrap();
        assert_eq!(streamed.chunks.len(), 2);
        assert_eq!(streamed.chunks[0].delta, "你");
        assert_eq!(streamed.chunks[0].finish_reason, None);
        assert_eq!(streamed.chunks[1].delta, "好");
        assert_eq!(streamed.chunks[1].finish_reason.as_deref(), Some("stop"));
        assert_eq!(streamed.response.id, "chatcmpl-stream");
        assert_eq!(streamed.response.model, "fast");
        assert_eq!(streamed.response.content, "你好");
        assert_eq!(streamed.response.finish_reason.as_deref(), Some("stop"));
        assert_eq!(
            streamed.response.usage.as_ref().map(|u| u.total_tokens),
            Some(5)
        );
        let stream_call = &env.transport.calls()[1];
        let stream_body: Value = serde_json::from_slice(&stream_call.body).unwrap();
        assert_eq!(stream_body["stream"], true);
        let audit = env
            .app
            .get_gateway_audit(GatewayAuditQuery {
                principal_id: Some(registration_id.clone()),
                ..Default::default()
            })
            .unwrap();
        assert!(audit
            .iter()
            .any(|record| record.action == "chat.completions" && record.status_code == 200));

        // Abort command validation and success.
        env.app.abort_plugin_ai_stream(&registration_id, "pm-ai-1").unwrap();
        let invalid_abort = env
            .app
            .abort_plugin_ai_stream(&registration_id, "   ")
            .unwrap_err();
        assert_eq!(invalid_abort.code, IpcErrorCode::Validation);
        assert_eq!(invalid_abort.detail.as_deref(), Some("invalid_argument"));
    }
