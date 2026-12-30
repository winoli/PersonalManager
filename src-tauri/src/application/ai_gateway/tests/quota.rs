//! Gateway usage summary aggregation tests.

use super::*;

    #[test]
    fn usage_summary_aggregates_current_local_day_forwarded_requests_and_limits() {
        let transport = ScriptedTransport::new();
        let (gateway, clock, db) = setup(transport);
        insert_registration(&db, "reg-task", "task");
        insert_registration(&db, "reg-plugin", "plugin");
        let mut task_policy = enable_policy(&gateway, "reg-task", vec!["fast"], 100);
        task_policy.daily_request_limit = 5;
        task_policy.daily_token_limit = 1000;
        gateway.save_script_ai_policy(task_policy).unwrap();
        let mut plugin_policy = ScriptAiPolicy::disabled("reg-plugin");
        plugin_policy.enabled = true;
        plugin_policy.allowed_models = vec!["fast".into()];
        plugin_policy.default_model = Some("fast".into());
        plugin_policy.daily_request_limit = 2;
        plugin_policy.daily_token_limit = 0;
        gateway.save_script_ai_policy(plugin_policy).unwrap();
        let mut caller_input = ExternalCallerInput::new("QQ Bot");
        caller_input.allowed_models = vec!["fast".into()];
        caller_input.default_model = Some("fast".into());
        caller_input.daily_request_limit = 7;
        caller_input.daily_token_limit = 0;
        let caller = gateway.create_external_caller(caller_input).unwrap();
        let caller_id = caller.caller.id.clone();

        let now = clock.now();
        let (date, day_start, day_end) = local_day_info(now);
        let day_start_dt = DateTime::parse_from_rfc3339(&day_start)
            .unwrap()
            .with_timezone(&Utc);
        let day_end_dt = DateTime::parse_from_rfc3339(&day_end)
            .unwrap()
            .with_timezone(&Utc);
        let today = format_ts(day_start_dt + ChronoDuration::minutes(30));
        let yesterday = format_ts(day_start_dt - ChronoDuration::minutes(30));
        let tomorrow = format_ts(day_end_dt + ChronoDuration::minutes(30));

        #[allow(clippy::too_many_arguments)]
        let insert = |principal_type: AuditPrincipalType,
                      principal_id: &str,
                      entry_type: GatewayEntryType,
                      upstream_provider: Option<&str>,
                      input_tokens: Option<u64>,
                      output_tokens: Option<u64>,
                      status_code: u16,
                      created_at: &str| {
            insert_audit(
                &db,
                &AuditInsert {
                    principal_type,
                    principal_id,
                    entry_type,
                    action: "chat.completions",
                    target_model: Some("fast"),
                    target_registration_id: None,
                    upstream_provider,
                    upstream_model: None,
                    duration_ms: Some(5),
                    input_tokens,
                    output_tokens,
                    status_code,
                    error_code: (status_code >= 400).then_some("upstream_error"),
                    created_at,
                },
            )
            .unwrap();
        };

        // Today: two forwarded task calls (one success, one upstream error),
        // one plugin call and one external caller call all count as requests.
        insert(
            AuditPrincipalType::RunScopedScript,
            "reg-task",
            GatewayEntryType::AiProxy,
            Some("Primary"),
            Some(10),
            Some(20),
            200,
            &today,
        );
        insert(
            AuditPrincipalType::RunScopedScript,
            "reg-task",
            GatewayEntryType::AiProxy,
            Some("Primary"),
            Some(5),
            Some(0),
            502,
            &today,
        );
        insert(
            AuditPrincipalType::Plugin,
            "reg-plugin",
            GatewayEntryType::AiProxy,
            Some("Primary"),
            Some(7),
            Some(8),
            200,
            &today,
        );
        insert(
            AuditPrincipalType::ExternalCaller,
            &caller_id,
            GatewayEntryType::AiProxy,
            Some("Primary"),
            Some(3),
            Some(4),
            200,
            &today,
        );
        // Rejected before forwarding and non-AI-proxy entries are excluded.
        insert(
            AuditPrincipalType::RunScopedScript,
            "reg-task",
            GatewayEntryType::AiProxy,
            None,
            Some(99),
            Some(99),
            403,
            &today,
        );
        insert(
            AuditPrincipalType::RunScopedScript,
            "reg-task",
            GatewayEntryType::HttpApi,
            None,
            Some(50),
            Some(50),
            200,
            &today,
        );
        // Adjacent local days must not leak into today's totals.
        insert(
            AuditPrincipalType::RunScopedScript,
            "reg-task",
            GatewayEntryType::AiProxy,
            Some("Primary"),
            Some(100),
            Some(100),
            200,
            &yesterday,
        );
        insert(
            AuditPrincipalType::RunScopedScript,
            "reg-task",
            GatewayEntryType::AiProxy,
            Some("Primary"),
            Some(100),
            Some(100),
            200,
            &tomorrow,
        );

        let summary = gateway.usage_summary().unwrap();
        assert_eq!(summary.date, date);
        assert_eq!(summary.total_requests, 4);
        assert_eq!(summary.error_requests, 1);
        assert_eq!(summary.total_input_tokens, 25);
        assert_eq!(summary.total_output_tokens, 32);
        assert_eq!(summary.principals.len(), 3);

        let by_id = |id: &str| {
            summary
                .principals
                .iter()
                .find(|principal| principal.principal_id == id)
                .unwrap_or_else(|| panic!("missing principal {id}"))
        };
        let task = by_id("reg-task");
        assert_eq!(task.principal_name.as_deref(), Some("reg-task"));
        assert_eq!(task.requests, 2);
        assert_eq!(task.input_tokens, 15);
        assert_eq!(task.output_tokens, 20);
        assert_eq!(task.daily_request_limit, Some(5));
        assert_eq!(task.daily_token_limit, Some(1000));
        let plugin = by_id("reg-plugin");
        assert_eq!(plugin.requests, 1);
        assert_eq!(plugin.daily_request_limit, Some(2));
        assert_eq!(plugin.daily_token_limit, None);
        let caller_usage = by_id(&caller_id);
        assert_eq!(caller_usage.principal_name.as_deref(), Some("QQ Bot"));
        assert_eq!(caller_usage.requests, 1);
        assert_eq!(caller_usage.input_tokens, 3);
        assert_eq!(caller_usage.output_tokens, 4);
        assert_eq!(caller_usage.daily_request_limit, Some(7));
        assert_eq!(caller_usage.daily_token_limit, None);
    }
