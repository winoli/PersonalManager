use super::*;

    // -- Schedule and policy commands -------------------------------------

    #[test]
    fn schedule_and_policy_commands_persist_readback_and_gate_shutdown() {
        let env = TestEnv::new("schedule-policy");
        let task_pkg = TempPackage::task("sched-pol");
        let (task_reg, _) = env.register_task(&task_pkg, OverlapPolicy::Skip);
        let service_pkg = TempPackage::service("sched-svc");
        let service_reg = env.register_service(&service_pkg, ServicePolicy::default());
        let spec = ScheduleSpec::Daily {
            local_time: chrono::NaiveTime::from_hms_opt(6, 30, 0).unwrap(),
            time_zone: "UTC".to_string(),
        };

        let preview = env.app.preview_task_schedule(&spec, Some(5)).unwrap();
        assert_eq!(preview.occurrences.len(), 5);
        assert_eq!(preview.occurrences[0], "2026-01-01T06:30:00.000Z");
        assert_eq!(preview.occurrences[1], "2026-01-02T06:30:00.000Z");

        let saved = env
            .app
            .save_task_schedule(&task_reg, &spec, Some(true), None)
            .unwrap();
        assert!(saved.enabled);
        assert!(!saved.schedule_id.is_empty());
        assert_eq!(
            saved.next_occurrence_utc.as_deref(),
            Some("2026-01-01T06:30:00.000Z")
        );
        let got = env.app.get_task_schedule(&task_reg).unwrap().unwrap();
        assert_eq!(got.schedule_id, saved.schedule_id);
        let detail = env.app.get_task_detail(&task_reg).unwrap();
        assert_eq!(detail.schedule.spec, Some(spec.clone()));
        assert_eq!(
            detail.schedule.next_occurrence_utc.as_deref(),
            Some("2026-01-01T06:30:00.000Z")
        );

        let disabled = env.app.set_task_schedule_enabled(&task_reg, false).unwrap();
        assert!(!disabled.enabled);
        assert_eq!(disabled.next_occurrence_utc, None);
        let enabled = env.app.set_task_schedule_enabled(&task_reg, true).unwrap();
        assert!(enabled.enabled);
        assert!(enabled.next_occurrence_utc.is_some());

        let task_policy = TaskPolicy {
            timeout_seconds: Some(120),
            max_retries: 2,
            retry_interval_seconds: 5,
            stop_grace_seconds: 20,
            overlap_policy: OverlapPolicy::QueueOne,
            max_parallel_executions: 2,
        };
        let task_policy_snapshot = env
            .app
            .update_task_policy(&task_reg, &task_policy)
            .unwrap();
        assert_eq!(task_policy_snapshot.policy.max_retries, 2);
        assert_eq!(task_policy_snapshot.policy.max_parallel_executions, 2);
        let detail = env.app.get_task_detail(&task_reg).unwrap();
        assert_eq!(detail.policy.timeout_seconds, Some(120));
        assert_eq!(detail.policy.overlap_policy, OverlapPolicy::QueueOne);
        assert_eq!(detail.policy.stop_grace_seconds, 20);

        let service_policy = ServicePolicy {
            auto_start: true,
            ready_timeout_seconds: 30,
            max_restarts: 2,
            restart_backoff_seconds: vec![1, 2],
            auto_restart_enabled: true,
            stable_reset_seconds: 120,
            stop_grace_seconds: 5,
        };
        let service_policy_snapshot = env
            .app
            .update_service_policy(&service_reg, &service_policy)
            .unwrap();
        assert!(service_policy_snapshot.policy.auto_start);
        let service_detail = env.app.get_service_detail(&service_reg).unwrap();
        assert!(service_detail.policy.auto_start);
        assert_eq!(service_detail.policy.ready_timeout_seconds, 30);
        assert_eq!(service_detail.policy.max_restarts, 2);
        assert!(service_detail.policy.auto_restart_enabled);
        assert_eq!(service_detail.policy.restart_backoff_seconds, vec![1, 2]);

        // Policy/schedule writes never launch scripts or services.
        let db = env.app.lifecycle().database();
        assert_eq!(
            db.read_json("SELECT COUNT(*) AS n FROM service_sessions", &[]).unwrap()[0]["n"],
            0
        );
        assert_eq!(
            db.read_json("SELECT COUNT(*) AS n FROM task_requests", &[]).unwrap()[0]["n"],
            0
        );
        let activity = env
            .app
            .get_activity_page(ActivityQuery {
                limit: Some(50),
                ..Default::default()
            })
            .unwrap();
        for kind in [
            "schedule_created",
            "schedule_disabled",
            "schedule_enabled",
            "task_policy_updated",
            "service_policy_updated",
        ] {
            assert!(
                activity.items.iter().any(|item| item.kind == kind),
                "missing activity {kind}"
            );
        }

        // Error mapping.
        let invalid_spec = ScheduleSpec::Interval {
            anchor_at: "2026-01-01T00:00:00Z".parse().unwrap(),
            period_secs: 30,
        };
        let error = env.app.preview_task_schedule(&invalid_spec, None).unwrap_err();
        assert_eq!(error.code, IpcErrorCode::Validation);
        assert_eq!(error.detail.as_deref(), Some("invalid_schedule"));
        let error = env
            .app
            .update_task_policy(
                &task_reg,
                &TaskPolicy {
                    max_parallel_executions: 17,
                    ..TaskPolicy::default()
                },
            )
            .unwrap_err();
        assert_eq!(error.code, IpcErrorCode::Validation);
        assert_eq!(error.detail.as_deref(), Some("invalid_task_policy"));
        let error = env
            .app
            .update_service_policy(
                &task_reg,
                &ServicePolicy::default(),
            )
            .unwrap_err();
        assert_eq!(error.code, IpcErrorCode::NotFound);
        let error = env
            .app
            .update_task_policy(
                &service_reg,
                &TaskPolicy::default(),
            )
            .unwrap_err();
        assert_eq!(error.code, IpcErrorCode::NotFound);

        let deleted = env.app.delete_task_schedule(&task_reg).unwrap();
        assert!(deleted.deleted);
        assert!(env.app.get_task_schedule(&task_reg).unwrap().is_none());

        env.lifecycle.shutdown().unwrap();
        let preview = env.app.preview_task_schedule(&spec, Some(5)).unwrap();
        assert_eq!(preview.occurrences.len(), 5);
        for error in [
            env.app.save_task_schedule(&task_reg, &spec, Some(true), None).unwrap_err(),
            env.app.set_task_schedule_enabled(&task_reg, true).unwrap_err(),
            env.app.delete_task_schedule(&task_reg).unwrap_err(),
            env.app.update_task_policy(&task_reg, &TaskPolicy::default()).unwrap_err(),
            env.app.update_service_policy(&service_reg, &ServicePolicy::default()).unwrap_err(),
        ] {
            assert_eq!(error.code, IpcErrorCode::Unavailable);
            assert_eq!(error.detail.as_deref(), Some("shutting_down"));
        }
    }

    // -- Task vertical slice ------------------------------------------------

    #[test]
    fn task_commands_cover_run_queue_cancel_stop_and_details() {
        let env = TestEnv::new("task");
        let pkg = TempPackage::task("queue");
        let (registration_id, task_definition_id) =
            env.register_task(&pkg, OverlapPolicy::QueueOne);
        env.executor.set_behavior(
            &task_definition_id,
            TaskBehavior::WaitCancel {
                started: std::sync::mpsc::channel().0,
            },
        );

        let receipt = env
            .app
            .run_task(
                &registration_id,
                Some(json!({})),
                Some("key-1".to_string()),
            )
            .unwrap();
        assert_eq!(receipt.outcome, crate::domain::request_state::RequestOutcome::Started);
        let execution_id = receipt.execution_id.clone().expect("execution id");
        wait_until("execution becomes active", || {
            let detail = env.app.get_task_detail(&registration_id).ok()?;
            detail
                .active_executions
                .iter()
                .any(|card| card.execution_id == execution_id)
                .then_some(())
        });

        // Navigation/dashboard surface the active task.
        let nav = env.app.get_shell_navigation().unwrap();
        assert_eq!(nav.items.len(), 1);
        assert_eq!(nav.items[0].id, registration_id);
        assert_eq!(nav.items[0].kind, "task");
        assert_eq!(nav.items[0].summary_kind, SummaryKind::Running);
        assert_eq!(nav.items[0].active_count, 1);
        assert!(!nav.items[0].queued);

        // Invalid inputs are rejected before hitting the service.
        let bad_inputs = env
            .app
            .run_task(&registration_id, Some(json!(["not-an-object"])), None)
            .unwrap_err();
        assert_eq!(bad_inputs.code, IpcErrorCode::Validation);
        assert_eq!(bad_inputs.detail.as_deref(), Some("invalid_inputs"));

        // Second submit takes the single queue slot.
        let queued = env
            .app
            .run_task(&registration_id, None, Some("key-2".to_string()))
            .unwrap();
        assert_eq!(queued.outcome, crate::domain::request_state::RequestOutcome::Queued);
        let queued_request_id = queued.request_id.clone();

        let detail = env.app.get_task_detail(&registration_id).unwrap();
        assert_eq!(detail.registration_id, registration_id);
        assert_eq!(detail.task_definition_id, task_definition_id);
        assert_eq!(detail.name, "Commands Task");
        assert_eq!(detail.active_executions.len(), 1);
        assert_eq!(detail.active_executions[0].execution_id, execution_id);
        assert!(detail.active_executions[0].stage.is_none());
        assert_eq!(detail.queued_one.as_ref().unwrap().request_id, queued_request_id);
        assert!(detail.allowed_actions.iter().any(|a| a.action == "run" && a.allowed));
        assert!(action(&detail.allowed_actions, "stopExecution").allowed);
        assert!(!action(&detail.allowed_actions, "stopAll").allowed);
        assert!(action(&detail.allowed_actions, "cancelQueued").allowed);

        // Execution detail is enriched from TaskService and lists attempts/artifacts honestly.
        let execution_detail = env.app.get_execution_detail(&execution_id).unwrap();
        assert_eq!(execution_detail.registration_id, registration_id);
        assert_eq!(
            execution_detail.execution.execution_id,
            execution_id
        );
        assert_eq!(execution_detail.execution.stage, None);
        assert_eq!(execution_detail.attempts.len(), 1);
        assert!(execution_detail.artifacts.is_empty());
        assert!(execution_detail.ui_blocks.is_empty());
        assert!(execution_detail.protocol_warnings.is_empty());

        // Cancel the queued request; allowed actions update accordingly.
        let cancelled = env.app.cancel_queued_request(&queued_request_id).unwrap();
        assert_eq!(
            cancelled.status,
            crate::domain::request_state::RequestStatus::Cancelled
        );
        let detail = env.app.get_task_detail(&registration_id).unwrap();
        assert!(detail.queued_one.is_none());
        assert!(!action(&detail.allowed_actions, "cancelQueued").allowed);

        // Stop the running execution and wait for terminal state.
        let stopping = env.app.stop_execution(&execution_id).unwrap();
        assert_eq!(stopping.execution_id, execution_id);
        wait_until("execution cancelled", || {
            let execution = env
                .app
                .get_execution_detail(&execution_id)
                .ok()?
                .execution;
            (execution.status == crate::domain::types::ExecutionState::Cancelled).then_some(())
        });
        let detail = env.app.get_task_detail(&registration_id).unwrap();
        assert!(detail.active_executions.is_empty());
        assert!(!action(&detail.allowed_actions, "stopExecution").allowed);

        // Unknown / non-task ids use the unified NotFound shape.
        let missing = env.app.get_task_detail("missing-id").unwrap_err();
        assert_eq!(missing.code, IpcErrorCode::NotFound);
        let missing = env.app.stop_execution("missing-exec").unwrap_err();
        assert_eq!(missing.code, IpcErrorCode::NotFound);
    }

    #[test]
    fn stop_task_executions_stops_all_active_and_queued_work() {
        let env = TestEnv::new("task-stop-all");
        let pkg = TempPackage::task("stop-all");
        let (registration_id, task_definition_id) =
            env.register_task(&pkg, OverlapPolicy::QueueOne);
        env.executor.set_behavior(
            &task_definition_id,
            TaskBehavior::WaitCancel {
                started: std::sync::mpsc::channel().0,
            },
        );
        let first = env.app.run_task(&registration_id, None, None).unwrap();
        let second = env.app.run_task(&registration_id, None, None).unwrap();
        assert!(second.outcome == crate::domain::request_state::RequestOutcome::Queued);

        let snapshots = env.app.stop_task_executions(&registration_id).unwrap();
        assert_eq!(snapshots.len(), 1);
        assert_eq!(
            snapshots[0].execution_id,
            first.execution_id.clone().unwrap()
        );

        wait_until("all executions terminal", || {
            let detail = env.app.get_task_detail(&registration_id).ok()?;
            (detail.active_executions.is_empty() && detail.queued_one.is_none()).then_some(())
        });
        let detail = env.app.get_task_detail(&registration_id).unwrap();
        assert_eq!(detail.summary_kind, SummaryKind::Idle);
        assert!(!action(&detail.allowed_actions, "stopAll").allowed);
    }

    // -- Shutdown gate ------------------------------------------------------

    #[test]
    fn shutdown_gates_task_and_service_start_actions() {
        let env = TestEnv::new("shutdown-gate");
        let task_pkg = TempPackage::task("shutdown-task");
        let (task_registration_id, _) =
            env.register_task(&task_pkg, OverlapPolicy::Skip);
        let service_pkg = TempPackage::service("shutdown-service");
        let service_registration_id = env.register_service(&service_pkg, ServicePolicy::default());

        env.lifecycle.shutdown().unwrap();

        let run_error = env.app.run_task(&task_registration_id, None, None).unwrap_err();
        assert_eq!(run_error.code, IpcErrorCode::Unavailable);
        assert_eq!(run_error.detail.as_deref(), Some("shutting_down"));

        let start_error = env.app.start_service(&service_registration_id).unwrap_err();
        assert_eq!(start_error.code, IpcErrorCode::Unavailable);
        assert_eq!(start_error.detail.as_deref(), Some("shutting_down"));

        let restart_error = env.app.restart_service(&service_registration_id).unwrap_err();
        assert_eq!(restart_error.code, IpcErrorCode::Unavailable);
        assert_eq!(restart_error.detail.as_deref(), Some("shutting_down"));

        let task_detail = env.app.get_task_detail(&task_registration_id).unwrap();
        let run = action(&task_detail.allowed_actions, "run");
        assert!(!run.allowed);
        assert_eq!(run.reason.as_deref(), Some("application is shutting down"));

        let service_detail = env.app.get_service_detail(&service_registration_id).unwrap();
        for name in ["start", "restart"] {
            let entry = action(&service_detail.allowed_actions, name);
            assert!(!entry.allowed);
            assert_eq!(entry.reason.as_deref(), Some("application is shutting down"));
        }
    }
