use crate::application::ai_gateway::GatewayEntryType;
use crate::application::capabilities::{
    CapabilitiesService, CapabilityCaller, CapabilityError, GatewayTaskAuthorizer,
};
use crate::application::request_repository::{
    Principal, PrincipalType as RequestPrincipalType, TriggerType,
};
use crate::application::task_service::{Clock, TaskService};
use crate::domain::types::ExecutionState;
use std::time::Instant;

use crate::application::request_watch::{WatchCallback, WatchFrame};
use crate::application::ai_gateway::{
    AiGateway, AiGatewayOptions, ExternalCallerInput, GatewaySettings, ModelRouteInput,
    ModelTarget,
};
use crate::application::registration_service::{
    RegisterRequest, RegistrationService, ServicePolicy, TaskPolicy,
};
use crate::application::service_service::{ServiceComponents, ServiceService};
use crate::application::task_service::{
    AllowAllAuthorizer, AttemptJob, ExecutorError, ExecutorOutcome, RunControl, ScriptExecutor,
    SubmitRequest, TaskComponents,
};
use crate::domain::types::OverlapPolicy;
use crate::infrastructure::channels::{
    HttpRequest, HttpResponse, HttpTransport, TransportError,
};
use crate::platform::windows::credentials::{
    CredentialError, RequestKeyStore, SecretProtector,
};
use crate::runtime::process_supervisor::{CancelReason, StopMode};
use crate::runtime::service_supervisor::{
    ServiceClock, ServiceLaunchSpec, ServiceProcessFactory, ServiceProcessHandle,
    ServiceProcessObserver, ServiceProcessOutcome,
};
use crate::infrastructure::db::Database;
use chrono::{DateTime, Duration, Utc};
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;
use uuid::Uuid;

pub(crate) const T0: &str = "2026-01-01T00:00:00.000Z";

pub(crate) struct TempRoot {
    pub path: PathBuf,
}

impl TempRoot {
    pub fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("pm-cap-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub(crate) struct TestClock {
    now: Mutex<DateTime<Utc>>,
}

impl TestClock {
    pub fn new() -> Self {
        Self {
            now: Mutex::new(T0.parse().unwrap()),
        }
    }

    #[allow(dead_code)] // 测试支撑：预留的环境注入方法，当前用例未调用
    pub fn set(&self, now: DateTime<Utc>) {
        *self.now.lock().unwrap() = now;
    }

    pub fn advance(&self, duration: Duration) {
        *self.now.lock().unwrap() += duration;
    }
}

impl Clock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        *self.now.lock().unwrap()
    }
}

impl ServiceClock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        *self.now.lock().unwrap()
    }
}

pub(crate) struct XorProtector;

impl SecretProtector for XorProtector {
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, CredentialError> {
        let mut out = b"PMENC:".to_vec();
        out.extend(plaintext.iter().map(|byte| byte ^ 0x5A));
        Ok(out)
    }

    fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, CredentialError> {
        if !ciphertext.starts_with(b"PMENC:") {
            return Err(CredentialError::Unprotect("bad envelope".into()));
        }
        Ok(ciphertext[6..].iter().map(|byte| byte ^ 0x5A).collect())
    }
}

#[derive(Clone)]
pub(crate) enum Reply {
    Ok(u16, String),
    #[allow(dead_code)] // 测试支撑：超时分支变体保留用于覆盖超时场景
    Timeout,
}

pub(crate) struct ScriptedTransport {
    replies: Mutex<VecDeque<Reply>>,
    calls: Mutex<Vec<HttpRequest>>,
}

impl ScriptedTransport {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(VecDeque::new()),
            calls: Mutex::new(Vec::new()),
        })
    }

    pub fn push(&self, reply: Reply) {
        self.replies.lock().unwrap().push_back(reply);
    }

    pub fn calls(&self) -> Vec<HttpRequest> {
        self.calls.lock().unwrap().clone()
    }
}

impl HttpTransport for ScriptedTransport {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
        self.calls.lock().unwrap().push(request.clone());
        let reply = self.replies.lock().unwrap().pop_front();
        match reply.unwrap_or_else(|| Reply::Ok(200, "{}".to_string())) {
            Reply::Ok(status, body) => Ok(HttpResponse { status, body }),
            Reply::Timeout => Err(TransportError::Timeout),
        }
    }
}

