//! Application startup recovery, scheduler/boot wiring, notification
//! delivery and bounded shutdown (doc/01 §6.3/6.4/6.6, doc/02 §4/§13.3/§15,
//! doc/03 §16/§19). All side effects are injected through
//! [`LifecycleComponents`] so tests use temporary databases and fixtures.

mod activation;
mod notifications;
mod recovery;
mod shutdown;
mod startup;
mod threads;
mod types;

#[cfg(test)]
mod tests;

pub use notifications::{NotificationDisposition, NotificationRuntime};
pub use types::{
    LifecycleError, RevalidationFailure, RevalidationReport, ShutdownReport, StartupReport,
};

use crate::application::ai_gateway::AiGateway;
use crate::application::capabilities::CapabilitiesService;
use crate::application::notification_router::NotificationRouter;
use crate::application::plugins::{
    PluginActionEventSink, PluginActionExecutor, PluginActionManager,
};
use crate::application::service_service::{ServiceError, ServiceService};
use crate::application::task_service::{
    AllowAllAuthorizer, ProcessExecutor, ScriptExecutor, SubmitRequest, TaskAuthorizer, TaskError,
    TaskService,
};
use crate::infrastructure::channels::HttpTransport;
use crate::infrastructure::db::Database;
use crate::interfaces::http::GatewayHttpServer;
use crate::interfaces::tauri::media_protocol::MediaProtocol;
use crate::platform::windows::credentials::{RequestKeyStore, SecretProtector};
use crate::platform::windows::notifications::{
    DesktopNotificationSink, NavigationTarget, NotificationEvent, WindowsNotificationAdapter,
};
use crate::platform::windows::{SingleInstance, WindowsSingleInstance};
use crate::runtime::scheduler::{Scheduler, TickReport};
use crate::runtime::service_supervisor::{
    ServiceClock, ServiceProcessFactory, ServiceSnapshot, ServiceTrigger,
};
use chrono::{DateTime, Utc};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

use self::threads::BackgroundThread;
// ---------------------------------------------------------------------------
// Configuration / components
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct LifecycleConfig {
    pub app_id: String,
    pub data_dir: PathBuf,
    pub scheduler_interval: StdDuration,
    pub scheduler_auto_tick: bool,
    pub activation_auto_poll: bool,
    pub activation_poll_interval: StdDuration,
    pub shutdown_deadline: StdDuration,
    pub notification_rate_limit: usize,
    pub notification_rate_window: StdDuration,
    pub notification_queue_capacity: usize,
}

impl LifecycleConfig {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            app_id: "personal-manager".to_string(),
            data_dir: data_dir.into(),
            scheduler_interval: StdDuration::from_secs(1),
            scheduler_auto_tick: true,
            activation_auto_poll: true,
            activation_poll_interval: StdDuration::from_millis(100),
            shutdown_deadline: StdDuration::from_secs(10),
            notification_rate_limit: 5,
            notification_rate_window: StdDuration::from_secs(60),
            notification_queue_capacity: 64,
        }
    }

    pub fn with_app_id(mut self, app_id: impl Into<String>) -> Self {
        self.app_id = app_id.into();
        self
    }

    pub fn with_scheduler_interval(mut self, interval: StdDuration) -> Self {
        self.scheduler_interval = interval;
        self
    }

    pub fn with_scheduler_auto_tick(mut self, enabled: bool) -> Self {
        self.scheduler_auto_tick = enabled;
        self
    }

    pub fn with_activation_auto_poll(mut self, enabled: bool) -> Self {
        self.activation_auto_poll = enabled;
        self
    }

    pub fn with_activation_poll_interval(mut self, interval: StdDuration) -> Self {
        self.activation_poll_interval = interval;
        self
    }

    pub fn with_shutdown_deadline(mut self, deadline: StdDuration) -> Self {
        self.shutdown_deadline = deadline;
        self
    }

    pub fn with_notification_rate_limit(mut self, limit: usize, window: StdDuration) -> Self {
        self.notification_rate_limit = limit;
        self.notification_rate_window = window;
        self
    }

    pub fn with_notification_queue_capacity(mut self, capacity: usize) -> Self {
        self.notification_queue_capacity = capacity.max(1);
        self
    }
}

