use super::*;

    fn grant_plugin_target(
        env: &TestEnv,
        plugin_registration_id: &str,
        target_registration_id: &str,
        read: bool,
        trigger: bool,
        stop: bool,
    ) {
        env.app
            .set_caller_script_permission(CallerScriptPermissionInput {
                principal_type: PrincipalType::Plugin,
                principal_id: plugin_registration_id.to_string(),
                registration_id: target_registration_id.to_string(),
                read,
                trigger,
                stop,
            })
            .unwrap();
    }

    #[test]
    fn plugin_capability_commands_enforce_permission_and_task_acl() {
        let env = TestEnv::new("plugin-cap-task");
        let (_no_cap_pkg, no_capability) =
            bridge_plugin_fixture(&env, "cap-no-perm", &["storage"]);
        let denied_list = env
            .app
            .list_plugin_capability_targets(&no_capability)
            .unwrap_err();
        assert_eq!(denied_list.code, IpcErrorCode::Forbidden);
        assert_eq!(denied_list.detail.as_deref(), Some("forbidden"));

        let (_pkg, plugin_id) = bridge_plugin_fixture(&env, "cap-task", &["capabilities"]);
        let task_pkg = TempPackage::task("cap-target");
        let (task_registration, task_definition) =
            env.register_task(&task_pkg, OverlapPolicy::QueueOne);

        assert!(env
            .app
            .list_plugin_capability_targets(&plugin_id)
            .unwrap()
            .is_empty());
        let acl_denied = env
            .app
            .get_plugin_capability_task_status(&plugin_id, &task_registration)
            .unwrap_err();
        assert_eq!(acl_denied.code, IpcErrorCode::Forbidden);
        assert_eq!(acl_denied.detail.as_deref(), Some("acl_denied"));
        let run_denied = env
            .app
            .run_plugin_capability_task(&plugin_id, &task_registration, None, None)
            .unwrap_err();
        assert_eq!(run_denied.code, IpcErrorCode::Forbidden);
        assert_eq!(run_denied.detail.as_deref(), Some("acl_denied"));

        grant_plugin_target(&env, &plugin_id, &task_registration, true, true, true);
        let targets = env
            .app
            .list_plugin_capability_targets(&plugin_id)
            .unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].registration_id, task_registration);
        assert_eq!(targets[0].kind, "task");
        assert!(targets[0].grants.read && targets[0].grants.trigger && targets[0].grants.stop);
        let status = env
            .app
            .get_plugin_capability_task_status(&plugin_id, &task_registration)
            .unwrap();
        assert_eq!(status.registration_id, task_registration);

        env.executor.set_behavior(
            &task_definition,
            TaskBehavior::WaitCancel {
                started: std::sync::mpsc::channel().0,
            },
        );
        let receipt = env
            .app
            .run_plugin_capability_task(&plugin_id, &task_registration, None, Some("idem-1"))
            .unwrap();
        assert_eq!(receipt.outcome, "started");
        let execution_id = receipt.execution_id.clone().expect("execution id");
        let request_row = env
            .app
            .lifecycle()
            .database()
            .read_json(
                "SELECT principal_type, principal_id, trigger_type
                 FROM task_requests WHERE id = ?1",
                &[&receipt.request_id],
            )
            .unwrap();
        assert_eq!(request_row[0]["principal_type"], json!("plugin"));
        assert_eq!(request_row[0]["principal_id"], json!(plugin_id));
        assert_eq!(request_row[0]["trigger_type"], json!("plugin"));

        let request = env
            .app
            .get_plugin_capability_request(&plugin_id, &receipt.request_id)
            .unwrap();
        assert_eq!(request["requestId"], json!(receipt.request_id));
        assert_eq!(request["status"], json!("started"));
        let execution = env
            .app
            .get_plugin_capability_execution(&plugin_id, &execution_id)
            .unwrap();
        assert_eq!(execution["executionId"], json!(execution_id));
        assert!(execution["revision"].as_u64().is_some());
        assert!(matches!(
            execution["status"].as_str(),
            Some("starting") | Some("running")
        ));

        let not_ready = env
            .app
            .get_plugin_capability_execution_result(&plugin_id, &execution_id, None)
            .unwrap_err();
        assert_eq!(not_ready.code, IpcErrorCode::Conflict);
        assert_eq!(not_ready.detail.as_deref(), Some("not_ready"));
        let artifacts_not_ready = env
            .app
            .get_plugin_capability_artifacts(&plugin_id, &execution_id, None)
            .unwrap_err();
        assert_eq!(artifacts_not_ready.code, IpcErrorCode::Conflict);
        assert_eq!(artifacts_not_ready.detail.as_deref(), Some("not_ready"));

        env.app
            .stop_plugin_capability_execution(&plugin_id, &execution_id)
            .unwrap();
        wait_until("capability execution reaches terminal state", || {
            let execution = env
                .app
                .get_plugin_capability_execution(&plugin_id, &execution_id)
                .ok()?;
            matches!(
                execution["status"].as_str(),
                Some("succeeded") | Some("failed") | Some("timed_out")
                    | Some("cancelled") | Some("interrupted")
            )
            .then_some(())
        });
        let results = env
            .app
            .get_plugin_capability_execution_result(&plugin_id, &execution_id, None)
            .unwrap();
        assert_eq!(results["executionId"], json!(execution_id));
        assert_eq!(results["items"], json!([]));
        assert_eq!(results["nextCursor"], Value::Null);
        assert_eq!(results["truncated"], json!(false));
        let artifacts = env
            .app
            .get_plugin_capability_artifacts(&plugin_id, &execution_id, None)
            .unwrap();
        assert_eq!(artifacts["executionId"], json!(execution_id));
        assert_eq!(artifacts["items"], json!([]));

        // Queued request cancellation through the same plugin principal.
        env.executor.set_behavior(
            &task_definition,
            TaskBehavior::WaitCancel {
                started: std::sync::mpsc::channel().0,
            },
        );
        let active = env
            .app
            .run_plugin_capability_task(&plugin_id, &task_registration, None, Some("idem-2"))
            .unwrap();
        assert_eq!(active.outcome, "started");
        let queued = env
            .app
            .run_plugin_capability_task(&plugin_id, &task_registration, None, Some("idem-3"))
            .unwrap();
        assert_eq!(queued.outcome, "queued");
        let queued_view = env
            .app
            .get_plugin_capability_request(&plugin_id, &queued.request_id)
            .unwrap();
        assert_eq!(queued_view["status"], json!("queued"));
        let cancelled = env
            .app
            .cancel_plugin_capability_request(&plugin_id, &queued.request_id)
            .unwrap();
        assert_eq!(cancelled["status"], json!("cancelled"));
        let cancelled_again = env
            .app
            .cancel_plugin_capability_request(&plugin_id, &queued.request_id)
            .unwrap();
        assert_eq!(cancelled_again["status"], json!("cancelled"));
        env.app
            .stop_plugin_capability_execution(&plugin_id, &active.execution_id.unwrap())
            .unwrap();

        // Revoking the target ACL immediately hides and blocks the target.
        grant_plugin_target(&env, &plugin_id, &task_registration, false, false, false);
        assert!(env
            .app
            .list_plugin_capability_targets(&plugin_id)
            .unwrap()
            .is_empty());
        let revoked = env
            .app
            .get_plugin_capability_task_status(&plugin_id, &task_registration)
            .unwrap_err();
        assert_eq!(revoked.code, IpcErrorCode::Forbidden);
        assert_eq!(revoked.detail.as_deref(), Some("acl_denied"));
    }

    #[test]
    fn plugin_capability_service_dependency_and_service_controls() {
        let env = TestEnv::new("plugin-cap-service");
        let service_pkg = TempPackage::service("cap-svc");
        let service_registration = env.register_service(
            &service_pkg,
            ServicePolicy {
                auto_start: false,
                ..ServicePolicy::default()
            },
        );
        let service_manifest_id = env
            .app
            .get_plugin_package_detail(&service_registration)
            .unwrap()
            .manifest_id;
        let plugin_pkg = TempPackage::with_manifest(
            "cap-svc-bridge",
            json!({
                "manifestVersion": 2,
                "protocolVersion": "1.2",
                "id": "pm.test.commands.cap-svc-bridge",
                "name": "Capability Service Plugin",
                "version": "1.0.0",
                "kind": "plugin",
                "permissions": ["actions", "capabilities"],
                "serviceDependencies": [{"manifestId": service_manifest_id}],
                "actions": [{
                    "id": "act",
                    "label": "Act",
                    "executable": "./run.exe",
                    "args": ["--fixture"],
                    "workingDirectory": "."
                }],
                "contributions": {
                    "sidebarPages": [{
                        "id": "main",
                        "title": "Main",
                        "renderer": "declarative",
                        "actionId": "act"
                    }]
                }
            }),
        );
        let plugin_id = env
            .app
            .register_package(RegisterPackageRequest {
                directory: plugin_pkg.root.to_string_lossy().into_owned(),
                display_name: Some("Capability Service Plugin".to_string()),
                trust_confirmed: true,
                task_policy: None,
                service_policy: None,
            })
            .unwrap()
            .registration_id;

        let undeclared = env
            .app
            .get_plugin_capability_service_dependency(&plugin_id, "other.service")
            .unwrap_err();
        assert_eq!(undeclared.code, IpcErrorCode::Validation);
        assert_eq!(undeclared.detail.as_deref(), Some("invalid_argument"));
        let unbound = env
            .app
            .get_plugin_capability_service_dependency(&plugin_id, &service_manifest_id)
            .unwrap();
        assert_eq!(unbound.state, "unbound");
        assert!(unbound.registration_id.is_none() && unbound.version.is_none());
        assert!(unbound.session_id.is_none() && unbound.url.is_none());

        env.app
            .bind_plugin_service(&plugin_id, &service_registration)
            .unwrap();
        // Bound but without target read ACL -> still unbound without leaking target.
        let unread = env
            .app
            .get_plugin_capability_service_dependency(&plugin_id, &service_manifest_id)
            .unwrap();
        assert_eq!(unread.state, "unbound");
        assert!(unread.registration_id.is_none());

        grant_plugin_target(&env, &plugin_id, &service_registration, true, true, true);
        let stopped = env
            .app
            .get_plugin_capability_service_dependency(&plugin_id, &service_manifest_id)
            .unwrap();
        assert_eq!(stopped.state, "stopped");
        assert_eq!(stopped.registration_id.as_deref(), Some(service_registration.as_str()));
        assert_eq!(stopped.version.as_deref(), Some("1.0.0"));
        let status = env
            .app
            .get_plugin_capability_service_status(&plugin_id, &service_registration)
            .unwrap();
        assert_eq!(status["registrationId"], json!(service_registration));
        assert_eq!(status["state"], json!("stopped"));

        env.app
            .start_plugin_capability_service(&plugin_id, &service_registration)
            .unwrap();
        let process = wait_until("plugin capability service process launched", || {
            let processes = env.factory.processes.lock().unwrap();
            processes.last().cloned()
        });
        process.emit_ready("http://127.0.0.1:43222/");
        let ready = wait_until("service dependency ready", || {
            let view = env
                .app
                .get_plugin_capability_service_dependency(&plugin_id, &service_manifest_id)
                .ok()?;
            (view.state == "ready").then_some(view)
        });
        assert_eq!(
            ready.url.as_deref(),
            Some("http://127.0.0.1:43222/")
        );
        assert!(ready.session_id.is_some());

        env.app
            .restart_plugin_capability_service(&plugin_id, &service_registration)
            .unwrap();
        let next_process = wait_until("restarted capability service process launched", || {
            let processes = env.factory.processes.lock().unwrap();
            (processes.len() >= 2).then(|| processes.last().unwrap().clone())
        });
        next_process.emit_ready("http://127.0.0.1:43223/");
        let ready_again = wait_until("restarted service dependency ready", || {
            let view = env
                .app
                .get_plugin_capability_service_dependency(&plugin_id, &service_manifest_id)
                .ok()?;
            (view.url.as_deref() == Some("http://127.0.0.1:43223/")).then_some(view)
        });
        assert_eq!(ready_again.state, "ready");

        env.app
            .stop_plugin_capability_service(&plugin_id, &service_registration)
            .unwrap();
        wait_until("service dependency stopped", || {
            let view = env
                .app
                .get_plugin_capability_service_dependency(&plugin_id, &service_manifest_id)
                .ok()?;
            (view.state == "stopped").then_some(())
        });

        // Missing trigger/read ACL blocks control and hides the bound target.
        grant_plugin_target(&env, &plugin_id, &service_registration, false, false, false);
        let denied_start = env
            .app
            .start_plugin_capability_service(&plugin_id, &service_registration)
            .unwrap_err();
        assert_eq!(denied_start.code, IpcErrorCode::Forbidden);
        assert_eq!(denied_start.detail.as_deref(), Some("acl_denied"));
        let hidden = env
            .app
            .get_plugin_capability_service_dependency(&plugin_id, &service_manifest_id)
            .unwrap();
        assert_eq!(hidden.state, "unbound");
        assert!(hidden.registration_id.is_none());
    }
