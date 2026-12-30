    use super::*;
    use crate::application::config_service::ConfigService;
    use crate::infrastructure::channels::HttpResponse;
    use crate::platform::windows::credentials::CredentialError;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use super::audit::{insert_audit, AuditInsert};
    use super::providers::load_provider;
    use super::proxy::ACTION_CHAT_COMPLETIONS;

    const T0: &str = "2026-01-01T00:00:00.000Z";

    struct TestClock {
        now: Mutex<DateTime<Utc>>,
    }

    impl TestClock {
        fn new() -> Self {
            Self {
                now: Mutex::new(T0.parse().unwrap()),
            }
        }

        #[allow(dead_code)] // 测试支撑：当前未被断言使用，保留以便后续测试复用
        fn set(&self, now: DateTime<Utc>) {
            *self.now.lock().unwrap() = now;
        }

        fn advance(&self, duration: ChronoDuration) {
            *self.now.lock().unwrap() += duration;
        }
    }

    impl Clock for TestClock {
        fn now(&self) -> DateTime<Utc> {
            *self.now.lock().unwrap()
        }
    }

    struct XorProtector;

    impl SecretProtector for XorProtector {
        fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            let mut out = b"PMDPAPI:".to_vec();
            out.extend(plaintext.iter().map(|byte| byte ^ 0x5A));
            Ok(out)
        }

        fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            if !ciphertext.starts_with(b"PMDPAPI:") {
                return Err(CredentialError::Unprotect("bad envelope".into()));
            }
            Ok(ciphertext[8..].iter().map(|byte| byte ^ 0x5A).collect())
        }
    }

    struct FailingProtector;

    impl SecretProtector for FailingProtector {
        fn protect(&self, _plaintext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            Err(CredentialError::Protect("dpapi unavailable".into()))
        }

        fn unprotect(&self, _ciphertext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            Err(CredentialError::Unprotect("dpapi unavailable".into()))
        }
    }

    #[derive(Clone)]
    enum Reply {
        Ok(u16, String),
        Timeout,
    }

    struct ScriptedTransport {
        replies: Mutex<VecDeque<Reply>>,
        calls: Mutex<Vec<HttpRequest>>,
        count: AtomicUsize,
    }

    impl ScriptedTransport {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                replies: Mutex::new(VecDeque::new()),
                calls: Mutex::new(Vec::new()),
                count: AtomicUsize::new(0),
            })
        }

        fn push(&self, reply: Reply) {
            self.replies.lock().unwrap().push_back(reply);
        }

        fn calls(&self) -> Vec<HttpRequest> {
            self.calls.lock().unwrap().clone()
        }

        fn call_count(&self) -> usize {
            self.count.load(Ordering::SeqCst)
        }
    }

    impl HttpTransport for ScriptedTransport {
        fn send(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
            self.count.fetch_add(1, Ordering::SeqCst);
            self.calls.lock().unwrap().push(request.clone());
            let reply = self.replies.lock().unwrap().pop_front();
            match reply.unwrap_or_else(|| Reply::Ok(200, "{}".to_string())) {
                Reply::Ok(status, body) => Ok(HttpResponse { status, body }),
                Reply::Timeout => Err(TransportError::Timeout),
            }
        }
    }

    fn setup_with(
        transport: Arc<ScriptedTransport>,
        protector: Arc<dyn SecretProtector>,
        options: AiGatewayOptions,
    ) -> (AiGateway, Arc<TestClock>, Arc<Database>) {
        let db = Arc::new(Database::open_in_memory().unwrap());
        let clock = Arc::new(TestClock::new());
        let transport: Arc<dyn HttpTransport> = transport;
        let gateway = AiGateway::with_options(
            db.clone(),
            clock.clone(),
            transport,
            protector,
            options,
        );
        (gateway, clock, db)
    }

    fn setup(transport: Arc<ScriptedTransport>) -> (AiGateway, Arc<TestClock>, Arc<Database>) {
        setup_with(transport, Arc::new(XorProtector), AiGatewayOptions::default())
    }

    fn insert_registration(db: &Database, id: &str, kind: &str) {
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO registered_scripts
                     (id, path, manifest_id, name, kind, trusted, available,
                      created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?1, ?4, 1, 1, ?5, ?5)",
                params![
                    id,
                    format!("C:\\pm-test\\{id}"),
                    format!("home.test.{id}"),
                    kind,
                    T0
                ],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn provider_input(name: &str, url: &str) -> AiProviderInput {
        AiProviderInput::new(name, url)
    }

    fn add_provider(gateway: &AiGateway, name: &str, url: &str, key: Option<&str>) -> AiProviderView {
        let mut input = provider_input(name, url);
        input.api_key = key.map(str::to_string);
        gateway.create_ai_provider(input).unwrap()
    }

    fn add_route(gateway: &AiGateway, alias: &str, targets: Vec<(&str, &str)>) -> ModelRouteView {
        let targets = targets
            .into_iter()
            .map(|(provider_id, model)| ModelTarget {
                provider_id: provider_id.to_string(),
                model: model.to_string(),
            })
            .collect();
        gateway
            .create_ai_model_route(ModelRouteInput {
                alias: alias.to_string(),
                enabled: true,
                targets,
            })
            .unwrap()
    }

    fn enable_policy(
        gateway: &AiGateway,
        registration_id: &str,
        allowed_models: Vec<&str>,
        max_tokens_per_request: u32,
    ) -> ScriptAiPolicy {
        let mut policy = ScriptAiPolicy::disabled(registration_id);
        policy.enabled = true;
        policy.default_model = allowed_models.first().map(|value| (*value).to_string());
        policy.allowed_models = allowed_models.into_iter().map(str::to_string).collect();
        policy.max_tokens_per_request = max_tokens_per_request;
        gateway.save_script_ai_policy(policy).unwrap()
    }

    fn chat_request(model: &str, prompt: &str, max_tokens: Option<u64>, stream: bool) -> Value {
        let mut object = Map::new();
        object.insert("model".to_string(), json!(model));
        object.insert(
            "messages".to_string(),
            json!([
                {"role": "system", "content": "You are a concise assistant."},
                {"role": "user", "content": prompt},
            ]),
        );
        object.insert("stream".to_string(), json!(stream));
        if let Some(max_tokens) = max_tokens {
            object.insert("max_tokens".to_string(), json!(max_tokens));
        }
        Value::Object(object)
    }

    fn ok_json(model: &str, prompt_tokens: u64, completion_tokens: u64, content: &str) -> Reply {
        Reply::Ok(
            200,
            json!({
                "id": "chatcmpl-test",
                "object": "chat.completion",
                "model": model,
                "choices": [{"index": 0, "message": {"role": "assistant", "content": content}}],
                "usage": {
                    "prompt_tokens": prompt_tokens,
                    "completion_tokens": completion_tokens,
                    "total_tokens": prompt_tokens + completion_tokens,
                }
            })
            .to_string(),
        )
    }

    fn sse_with_usage(content: &str, prompt_tokens: u64, completion_tokens: u64) -> Reply {
        Reply::Ok(
            200,
            format!(
                "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                json!({"choices":[{"delta":{"content":content}}]}),
                json!({"choices":[],"usage":{"prompt_tokens":prompt_tokens,"completion_tokens":completion_tokens,"total_tokens":prompt_tokens+completion_tokens}})
            ),
        )
    }

    fn all_ledger_text(db: &Database) -> String {
        let rows = db
            .read_json(
                "SELECT id, created_at, principal_type, principal_id, entry_type, action,
                        target_model, target_registration_id, upstream_provider,
                        upstream_model, duration_ms, input_tokens, output_tokens,
                        status_code, error_code
                 FROM gateway_audit_ledger ORDER BY id",
                &[],
            )
            .unwrap();
        Value::Array(rows.into_iter().map(Value::Object).collect()).to_string()
    }

mod callers;
mod policy;
mod providers;
mod proxy;
mod quota;
mod routes;
mod tokens;
