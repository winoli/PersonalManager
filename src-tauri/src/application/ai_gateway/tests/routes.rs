//! Model route alias/target validation tests.

use super::*;

    // -- Model routes / policies -------------------------------------------

    #[test]
    fn model_routes_validate_alias_targets_and_preserve_fallback_order() {
        let transport = ScriptedTransport::new();
        let (gateway, _clock, _db) = setup(transport);
        let primary = add_provider(&gateway, "Primary", "https://primary.example.test/v1", None);
        let backup = add_provider(&gateway, "Backup", "https://backup.example.test/v1", None);

        let route = add_route(
            &gateway,
            "fast",
            vec![(&primary.id, "gpt-4o-mini"), (&backup.id, "qwen-fast")],
        );
        assert_eq!(route.alias, "fast");
        assert_eq!(route.targets.len(), 2);
        assert_eq!(route.targets[0].provider_id, primary.id);
        assert_eq!(route.targets[1].model, "qwen-fast");
        assert_eq!(
            gateway.resolve_model_route("fast").unwrap().targets,
            route.targets
        );

        let duplicate = gateway
            .create_ai_model_route(ModelRouteInput {
                alias: "fast".into(),
                enabled: true,
                targets: vec![ModelTarget {
                    provider_id: primary.id.clone(),
                    model: "other".into(),
                }],
            })
            .unwrap_err();
        assert_eq!(duplicate.code, AiGatewayErrorCode::Conflict);
        assert_eq!(duplicate.detail.as_deref(), Some("alias_exists"));

        for (alias, targets) in [
            ("Bad Alias", vec![ModelTarget { provider_id: primary.id.clone(), model: "m".into() }]),
            ("1bad", vec![ModelTarget { provider_id: primary.id.clone(), model: "m".into() }]),
            ("empty", Vec::new()),
            ("unknown", vec![ModelTarget { provider_id: "missing".into(), model: "m".into() }]),
            (
                "duplicate",
                vec![
                    ModelTarget { provider_id: primary.id.clone(), model: "m".into() },
                    ModelTarget { provider_id: primary.id.clone(), model: "m".into() },
                ],
            ),
            ("no-model", vec![ModelTarget { provider_id: primary.id.clone(), model: " ".into() }]),
        ] {
            let error = gateway
                .create_ai_model_route(ModelRouteInput {
                    alias: alias.into(),
                    enabled: true,
                    targets,
                })
                .unwrap_err();
            assert_eq!(error.code, AiGatewayErrorCode::Validation, "alias {alias}");
        }

        let updated = gateway
            .update_ai_model_route(
                &route.id,
                ModelRouteInput {
                    alias: "smart".into(),
                    enabled: false,
                    targets: vec![ModelTarget {
                        provider_id: backup.id.clone(),
                        model: "smart-model".into(),
                    }],
                },
            )
            .unwrap();
        assert_eq!(updated.alias, "smart");
        assert!(!updated.enabled);
        assert_eq!(updated.created_at, route.created_at);
        assert_eq!(
            gateway.resolve_model_route("smart").unwrap_err().code,
            AiGatewayErrorCode::NotFound
        );
        assert_eq!(
            gateway.resolve_model_route("fast").unwrap_err().code,
            AiGatewayErrorCode::NotFound
        );
        gateway.delete_ai_model_route(&route.id).unwrap();
        assert_eq!(
            gateway.get_ai_model_route(&route.id).unwrap_err().code,
            AiGatewayErrorCode::NotFound
        );
    }