pub struct LifecycleComponents {
    pub clock: Arc<dyn crate::application::task_service::Clock>,
    pub task_executor: Arc<dyn ScriptExecutor>,
    pub task_authorizer: Arc<dyn TaskAuthorizer>,
    pub service_factory: Arc<dyn ServiceProcessFactory>,
    pub notification_sink: Arc<dyn DesktopNotificationSink>,
    pub single_instance: Arc<dyn SingleInstance>,
    pub key_store: Option<Arc<RequestKeyStore>>,
    pub notification_transport: Option<Arc<dyn HttpTransport>>,
    pub notification_protector: Option<Arc<dyn SecretProtector>>,
    pub ai_transport: Option<Arc<dyn HttpTransport>>,
    pub ai_protector: Option<Arc<dyn SecretProtector>>,
    pub plugin_action_executor: Option<Arc<dyn PluginActionExecutor>>,
    /// Optional terminal plugin-action event sink (composition-root bridge,
    /// e.g. Tauri `emit("pm-plugin-action", ...)`).
    pub plugin_action_event_sink: Option<PluginActionEventSink>,
}

impl LifecycleComponents {
    pub fn production(data_dir: &Path) -> Self {
        Self {
            clock: Arc::new(crate::application::task_service::SystemClock),
            task_executor: Arc::new(ProcessExecutor),
            task_authorizer: Arc::new(AllowAllAuthorizer),
            service_factory: Arc::new(crate::runtime::service_supervisor::ProcessServiceFactory),
            notification_sink: Arc::new(WindowsNotificationAdapter::system()),
            single_instance: Arc::new(WindowsSingleInstance::new(data_dir)),
            key_store: None,
            notification_transport: None,
            notification_protector: None,
            ai_transport: None,
            ai_protector: None,
            plugin_action_executor: None,
            plugin_action_event_sink: None,
        }
    }

    pub fn with_clock(mut self, clock: Arc<dyn crate::application::task_service::Clock>) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_task_executor(mut self, executor: Arc<dyn ScriptExecutor>) -> Self {
        self.task_executor = executor;
        self
    }

    pub fn with_task_authorizer(mut self, authorizer: Arc<dyn TaskAuthorizer>) -> Self {
        self.task_authorizer = authorizer;
        self
    }

    pub fn with_service_factory(mut self, factory: Arc<dyn ServiceProcessFactory>) -> Self {
        self.service_factory = factory;
        self
    }

    pub fn with_notification_sink(mut self, sink: Arc<dyn DesktopNotificationSink>) -> Self {
        self.notification_sink = sink;
        self
    }

    pub fn with_single_instance(mut self, instance: Arc<dyn SingleInstance>) -> Self {
        self.single_instance = instance;
        self
    }

    pub fn with_key_store(mut self, key_store: Arc<RequestKeyStore>) -> Self {
        self.key_store = Some(key_store);
        self
    }

    pub fn with_http_transport(mut self, transport: Arc<dyn HttpTransport>) -> Self {
        self.notification_transport = Some(transport);
        self
    }

    pub fn with_secret_protector(mut self, protector: Arc<dyn SecretProtector>) -> Self {
        self.notification_protector = Some(protector);
        self
    }

    pub fn with_ai_transport(mut self, transport: Arc<dyn HttpTransport>) -> Self {
        self.ai_transport = Some(transport);
        self
    }

    pub fn with_ai_secret_protector(mut self, protector: Arc<dyn SecretProtector>) -> Self {
        self.ai_protector = Some(protector);
        self
    }

    pub fn with_plugin_action_executor(mut self, executor: Arc<dyn PluginActionExecutor>) -> Self {
        self.plugin_action_executor = Some(executor);
        self
    }

    pub fn with_plugin_action_event_sink(mut self, sink: PluginActionEventSink) -> Self {
        self.plugin_action_event_sink = Some(sink);
        self
    }
}

struct TaskClockServiceAdapter(Arc<dyn crate::application::task_service::Clock>);

impl ServiceClock for TaskClockServiceAdapter {
    fn now(&self) -> DateTime<Utc> {
        self.0.now()
    }
}

#[derive(Debug)]
pub enum StartupOutcome {
    Started(Lifecycle),
    AlreadyRunning { activation_forwarded: bool },
}

// ---------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------

struct NavigationState {
    last: Option<NavigationTarget>,
    listeners: Vec<(u64, NavigationListener)>,
    next_listener_id: u64,
}

