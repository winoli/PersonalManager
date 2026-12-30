//! Provider CRUD, credential protection and connectivity tests.

use super::*;

    // -- Providers / credentials -------------------------------------------

    #[test]
    fn provider_crud_protects_api_key_redacts_views_and_fails_closed() {
        let transport = ScriptedTransport::new();
        let (gateway, _clock, db) = setup(transport.clone());
        let secret = "sk-provider-super-secret-key";

        let created = add_provider(&gateway, "OpenAI", "https://api.example.test/v1/", Some(secret));
        assert_eq!(created.name, "OpenAI");
        assert_eq!(created.base_url, "https://api.example.test/v1");
        assert!(created.has_api_key);
        assert!(created.credentials_redacted);
        assert!(!serde_json::to_string(&created).unwrap().contains(secret));

        let raw = db
            .read_json(
                "SELECT hex(api_key_ciphertext) AS cipher FROM ai_providers WHERE id = ?1",
                &[&created.id],
            )
            .unwrap();
        let cipher_hex = raw[0]["cipher"].as_str().unwrap();
        let cipher = decode_hex(cipher_hex).unwrap();
        assert!(cipher.starts_with(b"PMDPAPI:"));
        assert!(!cipher
            .windows(secret.len())
            .any(|window| window == secret.as_bytes()));
        let stored = load_provider(&db, &created.id).unwrap().unwrap();
        assert_eq!(
            stored.decrypt_api_key(&XorProtector).unwrap().as_deref(),
            Some(secret)
        );
        let export = ConfigService::new(&db).export_config().unwrap().to_string();
        assert!(!export.contains(secret));
        assert!(!export.contains(cipher_hex));

        // Update without a key keeps the ciphertext; a new key replaces it;
        // clearApiKey removes it.
        let mut update = provider_input("OpenAI renamed", "https://api.example.test/v1");
        update.enabled = false;
        update.timeout_seconds = 30;
        let updated = gateway.update_ai_provider(&created.id, update.clone()).unwrap();
        assert_eq!(updated.name, "OpenAI renamed");
        assert!(updated.has_api_key);
        assert!(!updated.enabled);
        assert_eq!(updated.timeout_seconds, 30);
        assert_eq!(
            load_provider(&db, &created.id)
                .unwrap()
                .unwrap()
                .api_key_ciphertext,
            Some(cipher.clone())
        );

        let mut rotate = update.clone();
        rotate.api_key = Some("sk-rotated-secret".to_string());
        let rotated = gateway.update_ai_provider(&created.id, rotate).unwrap();
        assert!(rotated.has_api_key);
        let rotated_stored = load_provider(&db, &created.id).unwrap().unwrap();
        assert_ne!(rotated_stored.api_key_ciphertext, Some(cipher));
        assert_eq!(
            rotated_stored
                .decrypt_api_key(&XorProtector)
                .unwrap()
                .as_deref(),
            Some("sk-rotated-secret")
        );

        let mut clear = update.clone();
        clear.clear_api_key = true;
        let cleared = gateway.update_ai_provider(&created.id, clear).unwrap();
        assert!(!cleared.has_api_key);
        assert!(load_provider(&db, &created.id)
            .unwrap()
            .unwrap()
            .api_key_ciphertext
            .is_none());

        // Validation boundaries.
        for bad in [
            {
                let mut input = provider_input("", "https://api.example.test");
                input.name = "  ".into();
                input
            },
            provider_input("Bad URL", "ftp://api.example.test"),
            provider_input("Embedded secret", "https://user:pass@api.example.test/v1"),
            {
                let mut input = provider_input("Bad timeout", "https://api.example.test");
                input.timeout_seconds = 0;
                input
            },
            {
                let mut input = provider_input("Both", "https://api.example.test");
                input.api_key = Some("sk-both".into());
                input.clear_api_key = true;
                input
            },
        ] {
            assert_eq!(
                gateway.create_ai_provider(bad).unwrap_err().code,
                AiGatewayErrorCode::Validation
            );
        }
        let mut bad_model = provider_input("Models", "https://api.example.test");
        bad_model.models = vec!["  ".into()];
        assert_eq!(
            gateway.create_ai_provider(bad_model).unwrap_err().code,
            AiGatewayErrorCode::Validation
        );

        // DPAPI unavailable fails closed and never writes plaintext.
        let failing = AiGateway::with_options(
            db.clone(),
            Arc::new(TestClock::new()),
            transport.clone(),
            Arc::new(FailingProtector),
            AiGatewayOptions::default(),
        );
        let mut with_key = provider_input("No DPAPI", "https://api.example.test");
        with_key.api_key = Some("sk-must-not-store".into());
        let error = failing.create_ai_provider(with_key).unwrap_err();
        assert_eq!(error.code, AiGatewayErrorCode::CredentialUnavailable);
        assert_eq!(error.detail.as_deref(), Some("credential_unavailable"));
        let count = db
            .read_json("SELECT COUNT(*) AS n FROM ai_providers WHERE name = 'No DPAPI'", &[])
            .unwrap();
        assert_eq!(count[0]["n"], 0);
        let mut failing_update = update.clone();
        failing_update.api_key = Some("sk-cannot-protect".into());
        assert_eq!(
            failing
                .update_ai_provider(&created.id, failing_update)
                .unwrap_err()
                .code,
            AiGatewayErrorCode::CredentialUnavailable
        );
        // Previously cleared key stays cleared after failed update.
        assert!(load_provider(&db, &created.id)
            .unwrap()
            .unwrap()
            .api_key_ciphertext
            .is_none());

        // Referenced providers cannot be deleted; deleting the route frees it.
        let provider = add_provider(&gateway, "Used", "https://api.example.test/v1", None);
        let route = add_route(&gateway, "fast", vec![(&provider.id, "gpt-4o-mini")]);
        let conflict = gateway.delete_ai_provider(&provider.id).unwrap_err();
        assert_eq!(conflict.code, AiGatewayErrorCode::Conflict);
        assert_eq!(conflict.detail.as_deref(), Some("provider_in_use"));
        gateway.delete_ai_model_route(&route.id).unwrap();
        gateway.delete_ai_provider(&provider.id).unwrap();
        assert_eq!(
            gateway.get_ai_provider(&provider.id).unwrap_err().code,
            AiGatewayErrorCode::NotFound
        );
    }

    #[test]
    fn provider_connectivity_test_uses_injected_transport_and_sanitizes_key() {
        let transport = ScriptedTransport::new();
        let (gateway, _clock, _db) = setup(transport.clone());
        let key = "sk-connectivity-secret";
        let provider = add_provider(&gateway, "Local", "https://api.example.test/v1", Some(key));

        transport.push(Reply::Ok(
            200,
            json!({"object": "list", "data": [{"id": "gpt-4o-mini"}]}).to_string(),
        ));
        let result = gateway.test_ai_provider(&provider.id).unwrap();
        assert!(result.ok);
        assert_eq!(result.status_code, Some(200));
        assert!(result.error_summary.is_none());
        let calls = transport.calls();
        assert_eq!(calls[0].method, "GET");
        assert_eq!(calls[0].url, "https://api.example.test/v1/models");
        assert!(calls[0]
            .headers
            .iter()
            .any(|(name, value)| name == "Authorization" && value == &format!("Bearer {key}")));

        transport.push(Reply::Ok(500, "upstream failed".into()));
        let failed = gateway.test_ai_provider(&provider.id).unwrap();
        assert!(!failed.ok);
        assert_eq!(failed.status_code, Some(500));

        transport.push(Reply::Timeout);
        let timeout = gateway.test_ai_provider(&provider.id).unwrap();
        assert!(!timeout.ok);
        assert_eq!(timeout.status_code, None);
        let summary = timeout.error_summary.unwrap();
        assert!(summary.contains("timed out"));
        assert!(!summary.contains(key));

        assert_eq!(
            gateway.test_ai_provider("missing").unwrap_err().code,
            AiGatewayErrorCode::NotFound
        );
    }