pub(crate) struct ImmediateExecutor {
    pub calls: Mutex<Vec<AttemptJob>>,
    pub environments: Mutex<Vec<HashMap<String, String>>>,
    hold_started: Mutex<Option<mpsc::Sender<()>>>,
    hold_release: Mutex<Option<mpsc::Receiver<()>>>,
}

impl ImmediateExecutor {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            environments: Mutex::new(Vec::new()),
            hold_started: Mutex::new(None),
            hold_release: Mutex::new(None),
        })
    }

    #[allow(dead_code)] // 测试支撑：环境快照读取器保留用于调试/后续断言
    pub fn last_environment(&self) -> Option<HashMap<String, String>> {
        self.environments.lock().unwrap().last().cloned()
    }

    /// Make the next execution block after `on_started` until the test
    /// releases it; returns `(started_receiver, release_sender)`.
    pub fn hold_next(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        *self.hold_started.lock().unwrap() = Some(started_tx);
        *self.hold_release.lock().unwrap() = Some(release_rx);
        (started_rx, release_tx)
    }
}

impl ScriptExecutor for ImmediateExecutor {
    fn execute(
        &self,
        job: AttemptJob,
        _control: Arc<RunControl>,
        on_started: &(dyn Fn() + Send + Sync),
    ) -> Result<ExecutorOutcome, ExecutorError> {
        self.environments.lock().unwrap().push(
            job.environment
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        );
        self.calls.lock().unwrap().push(job);
        on_started();
        if let Some(started) = self.hold_started.lock().unwrap().take() {
            let _ = started.send(());
            if let Some(release) = self.hold_release.lock().unwrap().take() {
                let _ = release.recv();
            }
        }
        Ok(ExecutorOutcome::Exited { exit_code: 0 })
    }
}

struct FakeServiceState {
    exited: bool,
}

struct FakeServiceProcess {
    state: Arc<Mutex<FakeServiceState>>,
    pid: u32,
}

impl ServiceProcessHandle for FakeServiceProcess {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn wait_for_exit(&mut self, _timeout: StdDuration) -> Result<Option<i64>, String> {
        let state = self.state.lock().unwrap();
        Ok(state.exited.then_some(0))
    }

    fn request_cancel(&mut self, _reason: CancelReason) -> Result<(), String> {
        self.state.lock().unwrap().exited = true;
        Ok(())
    }

    fn finish(&mut self) -> Result<ServiceProcessOutcome, String> {
        self.state.lock().unwrap().exited = true;
        Ok(ServiceProcessOutcome {
            exit_code: 0,
            stop_mode: Some(StopMode::Graceful),
            logging_degraded: false,
            log_truncated: false,
        })
    }

    fn force_terminate(&mut self) -> Result<ServiceProcessOutcome, String> {
        self.state.lock().unwrap().exited = true;
        Ok(ServiceProcessOutcome {
            exit_code: 0,
            stop_mode: Some(StopMode::Terminated),
            logging_degraded: false,
            log_truncated: false,
        })
    }
}

pub(crate) struct FakeServiceFactory {
    next_pid: AtomicU32,
    specs: Mutex<Vec<(String, HashMap<String, String>)>>,
}

impl FakeServiceFactory {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            next_pid: AtomicU32::new(4100),
            specs: Mutex::new(Vec::new()),
        })
    }

    #[allow(dead_code)] // 测试支撑：当前未被断言使用，保留以便后续测试复用
    pub fn last_environment(&self) -> Option<HashMap<String, String>> {
        self.specs.lock().unwrap().last().map(|(_, env)| env.clone())
    }
}

impl ServiceProcessFactory for FakeServiceFactory {
    fn launch(
        &self,
        spec: ServiceLaunchSpec,
        _observer: ServiceProcessObserver,
    ) -> Result<Box<dyn ServiceProcessHandle>, String> {
        let pid = self.next_pid.fetch_add(1, Ordering::SeqCst);
        let env = spec
            .environment
            .into_iter()
            .collect::<HashMap<String, String>>();
        self.specs
            .lock()
            .unwrap()
            .push((spec.session_id, env));
        Ok(Box::new(FakeServiceProcess {
            state: Arc::new(Mutex::new(FakeServiceState { exited: false })),
            pid,
        }))
    }
}