pub type NavigationListener = Arc<dyn Fn(&NavigationTarget) + Send + Sync>;

struct LifecycleInner {
    db: Arc<Database>,
    tasks: TaskService,
    services: ServiceService,
    scheduler: Scheduler,
    notifications: NotificationRuntime,
    notification_router: NotificationRouter,
    ai_gateway: AiGateway,
    capabilities: CapabilitiesService,
    gateway_http: GatewayHttpServer,
    single_instance: Arc<dyn SingleInstance>,
    #[allow(dead_code)] // 保留：时钟注入点当前未被生命周期内部读取，后续可用于停机/观测时间治理
    clock: Arc<dyn crate::application::task_service::Clock>,
    data_dir: PathBuf,
    config: LifecycleConfig,
    startup_report: StartupReport,
    shutting_down: AtomicBool,
    shutdown_lock: Mutex<()>,
    shutdown_report: Mutex<Option<ShutdownReport>>,
    navigation: Mutex<NavigationState>,
    scheduler_thread: Mutex<Option<BackgroundThread>>,
    activation_thread: Mutex<Option<BackgroundThread>>,
    plugin_actions: Arc<PluginActionManager>,
    media_protocol: Arc<MediaProtocol>,
}

#[derive(Clone)]
pub struct Lifecycle {
    inner: Arc<LifecycleInner>,
}

impl Lifecycle {
    pub fn database(&self) -> Arc<Database> {
        self.inner.db.clone()
    }

    pub fn task_service(&self) -> TaskService {
        self.inner.tasks.clone()
    }

    pub fn service_service(&self) -> ServiceService {
        self.inner.services.clone()
    }

    pub fn scheduler(&self) -> Scheduler {
        self.inner.scheduler.clone()
    }

    pub fn notification_router(&self) -> NotificationRouter {
        self.inner.notification_router.clone()
    }

    pub fn ai_gateway(&self) -> AiGateway {
        self.inner.ai_gateway.clone()
    }

    pub fn capabilities(&self) -> CapabilitiesService {
        self.inner.capabilities.clone()
    }

    pub fn gateway_http(&self) -> GatewayHttpServer {
        self.inner.gateway_http.clone()
    }

    /// Shared plugin action registry owned by the lifecycle.
    pub fn plugin_actions(&self) -> Arc<PluginActionManager> {
        self.inner.plugin_actions.clone()
    }

    /// Shared media protocol (with its in-memory token store) owned by the
    /// lifecycle; the same instance serves `pm-plugin`/`pm-media` URI schemes
    /// and IPC media resolution.
    pub fn media_protocol(&self) -> Arc<MediaProtocol> {
        self.inner.media_protocol.clone()
    }

    pub fn startup_report(&self) -> StartupReport {
        self.inner.startup_report.clone()
    }

    pub fn is_shutting_down(&self) -> bool {
        self.inner.shutting_down.load(Ordering::SeqCst)
    }

    pub fn submit_task(
        &self,
        request: SubmitRequest,
    ) -> Result<crate::application::request_repository::RequestReceipt, TaskError> {
        if self.is_shutting_down() {
            return Err(TaskError::conflict("application is shutting down"));
        }
        self.inner.tasks.submit(request)
    }

    pub fn start_service(
        &self,
        registration_id: &str,
        trigger: ServiceTrigger,
    ) -> Result<ServiceSnapshot, ServiceError> {
        if self.is_shutting_down() {
            return Err(ServiceError::conflict("application is shutting down"));
        }
        self.inner.services.start(registration_id, trigger)
    }

    pub fn publish_notification(
        &self,
        event: NotificationEvent,
    ) -> Result<NotificationDisposition, LifecycleError> {
        self.inner.notifications.publish(event)
    }

    pub fn run_scheduler_tick(&self) -> Result<TickReport, LifecycleError> {
        if self.is_shutting_down() {
            return Ok(TickReport::default());
        }
        self.inner
            .scheduler
            .tick()
            .map_err(|error| LifecycleError::new(error.to_string()))
    }
}

impl fmt::Debug for Lifecycle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Lifecycle")
            .field("data_dir", &self.inner.data_dir)
            .field("shutting_down", &self.is_shutting_down())
            .finish()
    }
}
