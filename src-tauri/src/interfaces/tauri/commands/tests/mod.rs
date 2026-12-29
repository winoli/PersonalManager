//! Command surface tests split by subdomain; shared fixtures live here.

pub(crate) use super::*;
pub(crate) use crate::application::ai_gateway::{
    AiGatewayError, AiGatewayErrorCode, AiProviderInput, CallerScriptPermissionInput,
    ExternalCallerInput, GatewayAuditQuery, GatewayEntryType, GatewaySettings, ModelRouteInput,
    ModelTarget, PrincipalType, ScriptAiPolicy,
};
pub(crate) use crate::application::config_service::{
    ConfigImportAction, ConfigImportApplyRequest, ConfigImportDecision,
};
pub(crate) use crate::application::history_service::{
    ExecutionHistoryQuery, LogPageDirection, LogPageQuery, LogTailQuery, LoggingState, LogStream,
    RequestHistoryQuery, ServiceSessionHistoryQuery,
};
pub(crate) use crate::application::notification_router::{
    DeliveryQuery, DeliveryStatus, NotificationRouterError, NotificationRouteInput, QuietHours,
    RouteSourceScope,
};
pub(crate) use crate::application::plugin_kv::PluginKvStore;
pub(crate) use crate::application::plugins::{PluginReloadRequest, PluginSlotKind};
pub(crate) use crate::application::read_models::{
    ActivityQuery, AllowedAction, NotificationQuery, ReadModelError, SummaryKind,
    UpdateAppearanceSettingsRequest,
};
pub(crate) use crate::application::registration_service::{
    RegistrationError, RegistrationErrorCode, ServicePolicy, TaskPolicy,
};
pub(crate) use crate::application::service_service::{ServiceError, ServiceErrorCode};
pub(crate) use crate::application::task_service::{
    AttemptJob, Clock, ExecutorError, ExecutorOutcome, RunControl, ScriptExecutor, TaskError,
};
pub(crate) use crate::bootstrap::lifecycle::{
    Lifecycle, LifecycleComponents, LifecycleConfig, StartupOutcome,
};
pub(crate) use crate::domain::request_state::{RequestOutcome, RequestStatus};
pub(crate) use crate::domain::schedule::ScheduleSpec;
pub(crate) use crate::domain::service_state::ServiceState;
pub(crate) use crate::domain::types::{ExecutionState, OverlapPolicy};
pub(crate) use crate::infrastructure::channels::{
    ChannelCredentials, ChannelType, HttpRequest, HttpResponse, HttpTransport,
    NotificationChannelInput, TransportError,
};
pub(crate) use crate::infrastructure::db::DbError;
pub(crate) use crate::platform::windows::credentials::{
    CredentialError, RequestKeyStore, SecretProtector,
};
pub(crate) use crate::platform::windows::notifications::{
    DesktopNotification, DesktopNotificationSink, NotificationActivation, NotificationEvent,
    NotificationLevel, NotificationSource,
};
pub(crate) use crate::platform::windows::SingleInstance;
pub(crate) use crate::protocol::event_parser::{EventKind, ServiceLink, ServiceReadyEvent};
pub(crate) use crate::runtime::log_writer::DEFAULT_RUN_LOG_MAX_BYTES;
pub(crate) use crate::runtime::process_supervisor::{CancelReason, StopMode};
pub(crate) use crate::runtime::service_supervisor::{
    ServiceLaunchSpec, ServiceProcessFactory, ServiceProcessHandle, ServiceProcessObserver,
    ServiceProcessOutcome,
};
pub(crate) use chrono::{DateTime, Utc};
pub(crate) use rusqlite::params;
pub(crate) use serde_json::{json, Value};
pub(crate) use std::collections::HashMap;
pub(crate) use std::fs;
pub(crate) use std::path::PathBuf;
pub(crate) use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
pub(crate) use std::sync::{Arc, Mutex};
pub(crate) use std::time::{Duration as StdDuration, Instant};
pub(crate) use uuid::Uuid;

