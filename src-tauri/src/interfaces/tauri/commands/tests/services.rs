use super::*;

    // -- Service vertical slice --------------------------------------------

    #[test]
    fn service_commands_cover_start_ready_restart_stop_and_detail() {
        let env = TestEnv::new("service");
        let pkg = TempPackage::service("lifecycle");
        let registration_id = env.register_service(
            &pkg,
            ServicePolicy {
                auto_start: false,
                ..ServicePolicy::default()
            },
        );

        let detail = env.app.get_service_detail(&registration_id).unwrap();
        assert_eq!(detail.registration_id, registration_id);
        assert_eq!(detail.summary_kind, SummaryKind::Idle);
        assert_eq!(detail.state, ServiceState::Stopped);
        assert!(!action(&detail.allowed_actions, "stop").allowed);
        assert!(action(&detail.allowed_actions, "start").allowed);
        assert!(action(&detail.allowed_actions, "restart").allowed);

        let started = env.app.start_service(&registration_id).unwrap();
        assert_eq!(started.registration_id, registration_id);
        assert!(started.revision >= detail.revision);

        let process = wait_until("service process launched", || {
            let process = env.factory.latest();
            let running = {
                let state = process.state.lock().unwrap();
                !state.exited
            };
            running.then_some(process)
        });
        process.emit_ready("http://127.0.0.1:43123/");

        let ready = wait_until("service ready detail", || {
            let detail = env.app.get_service_detail(&registration_id).ok()?;
            (detail.state == ServiceState::Ready).then_some(detail)
        });
        assert_eq!(ready.summary_kind, SummaryKind::Running);
        assert_eq!(
            ready.ready_url.as_deref(),
            Some("http://127.0.0.1:43123/")
        );
        assert_eq!(ready.ready_links.len(), 1);
        assert_eq!(ready.ready_links[0].url, "http://127.0.0.1:43123/");
        assert!(action(&ready.allowed_actions, "stop").allowed);
        assert!(!action(&ready.allowed_actions, "start").allowed);
        assert!(action(&ready.allowed_actions, "restart").allowed);
        let ready_session_id = ready.current_session.as_ref().unwrap().session_id.clone();

        // Restart yields a new session that becomes ready again.
        let restarted = env.app.restart_service(&registration_id).unwrap();
        assert_eq!(restarted.registration_id, registration_id);
        let next_process = wait_until("restart launched new process", || {
            let processes = env.factory.processes.lock().unwrap();
            if processes.len() >= 2 {
                Some(processes.last().unwrap().clone())
            } else {
                None
            }
        });
        next_process.emit_ready("http://127.0.0.1:43124/");

        let ready_again = wait_until("restarted service ready", || {
            let detail = env.app.get_service_detail(&registration_id).ok()?;
            let new_session = detail
                .current_session
                .as_ref()
                .is_some_and(|session| session.session_id != ready_session_id);
            (detail.state == ServiceState::Ready && new_session).then_some(detail)
        });
        assert_eq!(
            ready_again.ready_url.as_deref(),
            Some("http://127.0.0.1:43124/")
        );
        assert!(env.app.get_shell_navigation().unwrap().items[0].summary_kind
            == SummaryKind::Running);

        // Stop and wait until settled.
        let stopped = env.app.stop_service(&registration_id).unwrap();
        assert_eq!(stopped.registration_id, registration_id);
        assert!(matches!(
            stopped.state,
            ServiceState::Stopping | ServiceState::Stopped
        ));

        let stopped_detail = wait_until("service stopped detail", || {
            let detail = env.app.get_service_detail(&registration_id).ok()?;
            (detail.state == ServiceState::Stopped).then_some(detail)
        });
        assert_eq!(stopped_detail.summary_kind, SummaryKind::Idle);
        assert!(stopped_detail.ready_url.is_none());
        assert!(action(&stopped_detail.allowed_actions, "start").allowed);
        assert!(!action(&stopped_detail.allowed_actions, "stop").allowed);

        // Records service activity with a navigable route and unread state.
        let activity = env
            .app
            .get_activity_page(ActivityQuery::default())
            .unwrap();
        assert!(!activity.items.is_empty());
        assert!(activity.items.iter().any(|item| {
            item.category == crate::application::read_models::ActivityCategory::Service
                && item.registration_id.as_deref() == Some(registration_id.as_str())
                && item.navigate_to.as_deref()
                    == Some(format!("/services/{registration_id}").as_str())
        }));
        assert!(activity.items.iter().filter(|item| {
            item.category == crate::application::read_models::ActivityCategory::Service
        }).all(|item| item.registration_id.as_deref() == Some(registration_id.as_str())));

        // Errors map cleanly.
        let missing = env.app.start_service("missing-service").unwrap_err();
        assert_eq!(missing.code, IpcErrorCode::NotFound);
    }
