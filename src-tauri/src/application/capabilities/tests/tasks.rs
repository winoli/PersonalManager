use crate::application::ai_gateway::GatewayEntryType;
use crate::application::capabilities::test_support::{Harness, T0};
use crate::application::capabilities::CapabilityErrorCode;
use rusqlite::params;
use serde_json::json;

    #[test]
    fn execution_result_and_artifacts_are_terminal_last_attempt_bounded_and_cursor_bound() {
        let h = Harness::new("cap-results");
        let caller = h
            .capabilities
            .authenticate(&h.caller_token, GatewayEntryType::HttpApi)
            .unwrap();
        h.grant(&h.caller_id, &h.task_registration, true, true, false);
        let receipt = h
            .capabilities
            .run_task(&caller, &h.task_registration, None, None)
            .unwrap();
        let execution_id = h.wait_execution_terminal(&receipt.request_id);
        let snapshot = h.tasks.get_execution(&execution_id).unwrap().unwrap();
        let run_id = snapshot.run_id.clone().unwrap();
        h.db.with_write_txn(|tx| {
            for index in 0..55i64 {
                tx.execute(
                    "INSERT INTO structured_events
                         (execution_id, event_type, payload_json, seq, created_at)
                     VALUES (?1, 'result', ?2, ?3, ?4)",
                    params![
                        execution_id,
                        json!({
                            "title": format!("result-{index}"),
                            "items": [{"label": "count", "value": index}]
                        })
                        .to_string(),
                        index + 1,
                        T0
                    ],
                )?;
            }
            tx.execute(
                "INSERT INTO structured_events
                     (execution_id, event_type, payload_json, seq, created_at)
                 VALUES (?1, 'link', ?2, 56, ?3)",
                params![
                    execution_id,
                    json!({"label": "Report", "url": "https://example.test/report"}).to_string(),
                    T0
                ],
            )?;
            tx.execute(
                "INSERT INTO artifacts
                     (id, execution_id, run_id, kind, path, label, description,
                      available, truncated, created_at)
                 VALUES ('art-1', ?1, ?2, 'file', 'C:\\secret\\report.txt', 'Report',
                         'desc', 1, 0, ?3)",
                params![execution_id, run_id, T0],
            )?;
            Ok(())
        })
        .unwrap();

        let first = h
            .capabilities
            .get_execution_result(&caller, &execution_id, None)
            .unwrap();
        assert_eq!(first["executionId"], execution_id);
        assert_eq!(first["items"].as_array().unwrap().len(), 50);
        assert!(first["nextCursor"].as_str().is_some());
        assert_eq!(first["truncated"], false);
        let result_item = &first["items"][0];
        assert_eq!(result_item["type"], "result");
        assert_eq!(result_item["items"][0]["label"], "count");
        let cursor = first["nextCursor"].as_str().unwrap().to_string();
        let second = h
            .capabilities
            .get_execution_result(&caller, &execution_id, Some(&cursor))
            .unwrap();
        assert_eq!(second["items"].as_array().unwrap().len(), 6);
        assert!(second["nextCursor"].is_null());
        assert_eq!(second["items"][5]["type"], "link");
        assert_eq!(second["items"][5]["url"], "https://example.test/report");

        // Cursor is opaque and bound to caller + execution + surface.
        let second_caller = h
            .capabilities
            .authenticate(&h.second_caller_token, GatewayEntryType::HttpApi)
            .unwrap();
        h.grant(&h.second_caller_id, &h.task_registration, true, false, false);
        assert_eq!(
            h.capabilities
                .get_execution_result(&second_caller, &execution_id, Some(&cursor))
                .unwrap_err()
                .code,
            CapabilityErrorCode::InvalidArgument
        );
        assert_eq!(
            h.capabilities
                .get_execution_result(&caller, &execution_id, Some("not-a-cursor"))
                .unwrap_err()
                .code,
            CapabilityErrorCode::InvalidArgument
        );
        assert_eq!(
            h.capabilities
                .get_execution_result_scoped(
                    &caller,
                    Some(&h.other_task_registration),
                    &execution_id,
                    None
                )
                .unwrap_err()
                .code,
            CapabilityErrorCode::NotFound
        );

        let artifacts = h
            .capabilities
            .get_artifacts(&caller, &execution_id, None)
            .unwrap();
        let items = artifacts["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["artifactId"], "art-1");
        assert_eq!(items[0]["kind"], "file");
        assert_eq!(items[0]["label"], "Report");
        assert_eq!(items[0]["available"], true);
        assert!(items[0].get("path").is_none());
        assert!(!artifacts.to_string().contains("secret"));
    }