mod config;
mod error_mapping;
mod gateway;
mod history;
mod notifications;
mod plugin_ai;
mod plugin_capabilities;
mod plugins;
mod services;
mod shell;
mod tasks;

    fn t0() -> DateTime<Utc> {
        "2026-01-01T00:00:00Z".parse().unwrap()
    }

    struct TestClock {
        now: Mutex<DateTime<Utc>>,
    }

    impl TestClock {
        fn new(now: DateTime<Utc>) -> Self {
            Self {
                now: Mutex::new(now),
            }
        }
    }

    impl Clock for TestClock {
        fn now(&self) -> DateTime<Utc> {
            *self.now.lock().unwrap()
        }
    }

    struct PlainProtector;

    impl SecretProtector for PlainProtector {
        fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            Ok(plaintext.to_vec())
        }

        fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            Ok(ciphertext.to_vec())
        }
    }

    struct ChannelProtector;

    impl SecretProtector for ChannelProtector {
        fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            let mut out = b"PMENC:".to_vec();
            out.extend(plaintext.iter().map(|byte| byte ^ 0x3C));
            Ok(out)
        }

        fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, CredentialError> {
            if !ciphertext.starts_with(b"PMENC:") {
                return Err(CredentialError::Unprotect("bad test envelope".into()));
            }
            Ok(ciphertext[6..]
                .iter()
                .map(|byte| byte ^ 0x3C)
                .collect())
        }
    }

    #[derive(Default)]
    struct ScriptedHttpTransport {
        responses: Mutex<Vec<Result<HttpResponse, TransportError>>>,
        calls: Mutex<Vec<HttpRequest>>,
    }

    impl ScriptedHttpTransport {
        fn new() -> Arc<Self> {
            Arc::new(Self::default())
        }

        fn push(&self, response: Result<HttpResponse, TransportError>) {
            self.responses.lock().unwrap().push(response);
        }

        fn calls(&self) -> Vec<HttpRequest> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl HttpTransport for ScriptedHttpTransport {
        fn send(&self, request: &HttpRequest) -> Result<HttpResponse, TransportError> {
            self.calls.lock().unwrap().push(request.clone());
            let mut responses = self.responses.lock().unwrap();
            if responses.is_empty() {
                Ok(HttpResponse {
                    status: 200,
                    body: "{\"ok\":true}".to_string(),
                })
            } else {
                responses.remove(0)
            }
        }
    }

    struct TempRoot {
        path: PathBuf,
    }

    impl TempRoot {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!("pm-commands-{label}-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn data_dir(&self) -> PathBuf {
            self.path.join("data")
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    struct TempPackage {
        root: PathBuf,
    }

    impl TempPackage {
        fn task(label: &str) -> Self {
            Self::with_manifest(
                label,
                json!({
                    "manifestVersion": 1,
                    "protocolVersion": "1.0",
                    "id": format!("pm.test.commands.{label}"),
                    "name": "Commands Task",
                    "version": "1.0.0",
                    "kind": "task",
                    "entry": {
                        "executable": "./run.exe",
                        "args": ["--fixture"],
                        "workingDirectory": "."
                    }
                }),
            )
        }

        fn service(label: &str) -> Self {
            Self::with_manifest(
                label,
                json!({
                    "manifestVersion": 1,
                    "protocolVersion": "1.0",
                    "id": format!("pm.test.commands.{label}"),
                    "name": "Commands Service",
                    "version": "1.0.0",
                    "kind": "service",
                    "entry": {
                        "executable": "./run.exe",
                        "args": ["--fixture"],
                        "workingDirectory": "."
                    }
                }),
            )
        }

        fn with_manifest(label: &str, manifest: Value) -> Self {
            let root = std::env::temp_dir().join(format!(
                "pm-commands-pkg-{label}-{}",
                Uuid::new_v4()
            ));
            fs::create_dir_all(&root).unwrap();
            fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
            fs::write(root.join("run.exe"), b"").unwrap();
            Self { root }
        }
    }

    impl Drop for TempPackage {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[derive(Default)]
    struct InstanceBus {
        claimed: AtomicBool,
    }

    struct FakeSingleInstance {
        bus: Arc<InstanceBus>,
    }

    impl SingleInstance for FakeSingleInstance {
        fn try_acquire_primary(&self) -> Result<bool, String> {
            Ok(!self.bus.claimed.swap(true, Ordering::SeqCst))
        }

        fn forward_activation(
            &self,
            _activation: &crate::platform::windows::notifications::NotificationActivation,
        ) -> Result<(), String> {
            Ok(())
        }

        fn take_forwarded_activations(&self) -> Vec<String> {
            Vec::new()
        }
    }

    struct FakeSink;

    impl DesktopNotificationSink for FakeSink {
        fn show(&self, _notification: &DesktopNotification) -> Result<(), String> {
            Ok(())
        }
    }

    enum TaskBehavior {
        WaitCancel { started: std::sync::mpsc::Sender<()> },
    }

    struct ScriptedExecutor {
        behaviors: Mutex<HashMap<String, TaskBehavior>>,
        last_environment: Mutex<Option<HashMap<String, String>>>,
    }

    impl ScriptedExecutor {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                behaviors: Mutex::new(HashMap::new()),
                last_environment: Mutex::new(None),
            })
        }

        fn last_environment(&self) -> Option<HashMap<String, String>> {
            self.last_environment.lock().unwrap().clone()
        }

        fn set_behavior(&self, task_id: &str, behavior: TaskBehavior) {
            self.behaviors
                .lock()
                .unwrap()
                .insert(task_id.to_string(), behavior);
        }
    }

    impl ScriptExecutor for ScriptedExecutor {
        fn execute(
            &self,
            job: AttemptJob,
            control: Arc<RunControl>,
            on_started: &(dyn Fn() + Send + Sync),
        ) -> Result<ExecutorOutcome, ExecutorError> {
            *self.last_environment.lock().unwrap() = Some(
                job.environment
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect(),
            );
            let behavior = self.behaviors.lock().unwrap().remove(&job.task_id);
            on_started();
            match behavior {
                Some(TaskBehavior::WaitCancel { started }) => {
                    let _ = started.send(());
                    loop {
                        if control.cancel_reason().is_some() {
                            return Ok(ExecutorOutcome::Exited { exit_code: 0 });
                        }
                        std::thread::sleep(StdDuration::from_millis(5));
                    }
                }
                None => Ok(ExecutorOutcome::Exited { exit_code: 0 }),
            }
        }
    }

    #[derive(Clone)]
    struct FakeServiceProcessShared {
        observer: ServiceProcessObserver,
        state: Arc<Mutex<FakeProcessState>>,
        environment: HashMap<String, String>,
    }

    struct FakeProcessState {
        exited: bool,
        exit_code: i64,
        forced: bool,
    }

    impl FakeServiceProcessShared {
        fn emit_ready(&self, url: &str) {
            (self.observer)(EventKind::ServiceReady(ServiceReadyEvent {
                url: url.to_string(),
                message: Some("ready".to_string()),
                links: vec![ServiceLink {
                    label: "Open".to_string(),
                    url: url.to_string(),
                }],
            }));
        }
    }

    struct FakeServiceProcess {
        shared: FakeServiceProcessShared,
    }

    impl ServiceProcessHandle for FakeServiceProcess {
        fn pid(&self) -> u32 {
            7000
        }

        fn wait_for_exit(&mut self, _timeout: StdDuration) -> Result<Option<i64>, String> {
            let state = self.shared.state.lock().unwrap();
            Ok(state.exited.then_some(state.exit_code))
        }

        fn request_cancel(&mut self, _reason: CancelReason) -> Result<(), String> {
            let mut state = self.shared.state.lock().unwrap();
            if !state.exited {
                state.exited = true;
                state.exit_code = 0;
            }
            Ok(())
        }

        fn finish(&mut self) -> Result<ServiceProcessOutcome, String> {
            let mut state = self.shared.state.lock().unwrap();
            if !state.exited {
                state.exited = true;
                state.exit_code = 0;
                state.forced = true;
            }
            Ok(ServiceProcessOutcome {
                exit_code: state.exit_code,
                stop_mode: Some(if state.forced {
                    StopMode::Terminated
                } else {
                    StopMode::Graceful
                }),
                logging_degraded: false,
                log_truncated: false,
            })
        }

        fn force_terminate(&mut self) -> Result<ServiceProcessOutcome, String> {
            let mut state = self.shared.state.lock().unwrap();
            state.exited = true;
            state.exit_code = 0xC000_013A;
            state.forced = true;
            Ok(ServiceProcessOutcome {
                exit_code: state.exit_code,
                stop_mode: Some(StopMode::Terminated),
                logging_degraded: false,
                log_truncated: false,
            })
        }
    }

    struct FakeServiceFactory {
        next_pid: AtomicU32,
        processes: Mutex<Vec<FakeServiceProcessShared>>,
    }

    impl FakeServiceFactory {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                next_pid: AtomicU32::new(7000),
                processes: Mutex::new(Vec::new()),
            })
        }

        fn latest(&self) -> FakeServiceProcessShared {
            self.processes
                .lock()
                .unwrap()
                .last()
                .cloned()
                .expect("fake service process")
        }

        fn latest_environment(&self) -> Option<HashMap<String, String>> {
            self.processes
                .lock()
                .unwrap()
                .last()
                .map(|shared| shared.environment.clone())
        }
    }

    impl ServiceProcessFactory for FakeServiceFactory {
        fn launch(
            &self,
            spec: ServiceLaunchSpec,
            observer: ServiceProcessObserver,
        ) -> Result<Box<dyn ServiceProcessHandle>, String> {
            let _ = self.next_pid.fetch_add(1, Ordering::SeqCst);
            let shared = FakeServiceProcessShared {
                observer,
                environment: spec.environment.into_iter().collect(),
                state: Arc::new(Mutex::new(FakeProcessState {
                    exited: false,
                    exit_code: 0,
                    forced: false,
                })),
            };
            self.processes.lock().unwrap().push(shared.clone());
            Ok(Box::new(FakeServiceProcess { shared }))
        }
    }

    struct TestEnv {
        app: AppState,
        lifecycle: Lifecycle,
        factory: Arc<FakeServiceFactory>,
        executor: Arc<ScriptedExecutor>,
        transport: Arc<ScriptedHttpTransport>,
        _root: TempRoot,
    }

    impl TestEnv {
        fn new(label: &str) -> Self {
            let root = TempRoot::new(label);
            let data_dir = root.data_dir();
            fs::create_dir_all(&data_dir).unwrap();
            let clock = Arc::new(TestClock::new(t0()));
            let sink = Arc::new(FakeSink);
            let executor = ScriptedExecutor::new();
            let factory = FakeServiceFactory::new();
            let transport = ScriptedHttpTransport::new();
            let components = LifecycleComponents::production(&data_dir)
                .with_clock(clock.clone())
                .with_single_instance(Arc::new(FakeSingleInstance {
                    bus: Arc::new(InstanceBus::default()),
                }))
                .with_notification_sink(sink)
                .with_task_executor(executor.clone())
                .with_service_factory(factory.clone())
                .with_http_transport(transport.clone())
                .with_secret_protector(Arc::new(ChannelProtector))
                .with_key_store(Arc::new(RequestKeyStore::with_protector(
                    data_dir.join("request_dedup.key"),
                    Arc::new(PlainProtector),
                )));
            let config = LifecycleConfig::new(&data_dir)
                .with_scheduler_auto_tick(false)
                .with_activation_auto_poll(false);
            let lifecycle = match Lifecycle::start(config, components, None).unwrap() {
                StartupOutcome::Started(lifecycle) => lifecycle,
                other => panic!("expected started lifecycle, got {other:?}"),
            };
            let app = AppState::new(lifecycle.clone(), data_dir.clone());
            Self {
                app,
                lifecycle,
                factory,
                executor,
                transport,
                _root: root,
            }
        }

        fn register_task(&self, package: &TempPackage, overlap: OverlapPolicy) -> (String, String) {
            let result = self
                .app
                .register_package(RegisterPackageRequest {
                    directory: package.root.to_string_lossy().into_owned(),
                    display_name: Some("Commands Task".to_string()),
                    trust_confirmed: true,
                    task_policy: Some(TaskPolicy {
                        overlap_policy: overlap,
                        max_parallel_executions: 1,
                        ..TaskPolicy::default()
                    }),
                    service_policy: None,
                })
                .unwrap();
            result.task_definition_id.clone().map_or_else(
                || panic!("missing task definition id"),
                |task_id| (result.registration_id, task_id),
            )
        }

        fn register_service(&self, package: &TempPackage, policy: ServicePolicy) -> String {
            self.app
                .register_package(RegisterPackageRequest {
                    directory: package.root.to_string_lossy().into_owned(),
                    display_name: Some("Commands Service".to_string()),
                    trust_confirmed: true,
                    task_policy: None,
                    service_policy: Some(policy),
                })
                .unwrap()
                .registration_id
        }
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            let _ = self.lifecycle.shutdown();
        }
    }

    fn wait_until<T>(label: &str, mut condition: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + StdDuration::from_secs(5);
        loop {
            if let Some(value) = condition() {
                return value;
            }
            if Instant::now() >= deadline {
                panic!("timed out waiting for {label}");
            }
            std::thread::sleep(StdDuration::from_millis(5));
        }
    }

    fn free_loopback_port() -> u16 {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.local_addr().unwrap().port()
    }

    fn action<'a>(actions: &'a [AllowedAction], name: &str) -> &'a AllowedAction {
        actions
            .iter()
            .find(|entry| entry.action == name)
            .unwrap_or_else(|| panic!("missing allowed action `{name}`"))
    }

    fn ai_ok_reply(content: &str) -> crate::infrastructure::channels::HttpResponse {
        crate::infrastructure::channels::HttpResponse {
            status: 200,
            body: json!({
                "id": "chatcmpl-cmd",
                "object": "chat.completion",
                "choices": [{"index": 0, "message": {"role": "assistant", "content": content}}],
                "usage": {"prompt_tokens": 3, "completion_tokens": 4, "total_tokens": 7}
            })
            .to_string(),
        }
    }

    fn bridge_plugin_fixture(
        env: &TestEnv,
        label: &str,
        permissions: &[&str],
    ) -> (TempPackage, String) {
        let mut manifest_permissions = vec!["actions"];
        manifest_permissions.extend_from_slice(permissions);
        let mut manifest = json!({
            "manifestVersion": 2,
            "protocolVersion": "1.2",
            "id": format!("pm.test.commands.{label}"),
            "name": "Bridge Plugin",
            "version": "1.0.0",
            "kind": "plugin",
            "permissions": manifest_permissions,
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
        });
        if permissions.contains(&"storage") {
            manifest["storageVersion"] = json!(1);
        }
        let pkg = TempPackage::with_manifest(label, manifest);
        let registered = env
            .app
            .register_package(RegisterPackageRequest {
                directory: pkg.root.to_string_lossy().into_owned(),
                display_name: Some("Bridge Plugin".to_string()),
                trust_confirmed: true,
                task_policy: None,
                service_policy: None,
            })
            .unwrap();
        (pkg, registered.registration_id)
    }

    fn insert_ai_registration(env: &TestEnv, id: &str, kind: &str) {
        env.app
            .lifecycle()
            .database()
            .with_write_txn(|tx| {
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
                        "2026-01-01T00:00:00.000Z"
                    ],
                )?;
                Ok(())
            })
            .unwrap();
    }