fn write_package(
    root: &std::path::Path,
    manifest_id: &str,
    kind: &str,
    name: &str,
) {
    fs::create_dir_all(root).unwrap();
    let mut manifest = json!({
        "manifestVersion": 1,
        "protocolVersion": "1.1",
        "id": manifest_id,
        "name": name,
        "version": "1.0.0",
        "kind": kind,
        "entry": {
            "executable": "./run.exe",
            "args": ["--fixture"],
            "workingDirectory": "."
        }
    });
    if kind == "task" {
        manifest["inputs"] = json!([
            {"key": "message", "label": "Message", "type": "string"}
        ]);
    }
    fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
    fs::write(root.join("run.exe"), b"").unwrap();
}

pub(crate) struct Harness {
    pub _root: TempRoot,
    pub db: Arc<Database>,
    pub clock: Arc<TestClock>,
    pub transport: Arc<ScriptedTransport>,
    pub ai_gateway: AiGateway,
    pub tasks: TaskService,
    #[allow(dead_code)] // 测试支撑：当前未被断言使用，保留以便后续测试复用
    pub services: ServiceService,
    pub executor: Arc<ImmediateExecutor>,
    #[allow(dead_code)] // 测试支撑：当前未被断言使用，保留以便后续测试复用
    pub factory: Arc<FakeServiceFactory>,
    pub capabilities: CapabilitiesService,
    pub task_registration: String,
    pub service_registration: String,
    pub other_task_registration: String,
    pub caller_id: String,
    pub caller_token: String,
    pub second_caller_id: String,
    pub second_caller_token: String,
}

impl Harness {
    pub fn new(label: &str) -> Self {
        let root = TempRoot::new(label);
        let data_dir = root.path.join("data");
        fs::create_dir_all(&data_dir).unwrap();
        let db = Arc::new(Database::open_in_memory().unwrap());
        let clock = Arc::new(TestClock::new());
        let transport = ScriptedTransport::new();
        let ai_gateway = AiGateway::with_options(
            db.clone(),
            clock.clone(),
            transport.clone(),
            Arc::new(XorProtector),
            AiGatewayOptions::default(),
        );
        ai_gateway
            .update_gateway_settings(GatewaySettings {
                enabled: true,
                auto_start: false,
                port: 17890,
                listen_host: "127.0.0.1".into(),
            })
            .unwrap();

        let executor = ImmediateExecutor::new();
        let factory = FakeServiceFactory::new();
        let key_store = Arc::new(RequestKeyStore::with_protector(
            data_dir.join("request_dedup.key"),
            Arc::new(XorProtector),
        ));
        let tasks = TaskService::with_components(
            db.clone(),
            &data_dir,
            key_store,
            TaskComponents::new()
                .with_clock(clock.clone())
                .with_authorizer(Arc::new(GatewayTaskAuthorizer::new(
                    db.clone(),
                    Arc::new(AllowAllAuthorizer),
                )))
                .with_executor(executor.clone())
                .with_ai_gateway(ai_gateway.clone()),
        );
        let services = ServiceService::new(
            db.clone(),
            &data_dir,
            ServiceComponents::new()
                .with_clock(clock.clone())
                .with_factory(factory.clone())
                .with_ai_gateway(ai_gateway.clone()),
        );
        let capabilities = CapabilitiesService::new(
            db.clone(),
            clock.clone(),
            tasks.clone(),
            services.clone(),
            ai_gateway.clone(),
        );

        let registration = RegistrationService::new(&db);
        let task_dir = root.path.join("task-a");
        write_package(&task_dir, "home.test.task-a", "task", "Task A");
        let task_registration = registration
            .register(
                RegisterRequest::new(&task_dir)
                    .with_trust_confirmed(true)
                    .with_task_policy(TaskPolicy {
                        overlap_policy: OverlapPolicy::Parallel,
                        max_parallel_executions: 4,
                        ..TaskPolicy::default()
                    }),
            )
            .unwrap()
            .id;
        let service_dir = root.path.join("service-a");
        write_package(&service_dir, "home.test.service-a", "service", "Service A");
        let service_registration = registration
            .register(
                RegisterRequest::new(&service_dir)
                    .with_trust_confirmed(true)
                    .with_service_policy(ServicePolicy::default()),
            )
            .unwrap()
            .id;
        let other_dir = root.path.join("task-b");
        write_package(&other_dir, "home.test.task-b", "task", "Task B");
        let other_task_registration = registration
            .register(
                RegisterRequest::new(&other_dir)
                    .with_trust_confirmed(true)
                    .with_task_policy(TaskPolicy::default()),
            )
            .unwrap()
            .id;

        // Model route for AI proxy tests.
        let provider = ai_gateway
            .create_ai_provider(crate::application::ai_gateway::AiProviderInput::new(
                "Primary",
                "https://primary.example.test/v1",
            ))
            .unwrap();
        ai_gateway
            .create_ai_model_route(ModelRouteInput {
                alias: "fast".into(),
                enabled: true,
                targets: vec![ModelTarget {
                    provider_id: provider.id,
                    model: "gpt-4o-mini".into(),
                }],
            })
            .unwrap();

        let caller_input = ExternalCallerInput {
            allowed_models: vec!["fast".into()],
            default_model: Some("fast".into()),
            control_rpm_limit: 100,
            ..ExternalCallerInput::new("Bot")
        };
        let created = ai_gateway.create_external_caller(caller_input).unwrap();
        let caller_id = created.caller.id.clone();
        let caller_token = created.token;
        let second_input = ExternalCallerInput {
            allowed_models: vec!["fast".into()],
            default_model: Some("fast".into()),
            control_rpm_limit: 100,
            ..ExternalCallerInput::new("Second Bot")
        };
        let second = ai_gateway.create_external_caller(second_input).unwrap();
        let second_caller_id = second.caller.id.clone();
        let second_caller_token = second.token;

        Self {
            _root: root,
            db,
            clock,
            transport,
            ai_gateway,
            tasks,
            services,
            executor,
            factory,
            capabilities,
            task_registration,
            service_registration,
            other_task_registration,
            caller_id,
            caller_token,
            second_caller_id,
            second_caller_token,
        }
    }

