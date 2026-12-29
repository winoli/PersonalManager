use super::*;

    #[test]
    fn archived_registration_detail_returns_snapshot_and_rejects_live_registrations() {
        let env = TestEnv::new("archived-detail");
        let pkg = TempPackage::task("archived-detail");
        let (registration_id, _) = env.register_task(&pkg, OverlapPolicy::Skip);

        let live = env
            .app
            .get_archived_registration_detail(&registration_id, None, None)
            .unwrap_err();
        assert_eq!(live.code, IpcErrorCode::NotFound);
        assert_eq!(live.detail.as_deref(), Some("not_found"));

        env.app
            .archive_registration(&registration_id, false)
            .unwrap();
        let detail = env
            .app
            .get_archived_registration_detail(&registration_id, None, None)
            .unwrap();
        assert_eq!(detail.registration_id, registration_id);
        assert_eq!(detail.name, "Commands Task");
        assert_eq!(detail.kind, "task");
        assert_eq!(detail.manifest_id, "pm.test.commands.archived-detail");
        assert_eq!(detail.version.as_deref(), Some("1.0.0"));
        assert!(!detail.removed_at.is_empty());
        assert!(detail
            .activities
            .iter()
            .any(|item| item.kind == "registration_archived"));
        assert!(detail
            .activities
            .iter()
            .all(|item| item.registration_id.as_deref() == Some(registration_id.as_str())
                || item.entity_id == registration_id));

        let missing = env
            .app
            .get_archived_registration_detail("missing-id", None, None)
            .unwrap_err();
        assert_eq!(missing.code, IpcErrorCode::NotFound);
    }

    // -- History & managed logs ---------------------------------------------

    #[test]
    fn history_and_run_log_commands_cover_history_details_logs_and_errors() {
        let env = TestEnv::new("history");
        let pkg = TempPackage::task("history");
        let (registration_id, _) = env.register_task(&pkg, OverlapPolicy::Skip);

        let receipt = env
            .app
            .run_task(&registration_id, Some(json!({})), Some("history-key".to_string()))
            .unwrap();
        assert_eq!(receipt.outcome, RequestOutcome::Started);
        let execution_id = receipt.execution_id.clone().expect("execution id");
        wait_until("execution succeeds", || {
            let detail = env.app.get_execution_detail(&execution_id).ok()?;
            (detail.execution.status == ExecutionState::Succeeded).then_some(())
        });

        let page = env
            .app
            .get_task_request_history(&registration_id, RequestHistoryQuery::default())
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert!(page.next_cursor.is_none());
        let item = page.items[0].clone();
        assert_eq!(item.request_id, receipt.request_id);
        assert_eq!(item.registration_id, registration_id);
        assert_eq!(item.outcome, RequestOutcome::Started);
        assert_eq!(item.status, RequestStatus::Started);
        assert_eq!(item.principal_type, "user");
        assert!(!item.principal_id.is_empty());
        let execution = item.execution.as_ref().expect("execution summary");
        assert_eq!(execution.execution_id, execution_id);
        assert_eq!(execution.state, ExecutionState::Succeeded);
        assert_eq!(execution.attempts.len(), 1);
        let attempt = execution.attempts[0].clone();
        assert_eq!(attempt.attempt_no, 1);
        assert!(!attempt.log_available, "scripted executor writes no log file");

        let detail = env.app.get_request_detail(&receipt.request_id).unwrap();
        assert_eq!(detail, item);

        let executions = env
            .app
            .get_execution_history(&registration_id, ExecutionHistoryQuery::default())
            .unwrap();
        assert_eq!(executions.items.len(), 1);
        assert_eq!(executions.items[0].execution_id, execution_id);
        assert_eq!(executions.items[0].run_id.as_deref(), Some(attempt.run_id.as_str()));
        assert_eq!(executions.items[0].task_name, "Commands Task");

        // Missing log: summary is preserved and the page is empty.
        env.lifecycle
            .database()
            .with_write_txn(|tx| {
                tx.execute(
                    "UPDATE attempts SET summary = ?2 WHERE id = ?1",
                    params![attempt.run_id, "saved summary"],
                )?;
                Ok(())
            })
            .unwrap();
        let missing = env
            .app
            .get_run_log_page(&attempt.run_id, LogPageQuery::default())
            .unwrap();
        assert!(missing.entries.is_empty());
        assert!(!missing.log_available);
        assert!(missing.eof);
        assert_eq!(missing.byte_cursor, 0);
        assert_eq!(missing.next_cursor, None);
        assert_eq!(missing.total_bytes, 0);
        assert!(!missing.truncated);
        assert_eq!(missing.logging_state, LoggingState::Ok);
        assert_eq!(missing.degraded_reason, None);
        assert_eq!(missing.byte_limit, DEFAULT_RUN_LOG_MAX_BYTES);
        assert_eq!(missing.summary.as_deref(), Some("saved summary"));

        let missing_tail = env
            .app
            .tail_run_log(&attempt.run_id, LogTailQuery::default())
            .unwrap();
        assert_eq!(missing_tail.direction, LogPageDirection::Forward);
        assert_eq!(missing_tail.next_cursor, Some(0));
        assert!(missing_tail.eof);
        assert!(!missing_tail.log_available);

        // Managed log written under the bound run directory is paged by offset.
        let log_dir = env
            ._root
            .data_dir()
            .join("logs")
            .join("tasks")
            .join(&execution_id)
            .join(&attempt.run_id);
        fs::create_dir_all(&log_dir).unwrap();
        let log_path = log_dir.join("run.log");
        fs::write(&log_path, b"[stdout] first\n[stderr] oops\n[stdout] last\n").unwrap();

        let latest = env
            .app
            .get_run_log_page(
                &attempt.run_id,
                LogPageQuery {
                    limit: Some(2),
                    ..LogPageQuery::default()
                },
            )
            .unwrap();
        assert_eq!(latest.direction, LogPageDirection::Backward);
        assert!(latest.log_available);
        assert_eq!(latest.byte_limit, DEFAULT_RUN_LOG_MAX_BYTES);
        assert_eq!(latest.total_bytes, 43);
        assert!(!latest.eof);
        assert_eq!(latest.entries.len(), 2);
        assert_eq!(latest.entries[0].offset, 15);
        assert_eq!(latest.entries[0].stream, LogStream::Stderr);
        assert_eq!(latest.entries[0].text, "oops");
        assert_eq!(latest.entries[1].offset, 29);
        assert_eq!(latest.entries[1].stream, LogStream::Stdout);
        assert_eq!(latest.entries[1].text, "last");
        assert_eq!(latest.byte_cursor, 15);
        assert_eq!(latest.next_cursor, Some(15));
        assert_eq!(latest.summary.as_deref(), Some("saved summary"));

        let older = env
            .app
            .get_run_log_page(
                &attempt.run_id,
                LogPageQuery {
                    before_offset: latest.next_cursor,
                    limit: Some(2),
                    ..LogPageQuery::default()
                },
            )
            .unwrap();
        assert_eq!(older.entries.len(), 1);
        assert_eq!(older.entries[0].offset, 0);
        assert_eq!(older.entries[0].text, "first");
        assert_eq!(older.byte_cursor, 0);
        assert_eq!(older.next_cursor, None);
        assert!(older.eof);

        let tail = env
            .app
            .tail_run_log(
                &attempt.run_id,
                LogTailQuery {
                    stream: Some(LogStream::Stdout),
                    after_offset: Some(0),
                    limit: Some(2),
                },
            )
            .unwrap();
        assert_eq!(tail.direction, LogPageDirection::Forward);
        assert_eq!(tail.entries.len(), 2);
        assert_eq!(tail.entries[0].text, "first");
        assert_eq!(tail.entries[1].text, "last");
        assert!(tail.entries.iter().all(|entry| entry.stream == LogStream::Stdout));
        assert_eq!(tail.byte_cursor, 43);
        assert_eq!(tail.next_cursor, Some(43));
        assert!(tail.eof);

        // History reflects the now-available managed log.
        let refreshed = env
            .app
            .get_task_request_history(&registration_id, RequestHistoryQuery::default())
            .unwrap();
        assert!(refreshed.items[0]
            .execution
            .as_ref()
            .unwrap()
            .attempts[0]
            .log_available);

        // Cursor past the end is a Validation error.
        let beyond = env
            .app
            .get_run_log_page(
                &attempt.run_id,
                LogPageQuery {
                    before_offset: Some(999),
                    ..LogPageQuery::default()
                },
            )
            .unwrap_err();
        assert_eq!(beyond.code, IpcErrorCode::Validation);

        // Tampering the stored path is rejected as Forbidden.
        let original_path = log_path.to_string_lossy().into_owned();
        env.lifecycle
            .database()
            .with_write_txn(|tx| {
                tx.execute(
                    "UPDATE attempts SET log_path = ?2 WHERE id = ?1",
                    params![attempt.run_id, "C:\\outside\\run.log"],
                )?;
                Ok(())
            })
            .unwrap();
        let tampered = env
            .app
            .get_run_log_page(&attempt.run_id, LogPageQuery::default())
            .unwrap_err();
        assert_eq!(tampered.code, IpcErrorCode::Forbidden);
        assert_eq!(tampered.detail.as_deref(), Some("log_path_mismatch"));
        env.lifecycle
            .database()
            .with_write_txn(|tx| {
                tx.execute(
                    "UPDATE attempts SET log_path = ?2 WHERE id = ?1",
                    params![attempt.run_id, original_path],
                )?;
                Ok(())
            })
            .unwrap();

        // Missing records map to NotFound.
        let missing_run = env
            .app
            .get_run_log_page("missing-run", LogPageQuery::default())
            .unwrap_err();
        assert_eq!(missing_run.code, IpcErrorCode::NotFound);
        let missing_request = env.app.get_request_detail("missing-request").unwrap_err();
        assert_eq!(missing_request.code, IpcErrorCode::NotFound);
        let missing_registration = env
            .app
            .get_task_request_history("missing-registration", RequestHistoryQuery::default())
            .unwrap_err();
        assert_eq!(missing_registration.code, IpcErrorCode::NotFound);
    }

    #[test]
    fn history_and_service_log_commands_cover_sessions_details_and_logs() {
        let env = TestEnv::new("service-history");
        let pkg = TempPackage::service("history");
        let registration_id = env.register_service(
            &pkg,
            ServicePolicy {
                auto_start: false,
                ..ServicePolicy::default()
            },
        );

        env.app.start_service(&registration_id).unwrap();
        let process = wait_until("service process launched", || {
            let process = env.factory.latest();
            let running = {
                let state = process.state.lock().unwrap();
                !state.exited
            };
            running.then_some(process)
        });
        process.emit_ready("http://127.0.0.1:43125/");
        let ready = wait_until("service ready detail", || {
            let detail = env.app.get_service_detail(&registration_id).ok()?;
            (detail.state == ServiceState::Ready).then_some(detail)
        });
        let session_id = ready.current_session.as_ref().unwrap().session_id.clone();

        let page = env
            .app
            .get_service_session_history(&registration_id, ServiceSessionHistoryQuery::default())
            .unwrap();
        assert_eq!(page.items.len(), 1);
        assert!(page.next_cursor.is_none());
        let session = page.items[0].clone();
        assert_eq!(session.session_id, session_id);
        assert_eq!(session.registration_id, registration_id);
        assert_eq!(session.state, ServiceState::Ready);
        assert_eq!(session.ready_url.as_deref(), Some("http://127.0.0.1:43125/"));
        assert_eq!(session.ready_message.as_deref(), Some("ready"));
        assert_eq!(session.ready_links.len(), 1);
        assert_eq!(session.ready_links[0].url, "http://127.0.0.1:43125/");
        assert!(!session.log_available);

        let detail = env.app.get_service_session_detail(&session_id).unwrap();
        assert_eq!(detail.session, session);
        assert!(detail.revision >= page.revision);

        // Missing service log keeps the page empty and reports unavailability.
        let missing = env
            .app
            .get_service_log_page(&session_id, LogPageQuery::default())
            .unwrap();
        assert!(missing.entries.is_empty());
        assert!(!missing.log_available);
        assert!(missing.eof);
        assert_eq!(missing.next_cursor, None);
        assert_eq!(missing.summary, session.summary);

        let log_dir = env
            ._root
            .data_dir()
            .join("logs")
            .join("services")
            .join(&session_id);
        fs::create_dir_all(&log_dir).unwrap();
        fs::write(
            log_dir.join("run.log"),
            b"[stderr] ready\n[stderr] listening\n",
        )
        .unwrap();

        let tail = env
            .app
            .tail_service_log(
                &session_id,
                LogTailQuery {
                    stream: Some(LogStream::Stderr),
                    after_offset: Some(0),
                    limit: Some(1),
                },
            )
            .unwrap();
        assert!(tail.log_available);
        assert_eq!(tail.direction, LogPageDirection::Forward);
        assert_eq!(tail.entries.len(), 1);
        assert_eq!(tail.entries[0].text, "ready");
        assert_eq!(tail.entries[0].stream, LogStream::Stderr);
        assert!(!tail.eof);
        assert_eq!(tail.next_cursor, Some(tail.entries[0].offset + 15));

        let latest = env
            .app
            .get_service_log_page(
                &session_id,
                LogPageQuery {
                    limit: Some(1),
                    ..LogPageQuery::default()
                },
            )
            .unwrap();
        assert_eq!(latest.entries.len(), 1);
        assert_eq!(latest.entries[0].text, "listening");
        assert!(!latest.eof);

        let refreshed = env
            .app
            .get_service_session_history(&registration_id, ServiceSessionHistoryQuery::default())
            .unwrap();
        assert!(refreshed.items[0].log_available);

        env.app.stop_service(&registration_id).unwrap();
        wait_until("service stopped detail", || {
            let detail = env.app.get_service_detail(&registration_id).ok()?;
            (detail.state == ServiceState::Stopped).then_some(())
        });

        // Kind mismatch and missing records map to NotFound.
        let task_pkg = TempPackage::task("history-mismatch");
        let (task_registration_id, _) = env.register_task(&task_pkg, OverlapPolicy::Skip);
        let mismatch = env
            .app
            .get_service_session_history(
                &task_registration_id,
                ServiceSessionHistoryQuery::default(),
            )
            .unwrap_err();
        assert_eq!(mismatch.code, IpcErrorCode::NotFound);
        let mismatch = env
            .app
            .get_task_request_history(
                &registration_id,
                RequestHistoryQuery::default(),
            )
            .unwrap_err();
        assert_eq!(mismatch.code, IpcErrorCode::NotFound);
        let missing_session = env.app.get_service_session_detail("missing-session").unwrap_err();
        assert_eq!(missing_session.code, IpcErrorCode::NotFound);
        let missing_log = env
            .app
            .get_service_log_page("missing-session", LogPageQuery::default())
            .unwrap_err();
        assert_eq!(missing_log.code, IpcErrorCode::NotFound);
        let missing_tail = env
            .app
            .tail_service_log("missing-session", LogTailQuery::default())
            .unwrap_err();
        assert_eq!(missing_tail.code, IpcErrorCode::NotFound);
    }
