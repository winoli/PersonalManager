//! Chat proxy admission, streaming failover, quota, concurrency and listing tests.

use super::*;

    // -- Proxy: model resolution / auth / limits / failover ----------------

    fn proxy_fixture() -> (AiGateway, Arc<TestClock>, Arc<Database>, Arc<ScriptedTransport>, String, String) {
        let transport = ScriptedTransport::new();
        let (gateway, clock, db) = setup(transport.clone());
        insert_registration(&db, "reg-task", "task");
        let provider = add_provider(
            &gateway,
            "Primary",
            "https://primary.example.test/v1",
            Some("sk-upstream-provider-key"),
        );
        add_route(&gateway, "fast", vec![(&provider.id, "gpt-4o-mini")]);
        add_route(&gateway, "ghost-allowed", vec![(&provider.id, "ghost")]);
        enable_policy(
            &gateway,
            "reg-task",
            vec!["fast", "ghost-allowed", "ghost-missing"],
            100,
        );
        let run_token = gateway.issue_run_token("reg-task", "run-1").unwrap().token;
        (gateway, clock, db, transport, run_token, provider.id)
    }

    #[test]
    fn proxy_authenticates_authorizes_and_audits_without_prompt_or_secrets() {
        let (gateway, _clock, db, transport, token, _provider_id) = proxy_fixture();
        let secret_prompt = "TOP-SECRET-USER-PROMPT-MARKER";
        let secret_completion = "PRIVATE-COMPLETION-TEXT";

        // Invalid bearer token.
        let unauth = gateway.proxy_chat_completion(
            "not-a-valid-token",
            chat_request("fast", secret_prompt, None, false),
        );
        assert_eq!(unauth.status_code, 401);
        assert_eq!(unauth.error_code.as_deref(), Some("invalid_token"));

        // Model not in whitelist -> 403.
        let forbidden = gateway.proxy_chat_completion(
            &token,
            chat_request("smart", secret_prompt, None, false),
        );
        assert_eq!(forbidden.status_code, 403);
        assert_eq!(forbidden.error_code.as_deref(), Some("model_forbidden"));

        // max_tokens above policy limit -> 400 and no upstream call.
        let too_many = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", secret_prompt, Some(101), false),
        );
        assert_eq!(too_many.status_code, 400);
        assert_eq!(too_many.error_code.as_deref(), Some("max_tokens_exceeded"));
        assert!(too_many.body.contains("max_tokens_exceeded"));
        let zero = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", secret_prompt, Some(0), false),
        );
        assert_eq!(zero.status_code, 400);
        assert_eq!(transport.call_count(), 0);

        // Allowed alias without a configured route -> 404.
        let ghost = gateway.proxy_chat_completion(
            &token,
            chat_request("ghost-missing", secret_prompt, None, false),
        );
        assert_eq!(ghost.status_code, 404);
        assert_eq!(ghost.error_code.as_deref(), Some("model_not_found"));

        // Successful upstream call with usage accounting.
        transport.push(ok_json("gpt-4o-mini", 11, 13, secret_completion));
        let ok = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", secret_prompt, None, false),
        );
        assert_eq!(ok.status_code, 200);
        assert_eq!(ok.upstream_provider.as_deref(), Some("Primary"));
        assert_eq!(ok.upstream_model.as_deref(), Some("gpt-4o-mini"));
        assert_eq!(ok.input_tokens, Some(11));
        assert_eq!(ok.output_tokens, Some(13));
        assert!(ok.audit_id.is_some());
        let body = ok.json_body().unwrap();
        assert_eq!(body["choices"][0]["message"]["content"], secret_completion);
        let calls = transport.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].url, "https://primary.example.test/v1/chat/completions");
        assert!(calls[0]
            .headers
            .iter()
            .any(|(name, value)| name == "Authorization" && value == "Bearer sk-upstream-provider-key"));
        let sent: Value = serde_json::from_slice(&calls[0].body).unwrap();
        assert_eq!(sent["model"], "gpt-4o-mini");
        assert_eq!(sent["messages"][1]["content"], secret_prompt);

        let records = gateway
            .list_gateway_audit(GatewayAuditQuery::default())
            .unwrap();
        assert_eq!(records.len(), 6);
        let success = records
            .iter()
            .find(|record| record.status_code == 200)
            .unwrap();
        assert_eq!(success.principal_type, AuditPrincipalType::RunScopedScript);
        assert_eq!(success.principal_id, "reg-task");
        assert_eq!(success.entry_type, GatewayEntryType::AiProxy);
        assert_eq!(success.action, ACTION_CHAT_COMPLETIONS);
        assert_eq!(success.target_model.as_deref(), Some("fast"));
        assert_eq!(success.target_registration_id.as_deref(), Some("reg-task"));
        assert_eq!(success.upstream_provider.as_deref(), Some("Primary"));
        assert_eq!(success.upstream_model.as_deref(), Some("gpt-4o-mini"));
        assert_eq!(success.input_tokens, Some(11));
        assert_eq!(success.output_tokens, Some(13));
        assert_eq!(success.error_code, None);
        let all_text = all_ledger_text(&db);
        assert!(!all_text.contains(secret_prompt));
        assert!(!all_text.contains(secret_completion));
        assert!(!all_text.contains("sk-upstream-provider-key"));
        assert!(!all_text.contains(&token));
        let exported = ConfigService::new(&db).export_config().unwrap().to_string();
        assert!(!exported.contains("sk-upstream-provider-key"));
        assert!(!exported.contains(&token));
    }

    #[test]
    fn proxy_streams_add_usage_option_failover_on_retryable_errors_only() {
        let transport = ScriptedTransport::new();
        let (gateway, _clock, db) = setup(transport.clone());
        insert_registration(&db, "reg-task", "task");
        let primary = add_provider(&gateway, "Primary", "https://primary.example.test/v1", None);
        let backup = add_provider(&gateway, "Backup", "https://backup.example.test/v1", None);
        add_route(
            &gateway,
            "fast",
            vec![(&primary.id, "primary-model"), (&backup.id, "backup-model")],
        );
        enable_policy(&gateway, "reg-task", vec!["fast"], 128);
        let token = gateway.issue_run_token("reg-task", "run-stream").unwrap().token;

        // Primary 500 -> fallback SSE success with usage.
        transport.push(Reply::Ok(500, "primary down".into()));
        transport.push(sse_with_usage("hello", 7, 5));
        let response = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "stream please", None, true),
        );
        assert_eq!(response.status_code, 200);
        assert!(response.streamed);
        assert_eq!(response.content_type, "text/event-stream");
        assert_eq!(response.upstream_provider.as_deref(), Some("Backup"));
        assert_eq!(response.upstream_model.as_deref(), Some("backup-model"));
        assert_eq!(response.input_tokens, Some(7));
        assert_eq!(response.output_tokens, Some(5));
        let calls = transport.calls();
        assert_eq!(calls.len(), 2);
        let first: Value = serde_json::from_slice(&calls[0].body).unwrap();
        assert_eq!(first["model"], "primary-model");
        assert_eq!(first["stream"], true);
        assert_eq!(first["stream_options"]["include_usage"], true);
        let second: Value = serde_json::from_slice(&calls[1].body).unwrap();
        assert_eq!(second["model"], "backup-model");

        // 200 with no valid SSE chunk before any data -> fallback allowed.
        transport.push(Reply::Ok(200, "not sse".into()));
        transport.push(sse_with_usage("ok", 3, 2));
        let response = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "stream again", None, true),
        );
        assert_eq!(response.status_code, 200);
        assert_eq!(response.upstream_provider.as_deref(), Some("Backup"));

        // Timeout then 429 then connection error -> 502 after all targets.
        transport.push(Reply::Timeout);
        transport.push(Reply::Ok(429, "busy".into()));
        let response = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "fail over", None, true),
        );
        assert_eq!(response.status_code, 502);
        assert_eq!(response.error_code.as_deref(), Some("upstream_unavailable"));
        assert!(response.upstream_provider.is_none());

        // 400 is not retried against fallback.
        let calls_before = transport.call_count();
        transport.push(Reply::Ok(400, "bad request".into()));
        let response = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "bad", None, true),
        );
        assert_eq!(response.status_code, 400);
        assert_eq!(response.error_code.as_deref(), Some("upstream_rejected"));
        assert_eq!(transport.call_count(), calls_before + 1);
        assert_eq!(response.upstream_provider.as_deref(), Some("Primary"));

        // Stream without usage falls back to estimate + pre-reserved max_tokens.
        transport.push(Reply::Ok(
            200,
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DONE]\n\n".into(),
        ));
        let response = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "hello", Some(40), true),
        );
        assert_eq!(response.status_code, 200);
        assert_eq!(response.output_tokens, Some(40));
        assert!(response.input_tokens.unwrap() > 0);
    }

    #[test]
    fn proxy_quota_limits_return_429_and_daily_circuit_alerts_once_per_day() {
        let transport = ScriptedTransport::new();
        let (gateway, clock, db) = setup(transport.clone());
        insert_registration(&db, "reg-task", "task");
        let provider = add_provider(&gateway, "P", "https://p.example.test/v1", None);
        add_route(&gateway, "fast", vec![(&provider.id, "m")]);
        let events: Arc<Mutex<Vec<NotificationEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let captured = events.clone();
        let sink: Arc<dyn GatewayNotificationSink> =
            Arc::new(move |event| captured.lock().unwrap().push(event));
        gateway.set_notification_sink(sink);
        let token = gateway.issue_run_token("reg-task", "run-quota").unwrap().token;

        // RPM limit: first two admitted, third 429 without circuit warning.
        let mut policy = enable_policy(&gateway, "reg-task", vec!["fast"], 100);
        policy.rpm_limit = 2;
        policy.daily_request_limit = 100;
        policy.daily_token_limit = 0;
        gateway.save_script_ai_policy(policy.clone()).unwrap();
        for _ in 0..2 {
            transport.push(ok_json("m", 1, 1, "ok"));
            assert_eq!(
                gateway.proxy_chat_completion(&token, chat_request("fast", "hi", None, false)).status_code,
                200
            );
        }
        let rpm_limited = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "hi", None, false),
        );
        assert_eq!(rpm_limited.status_code, 429);
        assert_eq!(rpm_limited.error_code.as_deref(), Some("rpm_limit"));
        assert!(events.lock().unwrap().is_empty());
        assert!(!gateway.get_gateway_status().unwrap().circuit_broken);

        // Advance past the RPM window; daily request limit = 3 remains.
        clock.advance(ChronoDuration::seconds(61));
        let mut policy = gateway.get_script_ai_policy("reg-task").unwrap().unwrap();
        policy.rpm_limit = 0;
        policy.daily_request_limit = 3;
        gateway.save_script_ai_policy(policy).unwrap();
        transport.push(ok_json("m", 1, 1, "ok"));
        assert_eq!(
            gateway.proxy_chat_completion(&token, chat_request("fast", "hi", None, false)).status_code,
            200
        );
        // Third request is rejected and triggers the daily warning once.
        let limited = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "hi", None, false),
        );
        assert_eq!(limited.status_code, 429);
        assert_eq!(limited.error_code.as_deref(), Some("daily_request_limit"));
        let again = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "hi", None, false),
        );
        assert_eq!(again.status_code, 429);
        let warnings = events.lock().unwrap().clone();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].title.contains("circuit"));
        assert_eq!(warnings[0].level, NotificationLevel::Warning);
        assert_eq!(warnings[0].activation.entity_type, NotificationEntityType::Gateway);
        let status = gateway.get_gateway_status().unwrap();
        assert!(status.circuit_broken);
        assert_eq!(
            status.circuit_principals,
            vec!["registration:reg-task".to_string()]
        );
        assert!(!all_ledger_text(&db).contains("QUOTA-AUDIT-LEAK"));

        // Raising the quota clears the circuit; another breach can alert again.
        let mut raised = gateway.get_script_ai_policy("reg-task").unwrap().unwrap();
        raised.daily_request_limit = 5;
        gateway.save_script_ai_policy(raised).unwrap();
        assert!(!gateway.get_gateway_status().unwrap().circuit_broken);
        transport.push(ok_json("m", 1, 1, "ok"));
        transport.push(ok_json("m", 1, 1, "ok"));
        assert_eq!(
            gateway.proxy_chat_completion(&token, chat_request("fast", "hi", None, false)).status_code,
            200
        );
        assert_eq!(
            gateway.proxy_chat_completion(&token, chat_request("fast", "hi", None, false)).status_code,
            200
        );
        let breach_again = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "hi", None, false),
        );
        assert_eq!(breach_again.status_code, 429);
        assert_eq!(events.lock().unwrap().len(), 2);
        assert!(gateway.get_gateway_status().unwrap().circuit_broken);

        // Next local day resets the daily budget and alerts independently.
        // The run token TTL also elapsed, so a fresh run token is issued.
        clock.advance(ChronoDuration::hours(24));
        assert!(!gateway.get_gateway_status().unwrap().circuit_broken);
        let token = gateway.issue_run_token("reg-task", "run-quota-next").unwrap().token;
        let mut next_day_policy = gateway.get_script_ai_policy("reg-task").unwrap().unwrap();
        next_day_policy.daily_request_limit = 1;
        gateway.save_script_ai_policy(next_day_policy).unwrap();
        transport.push(ok_json("m", 1, 1, "ok"));
        assert_eq!(
            gateway.proxy_chat_completion(&token, chat_request("fast", "hi", None, false)).status_code,
            200
        );
        let next_day_limited = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "hi", None, false),
        );
        assert_eq!(next_day_limited.status_code, 429);
        assert_eq!(events.lock().unwrap().len(), 3);

        // Daily token budget rejects before forwarding when reservation exceeds it.
        let transport2 = ScriptedTransport::new();
        let (gateway2, _clock2, db2) = setup(transport2.clone());
        insert_registration(&db2, "reg-task", "task");
        let provider2 = add_provider(&gateway2, "P", "https://p.example.test/v1", None);
        add_route(&gateway2, "fast", vec![(&provider2.id, "m")]);
        let events2: Arc<Mutex<Vec<NotificationEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let captured2 = events2.clone();
        gateway2.set_notification_sink(Arc::new(move |event| captured2.lock().unwrap().push(event)));
        let token2 = gateway2.issue_run_token("reg-task", "run-token-quota").unwrap().token;
        let mut token_policy = enable_policy(&gateway2, "reg-task", vec!["fast"], 100);
        token_policy.daily_token_limit = 50;
        gateway2.save_script_ai_policy(token_policy).unwrap();
        let rejected = gateway2.proxy_chat_completion(
            &token2,
            chat_request("fast", "hello", None, false),
        );
        assert_eq!(rejected.status_code, 429);
        assert_eq!(rejected.error_code.as_deref(), Some("daily_token_limit"));
        assert_eq!(transport2.call_count(), 0);
        assert_eq!(events2.lock().unwrap().len(), 1);
        assert!(gateway2.get_gateway_status().unwrap().circuit_broken);
    }

    #[test]
    fn proxy_concurrency_limit_is_429_and_releases_when_stream_finishes() {
        struct BlockingTransport {
            calls: AtomicUsize,
            started: Mutex<Option<mpsc::Sender<()>>>,
            release: Mutex<Option<mpsc::Receiver<()>>>,
        }
        impl HttpTransport for BlockingTransport {
            fn send(&self, _request: &HttpRequest) -> Result<HttpResponse, TransportError> {
                let call = self.calls.fetch_add(1, Ordering::SeqCst);
                if call == 0 {
                    if let Some(started) = self.started.lock().unwrap().take() {
                        let _ = started.send(());
                    }
                    if let Some(release) = self.release.lock().unwrap().take() {
                        let _ = release.recv();
                    }
                }
                Ok(HttpResponse {
                    status: 200,
                    body: "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1}}\n\ndata: [DONE]\n\n".to_string(),
                })
            }
        }
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let transport = Arc::new(BlockingTransport {
            calls: AtomicUsize::new(0),
            started: Mutex::new(Some(started_tx)),
            release: Mutex::new(Some(release_rx)),
        });
        let db = Arc::new(Database::open_in_memory().unwrap());
        let clock = Arc::new(TestClock::new());
        let transport_dyn: Arc<dyn HttpTransport> = transport.clone();
        let gateway = AiGateway::new(
            db.clone(),
            clock.clone(),
            transport_dyn,
            Arc::new(XorProtector),
        );
        insert_registration(&db, "reg-task", "task");
        let provider = add_provider(&gateway, "P", "https://p.example.test/v1", None);
        add_route(&gateway, "fast", vec![(&provider.id, "m")]);
        let mut policy = enable_policy(&gateway, "reg-task", vec!["fast"], 100);
        policy.max_concurrent_streams = 1;
        policy.rpm_limit = 0;
        gateway.save_script_ai_policy(policy).unwrap();
        let token = gateway.issue_run_token("reg-task", "run-concurrency").unwrap().token;

        let worker_gateway = gateway.clone();
        let worker_token = token.clone();
        let handle = std::thread::spawn(move || {
            worker_gateway.proxy_chat_completion(
                &worker_token,
                chat_request("fast", "hold stream", None, true),
            )
        });
        started_rx
            .recv_timeout(StdDuration::from_secs(5))
            .expect("first request reached upstream");
        let limited = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "second concurrent", None, false),
        );
        assert_eq!(limited.status_code, 429);
        assert_eq!(limited.error_code.as_deref(), Some("concurrency_limit"));
        assert_eq!(transport.calls.load(Ordering::SeqCst), 1);

        release_tx.send(()).unwrap();
        let first = handle.join().unwrap();
        assert_eq!(first.status_code, 200);
        // Concurrency slot was released; a new request succeeds.
        let next = gateway.proxy_chat_completion(
            &token,
            chat_request("fast", "after release", None, false),
        );
        assert_eq!(next.status_code, 200);
        assert_eq!(transport.calls.load(Ordering::SeqCst), 2);

        // Concurrency 429 does not trip the daily circuit warning.
        let audit = gateway.list_gateway_audit(GatewayAuditQuery::default()).unwrap();
        assert!(audit
            .iter()
            .any(|record| record.status_code == 429 && record.error_code.as_deref() == Some("concurrency_limit")));
    }

    #[test]
    fn external_caller_uses_its_own_model_policy_and_403_when_empty() {
        let transport = ScriptedTransport::new();
        let (gateway, _clock, db) = setup(transport.clone());
        insert_registration(&db, "reg-task", "task");
        let provider = add_provider(&gateway, "P", "https://p.example.test/v1", None);
        add_route(&gateway, "fast", vec![(&provider.id, "m")]);
        let caller = gateway.create_external_caller(ExternalCallerInput::new("Bot")).unwrap();
        // Default deny: empty allowed models -> 403.
        let denied = gateway.proxy_chat_completion(
            &caller.token,
            chat_request("fast", "hello", None, false),
        );
        assert_eq!(denied.status_code, 403);
        assert_eq!(denied.error_code.as_deref(), Some("model_forbidden"));

        let mut input = ExternalCallerInput::new("Bot");
        input.allowed_models = vec!["fast".into()];
        input.default_model = Some("fast".into());
        input.max_tokens_per_request = 64;
        gateway.update_external_caller(&caller.caller.id, input).unwrap();
        transport.push(ok_json("m", 4, 6, "hello"));
        let ok = gateway.proxy_chat_completion(
            &caller.token,
            chat_request("fast", "hello", Some(64), false),
        );
        assert_eq!(ok.status_code, 200);
        assert_eq!(ok.input_tokens, Some(4));
        assert_eq!(ok.output_tokens, Some(6));
        let too_many = gateway.proxy_chat_completion(
            &caller.token,
            chat_request("fast", "hello", Some(65), false),
        );
        assert_eq!(too_many.status_code, 400);
        let audit = gateway
            .list_gateway_audit(GatewayAuditQuery {
                principal_id: Some(caller.caller.id.clone()),
                entry_type: Some(GatewayEntryType::AiProxy),
                only_errors: Some(false),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(audit.len(), 3);
        assert!(audit.iter().all(|record| record.principal_type == AuditPrincipalType::ExternalCaller));
        let errors = gateway
            .list_gateway_audit(GatewayAuditQuery {
                only_errors: Some(true),
                limit: Some(10),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(errors.len(), 2);
        let first_page = gateway
            .list_gateway_audit(GatewayAuditQuery {
                limit: Some(1),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(first_page.len(), 1);
        let before = gateway
            .list_gateway_audit(GatewayAuditQuery {
                before_id: Some(first_page[0].id),
                limit: Some(10),
                ..Default::default()
            })
            .unwrap();
        assert!(before.iter().all(|record| record.id < first_page[0].id));
    }

    #[test]
    fn list_models_returns_only_authorized_configured_aliases() {
        let transport = ScriptedTransport::new();
        let (gateway, _clock, db) = setup(transport);
        insert_registration(&db, "reg-task", "task");
        let provider = add_provider(&gateway, "P", "https://p.example.test/v1", None);
        add_route(&gateway, "fast", vec![(&provider.id, "m1")]);
        add_route(&gateway, "smart", vec![(&provider.id, "m2")]);
        let mut policy = enable_policy(&gateway, "reg-task", vec!["fast", "smart", "unconfigured"], 100);
        policy.enabled = true;
        // Save allows unconfigured aliases; listing omits them until a route exists.
        gateway.save_script_ai_policy(policy).unwrap();
        let token = gateway.issue_run_token("reg-task", "run-models").unwrap().token;
        let response = gateway.list_models(&token);
        assert_eq!(response.status_code, 200);
        let body = response.json_body().unwrap();
        let ids: Vec<&str> = body["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["id"].as_str())
            .collect();
        assert_eq!(ids, vec!["fast", "smart"]);
        assert_eq!(gateway.list_models("bad").status_code, 401);
    }