    pub fn grant(
        &self,
        caller_id: &str,
        registration_id: &str,
        read: bool,
        trigger: bool,
        stop: bool,
    ) {
        self.ai_gateway
            .set_caller_script_permission(
                crate::application::ai_gateway::CallerScriptPermissionInput {
                    principal_type: crate::application::ai_gateway::PrincipalType::ExternalCaller,
                    principal_id: caller_id.to_string(),
                    registration_id: registration_id.to_string(),
                    read,
                    trigger,
                    stop,
                },
            )
            .unwrap();
    }

    #[allow(dead_code)] // 测试支撑：假网关方法保留用于后续鉴权/提交场景
    pub fn authenticate(
        &self,
        token: &str,
        entry: GatewayEntryType,
    ) -> Result<CapabilityCaller, CapabilityError> {
        self.capabilities.authenticate(token, entry)
    }

    #[allow(dead_code)] // 测试支撑：当前未被断言使用，保留以便后续测试复用
    pub fn submit_task(&self, registration_id: &str, caller: &CapabilityCaller) -> String {
        let receipt = self
            .tasks
            .submit(
                SubmitRequest::new(
                    registration_id,
                    Principal::new(
                        RequestPrincipalType::ExternalCaller,
                        caller.caller_id.clone(),
                    ),
                )
                .with_trigger(TriggerType::Api),
            )
            .unwrap();
        receipt.request_id
    }

    pub fn wait_execution_terminal(&self, request_id: &str) -> String {
        let deadline = Instant::now() + StdDuration::from_secs(5);
        loop {
            if let Some(view) = self.tasks.get_request(request_id).unwrap() {
                if let Some(execution_id) = view.execution_id {
                    if let Some(snapshot) = self.tasks.get_execution(&execution_id).unwrap() {
                        if matches!(
                            snapshot.status,
                            ExecutionState::Succeeded
                                | ExecutionState::Failed
                                | ExecutionState::TimedOut
                                | ExecutionState::Cancelled
                                | ExecutionState::Interrupted
                        ) {
                            return execution_id;
                        }
                    }
                }
            }
            if Instant::now() >= deadline {
                panic!("timed out waiting for terminal execution");
            }
            std::thread::sleep(StdDuration::from_millis(5));
        }
    }

    pub fn channel_watch() -> (WatchCallback, mpsc::Receiver<WatchFrame>) {
        let (tx, rx) = mpsc::channel();
        let callback: WatchCallback = Arc::new(move |frame| {
            let _ = tx.send(frame);
        });
        (callback, rx)
    }
}
