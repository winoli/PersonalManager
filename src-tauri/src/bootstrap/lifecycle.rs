//! Application startup recovery, scheduler/boot wiring, notification
//! delivery and bounded shutdown (doc/01 §6.3/6.4/6.6, doc/02 §4/§13.3/§15,
//! doc/03 §16/§19). All side effects are injected through
//! [`LifecycleComponents`] so tests use temporary databases and fixtures.
#![allow(dead_code)]

use crate::application::ai_gateway::{
    AiGateway, AiGatewayOptions, GatewayNotificationSink, GatewaySettings,
};
use crate::application::capabilities::{CapabilitiesService, GatewayTaskAuthorizer};
use crate::application::notification_router::{NotificationRouter, NotificationRouterOptions};
use crate::application::plugins::{
    PluginActionEventSink, PluginActionExecutor, PluginActionManager,
};
use crate::application::registration_service::RegistrationService;
use crate::application::request_repository::insert_activity_tx;
use crate::application::service_service::{ServiceComponents, ServiceError, ServiceService};
use crate::application::task_service::{
    AllowAllAuthorizer, ProcessExecutor, ScriptExecutor, SubmitRequest, TaskAuthorizer,
    TaskComponents, TaskError, TaskService,
};
use crate::infrastructure::channels::{HttpTransport, WinHttpTransport};
use crate::infrastructure::db::{Database, DbError};
use crate::interfaces::http::GatewayHttpServer;
use crate::interfaces::tauri::media_protocol::MediaProtocol;
use crate::platform::windows::credentials::{
    DpapiProtector, DpapiSecretProtector, RequestKeyStore, SecretProtector,
};
use crate::platform::windows::notifications::{
    DesktopNotification, DesktopNotificationSink, NavigationTarget, NotificationActivation,
    NotificationEvent, NotificationLevel, NotificationSource, WindowsNotificationAdapter,
};
use crate::platform::windows::{SingleInstance, WindowsSingleInstance};
use crate::runtime::scheduler::{Scheduler, TickReport};
use crate::runtime::service_supervisor::{
    RecoveryNotificationKind, ServiceClock, ServiceProcessFactory, ServiceSnapshot, ServiceTrigger,
};
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::params;
use serde_json::{json, Value};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration as StdDuration, Instant};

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

    pub fn with_plugin_action_executor(
        mut self,
        executor: Arc<dyn PluginActionExecutor>,
    ) -> Self {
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

// ---------------------------------------------------------------------------
// Errors / reports
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleError {
    pub message: String,
}

impl LifecycleError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for LifecycleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for LifecycleError {}

impl From<DbError> for LifecycleError {
    fn from(error: DbError) -> Self {
        Self::new(error.to_string())
    }
}

impl From<TaskError> for LifecycleError {
    fn from(error: TaskError) -> Self {
        Self::new(error.to_string())
    }
}

impl From<ServiceError> for LifecycleError {
    fn from(error: ServiceError) -> Self {
        Self::new(error.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevalidationFailure {
    pub registration_id: String,
    pub manifest_id: String,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RevalidationReport {
    pub checked: usize,
    pub ok: usize,
    pub failed: Vec<RevalidationFailure>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartupReport {
    pub repaired_executions: usize,
    pub repaired_attempts: usize,
    pub cancelled_queued_requests: usize,
    pub repaired_service_sessions: usize,
    pub cancelled_recovery_chains: usize,
    pub scrubbed_runs: usize,
    pub revalidation: RevalidationReport,
    pub schedules_planned: usize,
    pub auto_started_services: Vec<String>,
    pub auto_start_failures: Vec<(String, String)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShutdownReport {
    pub forced: bool,
    pub tasks_cancelled: usize,
    pub services_stopped: usize,
    pub scrubbed_runs: usize,
    pub duration: StdDuration,
    pub notifications_stopped: bool,
}

#[derive(Debug)]
pub enum StartupOutcome {
    Started(Lifecycle),
    AlreadyRunning { activation_forwarded: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationDisposition {
    Delivered,
    SuppressedRateLimit,
    QueueFull,
}

// ---------------------------------------------------------------------------
// Notification runtime
// ---------------------------------------------------------------------------

struct NotificationRuntimeInner {
    db: Arc<Database>,
    clock: Arc<dyn crate::application::task_service::Clock>,
    router: NotificationRouter,
    sender: Mutex<Option<SyncSender<DesktopNotification>>>,
    stop: Arc<AtomicBool>,
    done: Mutex<Option<mpsc::Receiver<()>>>,
    join: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Clone)]
pub struct NotificationRuntime {
    inner: Arc<NotificationRuntimeInner>,
}

impl NotificationRuntime {
    fn new(
        db: Arc<Database>,
        clock: Arc<dyn crate::application::task_service::Clock>,
        sink: Arc<dyn DesktopNotificationSink>,
        router: NotificationRouter,
        queue_capacity: usize,
    ) -> Self {
        let adapter = WindowsNotificationAdapter::new(sink);
        let (sender, receiver) = mpsc::sync_channel::<DesktopNotification>(queue_capacity.max(1));
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let join = thread::Builder::new()
            .name("pm-notification".to_string())
            .spawn(move || {
                loop {
                    if worker_stop.load(Ordering::SeqCst) {
                        break;
                    }
                    match receiver.recv_timeout(StdDuration::from_millis(20)) {
                        Ok(notification) => {
                            if worker_stop.load(Ordering::SeqCst) {
                                break;
                            }
                            if let Err(error) = adapter.show(&notification) {
                                tracing::warn!(%error, "desktop notification delivery failed");
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => continue,
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
                let _ = done_tx.send(());
            })
            .expect("failed to start notification worker");
        Self {
            inner: Arc::new(NotificationRuntimeInner {
                db,
                clock,
                router,
                sender: Mutex::new(Some(sender)),
                stop,
                done: Mutex::new(Some(done_rx)),
                join: Mutex::new(Some(join)),
            }),
        }
    }

    fn format_ts(at: DateTime<Utc>) -> String {
        at.to_rfc3339_opts(SecondsFormat::Millis, true)
    }

    pub fn publish(
        &self,
        event: NotificationEvent,
    ) -> Result<NotificationDisposition, LifecycleError> {
        let now = self.inner.clock.now();
        let ts = Self::format_ts(now);
        let source_key = event.source.bucket_key();
        let route = event.activation.route();
        {
            let event = &event;
            let source_key = &source_key;
            let route = &route;
            self.inner.db.with_write_txn(|tx| {
                insert_activity_tx(
                    tx,
                    "notify",
                    &event.activation.entity_id,
                    "notification",
                    &event.title,
                    Some(&json!({
                        "level": event.level.as_str(),
                        "title": event.title,
                        "message": event.message,
                        "source": source_key,
                        "entityType": event.activation.entity_type.as_str(),
                        "entityId": event.activation.entity_id,
                        "runId": event.activation.run_id,
                        "route": route,
                        "activation": event.activation,
                    })),
                    &ts,
                )?;
                Ok(())
            })?;
        }
        // Dual-layer rate limiting, route matching, quiet hours and external
        // channel enqueueing live in NotificationRouter; source-level
        // suppression keeps the existing disposition contract.
        let outcome = self
            .inner
            .router
            .dispatch(&event, now)
            .map_err(|error| LifecycleError::new(error.to_string()))?;
        if outcome.source_suppressed {
            return Ok(NotificationDisposition::SuppressedRateLimit);
        }
        if !outcome.desktop {
            return Ok(NotificationDisposition::Delivered);
        }
        let sender = self
            .inner
            .sender
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let Some(sender) = sender else {
            return Ok(NotificationDisposition::QueueFull);
        };
        let notification = DesktopNotification::from_event(&event);
        match sender.try_send(notification) {
            Ok(()) => Ok(NotificationDisposition::Delivered),
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                Ok(NotificationDisposition::QueueFull)
            }
        }
    }

    fn shutdown(&self, timeout: StdDuration) -> bool {
        self.inner.stop.store(true, Ordering::SeqCst);
        let sender = self
            .inner
            .sender
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        drop(sender);
        let completed = match self
            .inner
            .done
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            Some(done) => !matches!(done.recv_timeout(timeout), Err(RecvTimeoutError::Timeout)),
            None => true,
        };
        if completed {
            if let Some(join) = self
                .inner
                .join
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
            {
                let _ = join.join();
            }
        } else {
            let _ = self
                .inner
                .join
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
        }
        let router_stopped = self.inner.router.shutdown(timeout);
        completed && router_stopped
    }
}

// ---------------------------------------------------------------------------
// Recovery / revalidation helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Clone, Copy)]
struct RecoveryCounts {
    repaired_executions: usize,
    repaired_attempts: usize,
    cancelled_queued_requests: usize,
    repaired_service_sessions: usize,
    cancelled_recovery_chains: usize,
}

fn format_ts(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn scalar_i64(db: &Database, sql: &str) -> Result<i64, DbError> {
    let rows = db.read_json(sql, &[])?;
    Ok(rows
        .first()
        .and_then(|row| row.values().next())
        .and_then(Value::as_i64)
        .unwrap_or(0))
}

fn recover_database(db: &Database, now: DateTime<Utc>) -> Result<RecoveryCounts, DbError> {
    let ts = format_ts(now);
    let pending_attempts = scalar_i64(
        db,
        "SELECT COUNT(*) AS n FROM attempts
         WHERE state IN ('created', 'starting', 'running', 'stopping')",
    )?;
    let pending_executions = scalar_i64(
        db,
        "SELECT COUNT(*) AS n FROM executions
         WHERE state IN ('starting', 'running', 'waiting_retry', 'stopping')",
    )?;
    let queued_requests = scalar_i64(
        db,
        "SELECT COUNT(*) AS n FROM task_requests WHERE status = 'queued'",
    )?;
    let live_sessions = scalar_i64(
        db,
        "SELECT COUNT(*) AS n FROM service_sessions
         WHERE state IN ('starting', 'ready', 'running_not_ready', 'waiting_restart', 'stopping')",
    )?;
    let waiting_chains = scalar_i64(
        db,
        "SELECT COUNT(*) AS n FROM recovery_chains WHERE state = 'waiting_restart'",
    )?;
    if pending_attempts == 0
        && pending_executions == 0
        && queued_requests == 0
        && live_sessions == 0
        && waiting_chains == 0
    {
        return Ok(RecoveryCounts::default());
    }
    db.with_write_txn(|tx| {
        let repaired_attempts = tx.execute(
            "UPDATE attempts
             SET state = 'interrupted', failure_reason = 'client_interrupted',
                 finished_at = ?1, updated_at = ?1
             WHERE state IN ('created', 'starting', 'running', 'stopping')",
            params![&ts],
        )?;
        let mut counts = RecoveryCounts {
            repaired_attempts,
            ..Default::default()
        };
        let executions: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, request_id FROM executions
                 WHERE state IN ('starting', 'running', 'waiting_retry', 'stopping')",
            )?;
            let mapped = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            mapped.collect::<Result<Vec<_>, _>>()?
        };
        for (execution_id, request_id) in executions {
            tx.execute(
                "UPDATE executions
                 SET state = 'interrupted', failure_reason = 'client_interrupted',
                     finished_at = ?2, next_retry_at = NULL, updated_at = ?2
                 WHERE id = ?1",
                params![&execution_id, &ts],
            )?;
            insert_activity_tx(
                tx,
                "execution",
                &execution_id,
                "execution_interrupted",
                "Execution interrupted by client restart",
                Some(&json!({
                    "requestId": request_id,
                    "reason": "client_interrupted"
                })),
                &ts,
            )?;
            counts.repaired_executions += 1;
        }
        let queued: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, registration_id FROM task_requests WHERE status = 'queued'",
            )?;
            let mapped = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            mapped.collect::<Result<Vec<_>, _>>()?
        };
        for (request_id, registration_id) in queued {
            tx.execute(
                "UPDATE task_requests
                 SET status = 'cancelled', reason = 'recovery', updated_at = ?2
                 WHERE id = ?1 AND status = 'queued'",
                params![&request_id, &ts],
            )?;
            insert_activity_tx(
                tx,
                "request",
                &request_id,
                "request_cancelled",
                "Queued request cancelled during recovery",
                Some(&json!({
                    "registrationId": registration_id,
                    "reason": "recovery"
                })),
                &ts,
            )?;
            counts.cancelled_queued_requests += 1;
        }
        let sessions: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, service_id FROM service_sessions
                 WHERE state IN ('starting', 'ready', 'running_not_ready', 'waiting_restart', 'stopping')",
            )?;
            let mapped = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            mapped.collect::<Result<Vec<_>, _>>()?
        };
        for (session_id, service_id) in sessions {
            tx.execute(
                "UPDATE service_sessions
                 SET state = 'stopped', finished_at = ?2, summary = 'client_interrupted',
                     pid = NULL, updated_at = ?2
                 WHERE id = ?1",
                params![&session_id, &ts],
            )?;
            insert_activity_tx(
                tx,
                "service",
                &service_id,
                "service_interrupted",
                "Service session interrupted by client restart",
                Some(&json!({
                    "sessionId": session_id,
                    "reason": "client_interrupted"
                })),
                &ts,
            )?;
            counts.repaired_service_sessions += 1;
        }
        let chains: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, service_id FROM recovery_chains WHERE state = 'waiting_restart'",
            )?;
            let mapped = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            mapped.collect::<Result<Vec<_>, _>>()?
        };
        for (chain_id, service_id) in chains {
            tx.execute(
                "UPDATE recovery_chains
                 SET state = 'cancelled', next_restart_at = NULL, updated_at = ?2
                 WHERE id = ?1",
                params![&chain_id, &ts],
            )?;
            insert_activity_tx(
                tx,
                "service",
                &service_id,
                "recovery_chain_cancelled",
                "Waiting recovery chain cancelled during recovery",
                Some(&json!({
                    "recoveryChainId": chain_id,
                    "reason": "recovery"
                })),
                &ts,
            )?;
            counts.cancelled_recovery_chains += 1;
        }
        Ok(counts)
    })
}

fn scrub_all_run_directories(data_dir: &Path) -> usize {
    let runs = data_dir.join("runs");
    let Ok(entries) = fs::read_dir(&runs) else {
        return 0;
    };
    let mut scrubbed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let _ = crate::application::task_service::scrub_and_remove_run_directory(&path);
            if path.exists() {
                let _ = fs::remove_dir_all(&path);
            }
            scrubbed += 1;
        }
    }
    scrubbed
}

fn revalidate_registrations(db: &Database) -> Result<RevalidationReport, LifecycleError> {
    let records = db.read_json(
        "SELECT id, manifest_id FROM registered_scripts
         WHERE removed_at IS NULL ORDER BY id",
        &[],
    )?;
    let service = RegistrationService::new(db);
    let mut report = RevalidationReport::default();
    for row in records {
        let id = row
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let manifest_id = row
            .get("manifest_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        report.checked += 1;
        match service.reload(&id, false) {
            Ok(_) => report.ok += 1,
            Err(error) => report.failed.push(RevalidationFailure {
                registration_id: id,
                manifest_id,
                message: error.message,
            }),
        }
    }
    Ok(report)
}

type AutoStartResult = (Vec<String>, Vec<(String, String)>);

fn auto_start_services(
    db: &Database,
    services: &ServiceService,
) -> Result<AutoStartResult, LifecycleError> {
    let rows = db.read_json(
        "SELECT r.id AS registration_id
         FROM registered_scripts r
         JOIN service_definitions d ON d.registration_id = r.id
         WHERE r.removed_at IS NULL AND r.kind = 'service'
           AND r.auto_start = 1 AND r.available = 1 AND r.trusted = 1
         ORDER BY r.id",
        &[],
    )?;
    let mut started = Vec::new();
    let mut failures = Vec::new();
    for row in rows {
        let registration_id = row
            .get("registration_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        match services.start(&registration_id, ServiceTrigger::AutoStart) {
            Ok(_) => started.push(registration_id),
            Err(error) => failures.push((registration_id, error.message)),
        }
    }
    Ok((started, failures))
}

// ---------------------------------------------------------------------------
// Background workers
// ---------------------------------------------------------------------------

struct BackgroundThread {
    stop: Arc<AtomicBool>,
    done: Mutex<Option<mpsc::Receiver<()>>>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl BackgroundThread {
    fn spawn(
        name: &str,
        interval: StdDuration,
        stop: Arc<AtomicBool>,
        mut work: impl FnMut() + Send + 'static,
    ) -> Self {
        let (done_tx, done_rx) = mpsc::channel();
        let thread_stop = stop.clone();
        let join = thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                while !thread_stop.load(Ordering::SeqCst) {
                    work();
                    let deadline = Instant::now() + interval;
                    while Instant::now() < deadline {
                        if thread_stop.load(Ordering::SeqCst) {
                            break;
                        }
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        thread::sleep(remaining.min(StdDuration::from_millis(10)));
                    }
                }
                let _ = done_tx.send(());
            })
            .expect("failed to start background lifecycle worker");
        Self {
            stop,
            done: Mutex::new(Some(done_rx)),
            join: Mutex::new(Some(join)),
        }
    }

    fn stop_and_join(&self, timeout: StdDuration) {
        self.stop.store(true, Ordering::SeqCst);
        let completed = match self
            .done
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            Some(done) => !matches!(done.recv_timeout(timeout), Err(RecvTimeoutError::Timeout)),
            None => true,
        };
        if completed {
            if let Some(join) = self
                .join
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
            {
                let _ = join.join();
            }
        } else {
            let _ = self
                .join
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
        }
    }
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
    pub fn start(
        config: LifecycleConfig,
        components: LifecycleComponents,
        activation: Option<NotificationActivation>,
    ) -> Result<StartupOutcome, LifecycleError> {
        // 1. Single-instance lock MUST precede database, scheduler and service
        //    startup (doc/02 §4).
        let primary = components
            .single_instance
            .try_acquire_primary()
            .map_err(LifecycleError::new)?;
        if !primary {
            let activation_forwarded = match &activation {
                Some(activation) => {
                    components
                        .single_instance
                        .forward_activation(activation)
                        .map_err(LifecycleError::new)?;
                    true
                }
                None => false,
            };
            return Ok(StartupOutcome::AlreadyRunning {
                activation_forwarded,
            });
        }

        let data_dir = config.data_dir.clone();
        fs::create_dir_all(&data_dir).map_err(|error| {
            LifecycleError::new(format!("cannot create data directory: {error}"))
        })?;
        let db = Arc::new(Database::open_file(&data_dir.join("app.db"))?);
        let now = components.clock.now();

        // 2. Repair interrupted records and scrub orphan contexts before any
        //    task/service runtime starts.
        let counts = recover_database(&db, now)?;
        let scrubbed_runs = scrub_all_run_directories(&data_dir);

        // 3. Re-read and revalidate every live registration.
        let revalidation = revalidate_registrations(&db)?;

        // 3b. Local AI gateway application layer (shares the injected offline
        //     transport/protector in tests; production defaults to WinHTTP and
        //     the secret-store DPAPI purpose).
        let ai_transport = components
            .ai_transport
            .clone()
            .or_else(|| components.notification_transport.clone())
            .unwrap_or_else(|| Arc::new(WinHttpTransport::new()));
        let ai_protector = components
            .ai_protector
            .clone()
            .or_else(|| components.notification_protector.clone())
            .unwrap_or_else(|| Arc::new(DpapiSecretProtector));
        let ai_gateway = AiGateway::with_options(
            db.clone(),
            components.clock.clone(),
            ai_transport,
            ai_protector,
            AiGatewayOptions::default(),
        );

        // 3c. Plugin action manager and media protocol (including the shared
        //     media token store) are created and owned by the lifecycle so
        //     IPC commands, URI scheme handlers and shutdown operate on the
        //     same instances without reverse registration.
        let plugin_actions = Arc::new(
            match components.plugin_action_executor.clone() {
                Some(executor) => PluginActionManager::with_executor(
                    db.clone(),
                    data_dir.clone(),
                    executor,
                    crate::application::plugins::DEFAULT_HOST_GATEWAY_PORT,
                ),
                None => PluginActionManager::new(db.clone(), data_dir.clone()),
            }
            .with_ai_gateway(ai_gateway.clone()),
        );
        if let Some(sink) = components.plugin_action_event_sink.clone() {
            plugin_actions.set_event_sink(sink);
        }
        let _ = plugin_actions.recover_interrupted_runs();
        let media_protocol = Arc::new(MediaProtocol::new(db.clone()));

        // 4. Construct services.
        let key_store = components.key_store.unwrap_or_else(|| {
            Arc::new(RequestKeyStore::dpapi(data_dir.join("request_dedup.key")))
        });
        let task_authorizer: Arc<dyn crate::application::task_service::TaskAuthorizer> =
            Arc::new(GatewayTaskAuthorizer::new(
                db.clone(),
                components.task_authorizer,
            ));
        let tasks = TaskService::with_components(
            db.clone(),
            &data_dir,
            key_store,
            TaskComponents::new()
                .with_clock(components.clock.clone())
                .with_authorizer(task_authorizer)
                .with_executor(components.task_executor)
                .with_ai_gateway(ai_gateway.clone()),
        );
        let services = ServiceService::new(
            db.clone(),
            &data_dir,
            ServiceComponents::new()
                .with_clock(Arc::new(TaskClockServiceAdapter(components.clock.clone())))
                .with_factory(components.service_factory)
                .with_ai_gateway(ai_gateway.clone()),
        );
        let capabilities = CapabilitiesService::new(
            db.clone(),
            components.clock.clone(),
            tasks.clone(),
            services.clone(),
            ai_gateway.clone(),
        );
        let gateway_http = GatewayHttpServer::new(
            capabilities.clone(),
            ai_gateway.clone(),
            components.clock.clone(),
        );

        // 5. Scheduler computes only future occurrences.
        let scheduler = Scheduler::new(db.clone(), tasks.clone(), components.clock.clone());
        let schedules_planned = scheduler
            .start()
            .map_err(|error| LifecycleError::new(format!("scheduler start failed: {error}")))?;

        // 6. Notifications runtime (Activity persistence + non-blocking queue)
        //    and multi-channel router (dual-layer limits, quiet hours, async
        //    external delivery records).
        let channel_protector = components
            .notification_protector
            .clone()
            .unwrap_or_else(|| Arc::new(DpapiProtector));
        let channel_transport = components
            .notification_transport
            .clone()
            .unwrap_or_else(|| Arc::new(WinHttpTransport::new()));
        let notification_router = NotificationRouter::with_options(
            db.clone(),
            components.clock.clone(),
            channel_transport,
            channel_protector,
            NotificationRouterOptions {
                source_rate_limit: config.notification_rate_limit,
                source_rate_window: config.notification_rate_window,
                target_rate_window: StdDuration::from_secs(60),
                queue_capacity: config.notification_queue_capacity,
            },
        );
        let notifications = NotificationRuntime::new(
            db.clone(),
            components.clock.clone(),
            components.notification_sink,
            notification_router.clone(),
            config.notification_queue_capacity,
        );
        {
            let runtime = notifications.clone();
            let sink: Arc<dyn GatewayNotificationSink> = Arc::new(move |event| {
                if let Err(error) = runtime.publish(event) {
                    tracing::error!(%error, "failed to publish AI gateway notification");
                }
            });
            ai_gateway.set_notification_sink(sink);
        }
        {
            let runtime = notifications.clone();
            services.add_notification_listener(Arc::new(move |request| {
                let level = match request.kind {
                    RecoveryNotificationKind::RecoveryCycleStarted => NotificationLevel::Warning,
                    RecoveryNotificationKind::FailureRetained => NotificationLevel::Warning,
                    RecoveryNotificationKind::RecoveryExhausted
                    | RecoveryNotificationKind::MergedFirstAndFinal => NotificationLevel::Error,
                };
                let event = NotificationEvent {
                    source: NotificationSource::Registration(request.registration_id.clone()),
                    level,
                    title: request.title.clone(),
                    message: request.message.clone(),
                    activation: NotificationActivation::service(
                        request.service_id.clone(),
                        Some(request.session_id.clone()),
                    ),
                };
                if let Err(error) = runtime.publish(event) {
                    tracing::error!(%error, "failed to publish service notification");
                }
            }));
        }

        // 7. Auto-start trusted services only, each with a fresh chain.
        let (auto_started_services, auto_start_failures) = auto_start_services(&db, &services)?;

        // 7b. Optional loopback gateway listener. Default settings keep it
        //     closed; explicit enabled/autoStart starts 127.0.0.1:<port> only.
        let gateway_settings = ai_gateway.get_gateway_settings().unwrap_or_default();
        if gateway_settings.enabled || gateway_settings.auto_start {
            if !gateway_settings.enabled {
                let _ = ai_gateway.update_gateway_settings(GatewaySettings {
                    enabled: true,
                    ..gateway_settings.clone()
                });
            }
            if let Err(error) = gateway_http.start(gateway_settings.port) {
                tracing::warn!(
                    %error,
                    port = gateway_settings.port,
                    "gateway loopback listener failed to start"
                );
            }
        }

        let startup_report = StartupReport {
            repaired_executions: counts.repaired_executions,
            repaired_attempts: counts.repaired_attempts,
            cancelled_queued_requests: counts.cancelled_queued_requests,
            repaired_service_sessions: counts.repaired_service_sessions,
            cancelled_recovery_chains: counts.cancelled_recovery_chains,
            scrubbed_runs,
            revalidation,
            schedules_planned,
            auto_started_services,
            auto_start_failures,
        };

        let lifecycle = Lifecycle {
            inner: Arc::new(LifecycleInner {
                db,
                tasks,
                services,
                scheduler,
                notifications,
                notification_router,
                ai_gateway,
                capabilities,
                gateway_http,
                single_instance: components.single_instance,
                clock: components.clock,
                data_dir,
                config,
                startup_report,
                shutting_down: AtomicBool::new(false),
                shutdown_lock: Mutex::new(()),
                shutdown_report: Mutex::new(None),
                navigation: Mutex::new(NavigationState {
                    last: None,
                    listeners: Vec::new(),
                    next_listener_id: 1,
                }),
                scheduler_thread: Mutex::new(None),
                activation_thread: Mutex::new(None),
                plugin_actions,
                media_protocol,
            }),
        };
        if let Some(activation) = activation {
            lifecycle.navigate_to(activation);
        }
        lifecycle.start_background_workers();
        lifecycle.poll_activations();
        Ok(StartupOutcome::Started(lifecycle))
    }

    fn start_background_workers(&self) {
        if self.inner.config.scheduler_auto_tick {
            let weak: Weak<LifecycleInner> = Arc::downgrade(&self.inner);
            let stop = Arc::new(AtomicBool::new(false));
            let thread = BackgroundThread::spawn(
                "pm-scheduler",
                self.inner.config.scheduler_interval,
                stop,
                move || {
                    if let Some(inner) = weak.upgrade() {
                        if !inner.shutting_down.load(Ordering::SeqCst) {
                            if let Err(error) = inner.scheduler.tick() {
                                tracing::warn!(%error, "scheduler tick failed");
                            }
                        }
                    }
                },
            );
            *self
                .inner
                .scheduler_thread
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(thread);
        }
        if self.inner.config.activation_auto_poll {
            let weak: Weak<LifecycleInner> = Arc::downgrade(&self.inner);
            let stop = Arc::new(AtomicBool::new(false));
            let thread = BackgroundThread::spawn(
                "pm-activation",
                self.inner.config.activation_poll_interval,
                stop,
                move || {
                    if let Some(inner) = weak.upgrade() {
                        if !inner.shutting_down.load(Ordering::SeqCst) {
                            inner.poll_activations();
                        }
                    }
                },
            );
            *self
                .inner
                .activation_thread
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(thread);
        }
    }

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

    fn navigate_to(&self, activation: NotificationActivation) -> NavigationTarget {
        let target: NavigationTarget = activation.into();
        let listeners = {
            let mut state = self
                .inner
                .navigation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.last = Some(target.clone());
            state
                .listeners
                .iter()
                .map(|(_, listener)| listener.clone())
                .collect::<Vec<_>>()
        };
        for listener in listeners {
            listener(&target);
        }
        target
    }

    pub fn handle_activation_argument(&self, argument: &str) -> Option<NavigationTarget> {
        let activation = NotificationActivation::from_argument(argument)?;
        Some(self.navigate_to(activation))
    }

    pub fn last_navigation(&self) -> Option<NavigationTarget> {
        self.inner
            .navigation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .last
            .clone()
    }

    pub fn add_navigation_listener(&self, listener: NavigationListener) -> u64 {
        let mut state = self
            .inner
            .navigation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let id = state.next_listener_id;
        state.next_listener_id += 1;
        state.listeners.push((id, listener));
        id
    }

    pub fn remove_navigation_listener(&self, id: u64) {
        let mut state = self
            .inner
            .navigation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state
            .listeners
            .retain(|(listener_id, _)| *listener_id != id);
    }

    pub fn poll_activations(&self) -> Vec<NavigationTarget> {
        let forwarded = self.inner.single_instance.take_forwarded_activations();
        let mut targets = Vec::new();
        for argument in forwarded {
            if let Some(target) = self.handle_activation_argument(&argument) {
                targets.push(target);
            }
        }
        targets
    }

    fn active_execution_count(&self) -> i64 {
        scalar_i64(
            &self.inner.db,
            "SELECT COUNT(*) AS n FROM executions
             WHERE state IN ('starting', 'running', 'waiting_retry', 'stopping')",
        )
        .unwrap_or(0)
    }

    fn live_service_session_count(&self) -> i64 {
        scalar_i64(
            &self.inner.db,
            "SELECT COUNT(*) AS n FROM service_sessions
             WHERE state IN ('starting', 'ready', 'running_not_ready', 'waiting_restart', 'stopping')",
        )
        .unwrap_or(0)
    }

    pub fn shutdown(&self) -> Result<ShutdownReport, LifecycleError> {
        let _guard = self
            .inner
            .shutdown_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.inner.shutting_down.load(Ordering::SeqCst) {
            return Ok(self
                .inner
                .shutdown_report
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
                .unwrap_or_default());
        }
        self.inner.shutting_down.store(true, Ordering::SeqCst);
        let started = Instant::now();

        // 1. Refuse new tasks/services (gates set above for services; task gate
        //    is set immediately below before stopping anything).
        // 1. Refuse new tasks/services (gates set above for services; task gate
        //    is set immediately below before stopping anything) and close the
        //    optional loopback gateway listener + bound subscriptions first.
        self.inner.gateway_http.shutdown();
        self.inner.tasks.begin_shutdown();
        self.inner.services.begin_shutdown();
        // Revoke every in-memory media token immediately on shutdown
        // (doc/02 §4, doc/03 §27) so no late media request can resolve while
        // draining.
        let _ = self.inner.media_protocol.revoke_all();
        // Stop plugin actions right after listeners close and before run
        // directories are scrubbed (doc/02 §9.2, §14.5).
        self.inner.plugin_actions.request_shutdown();

        // 3. Stop scheduler/activation workers before draining.
        if let Some(thread) = self
            .inner
            .scheduler_thread
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            thread.stop_and_join(StdDuration::from_millis(200));
        }
        if let Some(thread) = self
            .inner
            .activation_thread
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            thread.stop_and_join(StdDuration::from_millis(200));
        }

        let tasks_cancelled = self.active_execution_count() as usize;
        let services_stopped = self.live_service_session_count() as usize;

        // 4/5. Cancel queued/retry/task work and request service stops without
        //      blocking on any actor response.
        let _ = self.inner.tasks.stop_all_for_shutdown();
        self.inner.services.request_shutdown_stop();

        // 6. Wait within the global deadline.
        let deadline = started + self.inner.config.shutdown_deadline;
        let mut forced = false;
        loop {
            let tasks_active = self.active_execution_count();
            let services_active = self.live_service_session_count();
            let plugins_active = self.inner.plugin_actions.active_run_count();
            if tasks_active == 0 && services_active == 0 && plugins_active == 0 {
                break;
            }
            let now = Instant::now();
            if now >= deadline {
                forced = true;
                break;
            }
            let remaining = deadline.saturating_duration_since(now);
            thread::sleep(remaining.min(StdDuration::from_millis(10)));
        }

        // 7. Force termination after the deadline, then scrub contexts.
        if forced
            || self.active_execution_count() > 0
            || self.live_service_session_count() > 0
            || self.inner.plugin_actions.active_run_count() > 0
        {
            forced = true;
            self.inner.tasks.force_shutdown();
            self.inner.services.force_shutdown();
            self.inner.plugin_actions.force_shutdown();
            let cleanup_deadline = Instant::now() + StdDuration::from_millis(200);
            loop {
                if self.active_execution_count() == 0
                    && self.live_service_session_count() == 0
                    && self.inner.plugin_actions.active_run_count() == 0
                {
                    break;
                }
                if Instant::now() >= cleanup_deadline {
                    break;
                }
                thread::sleep(StdDuration::from_millis(5));
            }
        }
        let scrubbed_runs = scrub_all_run_directories(&self.inner.data_dir);

        // 8. Stop notification delivery queue (bounded), revoke every live
        //    run-scoped AI token and flush state.
        let revoked_tokens = self.inner.ai_gateway.revoke_all_run_tokens();
        let _ = revoked_tokens;
        let notifications_stopped = self
            .inner
            .notifications
            .shutdown(StdDuration::from_millis(300));

        let report = ShutdownReport {
            forced,
            tasks_cancelled,
            services_stopped,
            scrubbed_runs,
            duration: started.elapsed(),
            notifications_stopped,
        };
        *self
            .inner
            .shutdown_report
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(report.clone());
        Ok(report)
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

impl LifecycleInner {
    fn poll_activations(&self) -> Vec<NavigationTarget> {
        let forwarded = self.single_instance.take_forwarded_activations();
        let mut targets = Vec::new();
        for argument in forwarded {
            if let Some(activation) = NotificationActivation::from_argument(&argument) {
                let target: NavigationTarget = activation.into();
                let listeners = {
                    let mut state = self
                        .navigation
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    state.last = Some(target.clone());
                    state
                        .listeners
                        .iter()
                        .map(|(_, listener)| listener.clone())
                        .collect::<Vec<_>>()
                };
                for listener in listeners {
                    listener(&target);
                }
                targets.push(target);
            }
        }
        targets
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::registration_service::{
        RegisterRequest, RegistrationService, ServicePolicy, TaskPolicy,
    };
    use crate::application::request_repository::Principal;
    use crate::application::task_service::{
        AttemptJob, Clock, ExecutorError, ExecutorOutcome, RunControl, ScriptExecutor,
    };
    use crate::domain::schedule::ScheduleSpec;
    use crate::infrastructure::db::{Database, ReadRow};
    use crate::platform::windows::credentials::{
        CredentialError, RequestKeyStore, SecretProtector,
    };
    use crate::platform::windows::notifications::{
        DesktopNotification, DesktopNotificationSink, NotificationActivation, NotificationEvent,
        NotificationLevel, NotificationSource,
    };
    use crate::platform::windows::SingleInstance;
    use crate::runtime::process_supervisor::{CancelReason, StopMode};
    use crate::runtime::service_supervisor::{
        ServiceLaunchSpec, ServiceProcessFactory, ServiceProcessHandle, ServiceProcessObserver,
        ServiceProcessOutcome,
    };
    use chrono::{DateTime, Duration, Utc};
    use serde_json::Value;
    use std::collections::{HashMap, VecDeque};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration as StdDuration, Instant};
    use uuid::Uuid;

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

        fn advance_secs(&self, secs: i64) {
            *self.now.lock().unwrap() += Duration::seconds(secs);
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

    struct TempRoot {
        path: PathBuf,
    }

    impl TempRoot {
        fn new(label: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("pm-lifecycle-{label}-{}", Uuid::new_v4()));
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
                serde_json::json!({
                    "manifestVersion": 1,
                    "protocolVersion": "1.0",
                    "id": format!("pm.test.lifecycle.{label}"),
                    "name": "Lifecycle Task",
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
                serde_json::json!({
                    "manifestVersion": 1,
                    "protocolVersion": "1.0",
                    "id": format!("pm.test.lifecycle.{label}"),
                    "name": "Lifecycle Service",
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
            let root =
                std::env::temp_dir().join(format!("pm-lifecycle-pkg-{label}-{}", Uuid::new_v4()));
            fs::create_dir_all(&root).unwrap();
            fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
            fs::write(root.join("run.exe"), b"").unwrap();
            Self { root }
        }

        fn corrupt_manifest(&self) {
            fs::write(self.root.join("manifest.json"), b"{ not valid json").unwrap();
        }
    }

    impl Drop for TempPackage {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn task_policy(overlap_policy: &str, max_retries: u32, retry_interval: u64) -> TaskPolicy {
        TaskPolicy {
            timeout_seconds: None,
            max_retries,
            retry_interval_seconds: retry_interval,
            stop_grace_seconds: 5,
            overlap_policy: match overlap_policy {
                "queue_one" => crate::domain::types::OverlapPolicy::QueueOne,
                _ => crate::domain::types::OverlapPolicy::Skip,
            },
            max_parallel_executions: 4,
        }
    }

    fn register_task(db: &Database, pkg: &TempPackage, policy: TaskPolicy) -> (String, String) {
        let record = RegistrationService::new(db)
            .register(
                RegisterRequest::new(&pkg.root)
                    .with_trust_confirmed(true)
                    .with_task_policy(policy),
            )
            .unwrap();
        (
            record.id,
            record.task_definition_id.expect("task definition id"),
        )
    }

    fn register_service(db: &Database, pkg: &TempPackage, policy: ServicePolicy) -> String {
        RegistrationService::new(db)
            .register(
                RegisterRequest::new(&pkg.root)
                    .with_trust_confirmed(true)
                    .with_service_policy(policy),
            )
            .unwrap()
            .id
    }

    fn auto_start_service_policy() -> ServicePolicy {
        ServicePolicy {
            auto_start: true,
            ..ServicePolicy::default()
        }
    }

    fn rows(db: &Database, sql: &str) -> Vec<ReadRow> {
        db.read_json(sql, &[]).unwrap()
    }

    fn text(row: &ReadRow, key: &str) -> String {
        row.get(key)
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("missing text column {key} in {row:?}"))
            .to_string()
    }

    fn activity_kinds(db: &Database) -> Vec<String> {
        rows(db, "SELECT kind FROM activities ORDER BY id")
            .into_iter()
            .map(|row| text(&row, "kind"))
            .collect()
    }

    fn count(db: &Database, table: &str) -> i64 {
        rows(db, &format!("SELECT COUNT(*) AS n FROM {table}"))[0]["n"]
            .as_i64()
            .unwrap()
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

    #[derive(Default)]
    struct InstanceBus {
        claimed: AtomicBool,
        forwarded: Mutex<Vec<String>>,
        pending: Mutex<VecDeque<String>>,
    }

    struct FakeSingleInstance {
        bus: Arc<InstanceBus>,
    }

    impl FakeSingleInstance {
        fn new(bus: Arc<InstanceBus>) -> Self {
            Self { bus }
        }
    }

    impl SingleInstance for FakeSingleInstance {
        fn try_acquire_primary(&self) -> Result<bool, String> {
            Ok(!self.bus.claimed.swap(true, Ordering::SeqCst))
        }

        fn forward_activation(&self, activation: &NotificationActivation) -> Result<(), String> {
            let argument = activation.to_argument();
            self.bus.forwarded.lock().unwrap().push(argument.clone());
            self.bus.pending.lock().unwrap().push_back(argument);
            Ok(())
        }

        fn take_forwarded_activations(&self) -> Vec<String> {
            self.bus
                .pending
                .lock()
                .unwrap()
                .drain(..)
                .collect::<Vec<_>>()
        }
    }

    struct FakeSink {
        shown: Mutex<Vec<DesktopNotification>>,
        gate: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
    }

    impl FakeSink {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                shown: Mutex::new(Vec::new()),
                gate: Mutex::new(None),
            })
        }

        fn install_gate(&self) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
            let (entered_tx, entered_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            *self.gate.lock().unwrap() = Some((entered_tx, release_rx));
            (entered_rx, release_tx)
        }

        fn shown(&self) -> Vec<DesktopNotification> {
            self.shown.lock().unwrap().clone()
        }
    }

    impl DesktopNotificationSink for FakeSink {
        fn show(&self, notification: &DesktopNotification) -> Result<(), String> {
            let gate = self.gate.lock().unwrap().take();
            if let Some((entered, release)) = gate {
                let _ = entered.send(());
                let _ = release.recv();
            }
            self.shown.lock().unwrap().push(notification.clone());
            Ok(())
        }
    }

    type TerminateBarrier = Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>;

    #[derive(Clone)]
    struct FakeServiceProcessShared {
        pid: u32,
        spec: ServiceLaunchSpec,
        observer: ServiceProcessObserver,
        state: Arc<Mutex<FakeServiceProcessState>>,
        finish_barrier: Arc<Mutex<TerminateBarrier>>,
    }

    struct FakeServiceProcessState {
        exited: bool,
        exit_code: i64,
        forced: bool,
        cancel_reasons: Vec<CancelReason>,
    }

    struct FakeServiceProcess {
        shared: FakeServiceProcessShared,
    }

    impl ServiceProcessHandle for FakeServiceProcess {
        fn pid(&self) -> u32 {
            self.shared.pid
        }

        fn wait_for_exit(&mut self, _timeout: StdDuration) -> Result<Option<i64>, String> {
            let state = self.shared.state.lock().unwrap();
            Ok(state.exited.then_some(state.exit_code))
        }

        fn request_cancel(&mut self, reason: CancelReason) -> Result<(), String> {
            let mut state = self.shared.state.lock().unwrap();
            state.cancel_reasons.push(reason);
            if !state.exited {
                state.exited = true;
                state.exit_code = 0;
            }
            Ok(())
        }

        fn finish(&mut self) -> Result<ServiceProcessOutcome, String> {
            let gate = self.shared.finish_barrier.lock().unwrap().take();
            if let Some((entered, release)) = gate {
                let _ = entered.send(());
                let _ = release.recv();
            }
            let mut state = self.shared.state.lock().unwrap();
            if !state.exited {
                state.exited = true;
                state.exit_code = 0;
                state.forced = true;
            }
            Ok(ServiceProcessOutcome {
                exit_code: state.exit_code,
                stop_mode: if state.forced {
                    Some(StopMode::Terminated)
                } else {
                    Some(StopMode::Graceful)
                },
                logging_degraded: false,
                log_truncated: false,
            })
        }

        fn force_terminate(&mut self) -> Result<ServiceProcessOutcome, String> {
            let gate = self.shared.finish_barrier.lock().unwrap().take();
            if let Some((entered, release)) = gate {
                let _ = entered.send(());
                let _ = release.recv();
            }
            let mut state = self.shared.state.lock().unwrap();
            if !state.exited {
                state.exited = true;
                state.exit_code = 0xC000_013A;
                state.forced = true;
            }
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

        fn process_for_session(&self, session_id: &str) -> FakeServiceProcessShared {
            self.processes
                .lock()
                .unwrap()
                .iter()
                .find(|process| process.spec.session_id == session_id)
                .cloned()
                .expect("fake service process for session")
        }
    }

    impl ServiceProcessFactory for FakeServiceFactory {
        fn launch(
            &self,
            spec: ServiceLaunchSpec,
            observer: ServiceProcessObserver,
        ) -> Result<Box<dyn ServiceProcessHandle>, String> {
            let pid = self.next_pid.fetch_add(1, Ordering::SeqCst);
            let shared = FakeServiceProcessShared {
                pid,
                spec,
                observer,
                state: Arc::new(Mutex::new(FakeServiceProcessState {
                    exited: false,
                    exit_code: 0,
                    forced: false,
                    cancel_reasons: Vec::new(),
                })),
                finish_barrier: Arc::new(Mutex::new(None)),
            };
            self.processes.lock().unwrap().push(shared.clone());
            Ok(Box::new(FakeServiceProcess { shared }))
        }
    }

    enum TaskBehavior {
        ImmediateSuccess,
        ImmediateFailure,
        WaitCancel {
            started: mpsc::Sender<()>,
        },
        BlockIgnoreCancel {
            started: mpsc::Sender<()>,
            release: Mutex<mpsc::Receiver<()>>,
        },
    }

    struct ScriptedExecutor {
        behaviors: Mutex<HashMap<String, TaskBehavior>>,
    }

    impl ScriptedExecutor {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                behaviors: Mutex::new(HashMap::new()),
            })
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
            let behavior = self.behaviors.lock().unwrap().remove(&job.task_id);
            on_started();
            match behavior {
                Some(TaskBehavior::ImmediateSuccess) | None => {
                    Ok(ExecutorOutcome::Exited { exit_code: 0 })
                }
                Some(TaskBehavior::ImmediateFailure) => {
                    Ok(ExecutorOutcome::Exited { exit_code: 1 })
                }
                Some(TaskBehavior::WaitCancel { started }) => {
                    let _ = started.send(());
                    loop {
                        if control.cancel_reason().is_some() {
                            return Ok(ExecutorOutcome::Exited { exit_code: 0 });
                        }
                        std::thread::sleep(StdDuration::from_millis(5));
                    }
                }
                Some(TaskBehavior::BlockIgnoreCancel { started, release }) => {
                    let _ = started.send(());
                    let _ = release
                        .lock()
                        .unwrap()
                        .recv_timeout(StdDuration::from_secs(10));
                    Ok(ExecutorOutcome::Exited { exit_code: 0 })
                }
            }
        }
    }

    fn components(
        clock: Arc<TestClock>,
        single_instance: Arc<dyn SingleInstance>,
        sink: Arc<FakeSink>,
        executor: Arc<ScriptedExecutor>,
        factory: Arc<FakeServiceFactory>,
        data_dir: &Path,
    ) -> LifecycleComponents {
        LifecycleComponents::production(data_dir)
            .with_clock(clock)
            .with_single_instance(single_instance)
            .with_notification_sink(sink)
            .with_task_executor(executor)
            .with_service_factory(factory)
            .with_key_store(Arc::new(RequestKeyStore::with_protector(
                data_dir.join("request_dedup.key"),
                Arc::new(PlainProtector),
            )))
    }

    fn quiet_config(data_dir: &Path) -> LifecycleConfig {
        LifecycleConfig::new(data_dir)
            .with_scheduler_auto_tick(false)
            .with_activation_auto_poll(false)
    }

    // -- Single instance & activation ---------------------------------------

    #[test]
    fn single_instance_is_checked_before_database_open_and_forwards_activation() {
        let root = TempRoot::new("single-instance");
        let data_dir = root.data_dir();
        let bus = Arc::new(InstanceBus::default());
        let clock = Arc::new(TestClock::new(t0()));
        let sink = FakeSink::new();
        let executor = ScriptedExecutor::new();
        let factory = FakeServiceFactory::new();
        let primary_components = components(
            clock.clone(),
            Arc::new(FakeSingleInstance::new(bus.clone())),
            sink.clone(),
            executor.clone(),
            factory.clone(),
            &data_dir,
        );
        let primary = Lifecycle::start(quiet_config(&data_dir), primary_components, None).unwrap();
        let lifecycle = match primary {
            StartupOutcome::Started(lifecycle) => lifecycle,
            other => panic!("expected primary start, got {other:?}"),
        };

        let secondary_root = TempRoot::new("single-instance-secondary");
        let secondary_dir = secondary_root.data_dir();
        let activation = NotificationActivation::task("exec-42", Some("run-42".to_string()));
        let secondary_components = components(
            clock.clone(),
            Arc::new(FakeSingleInstance::new(bus.clone())),
            sink.clone(),
            executor.clone(),
            factory.clone(),
            &secondary_dir,
        );
        let outcome = Lifecycle::start(
            quiet_config(&secondary_dir),
            secondary_components,
            Some(activation.clone()),
        )
        .unwrap();
        match outcome {
            StartupOutcome::AlreadyRunning {
                activation_forwarded,
            } => assert!(activation_forwarded),
            other => panic!("expected secondary instance outcome, got {other:?}"),
        }
        assert!(
            !secondary_dir.exists(),
            "secondary instance must not open the database or initialize startup state"
        );
        assert_eq!(
            bus.forwarded.lock().unwrap().as_slice(),
            &[activation.to_argument()]
        );

        let targets = lifecycle.poll_activations();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].route, "/tasks/exec-42");
        assert_eq!(lifecycle.last_navigation().unwrap().activation, activation);
        lifecycle.shutdown().unwrap();
    }

    // -- Startup recovery ----------------------------------------------------

    #[test]
    fn startup_repairs_interrupted_tasks_services_queues_and_scrubs_contexts() {
        let root = TempRoot::new("recovery");
        let data_dir = root.data_dir();
        fs::create_dir_all(&data_dir).unwrap();
        let task_pkg = TempPackage::task("recovery-task");
        let service_pkg = TempPackage::service("recovery-service");
        let (task_registration, task_id, service_def_id);
        {
            let db = Database::open_file(&data_dir.join("app.db")).unwrap();
            let (reg, def) = register_task(&db, &task_pkg, task_policy("queue_one", 0, 30));
            task_registration = reg;
            task_id = def;
            register_service(&db, &service_pkg, ServicePolicy::default());
            service_def_id = rows(&db, "SELECT id FROM service_definitions LIMIT 1")[0]["id"]
                .as_str()
                .unwrap()
                .to_string();
        }
        // Build the interrupted fixture in one write transaction.
        {
            let db = Database::open_file(&data_dir.join("app.db")).unwrap();
            let now = "2026-01-01T00:00:00.000Z";
            db.with_write_txn(|tx| {
                // queued request
                tx.execute(
                    "INSERT INTO task_requests
                         (id, registration_id, trigger_type, principal_type, principal_id,
                          package_generation, scheduled_at, inputs_digest, outcome, status,
                          reason, execution_id, created_at, updated_at)
                     VALUES ('req-queued', ?1, 'manual', 'user', 'alice', 1, NULL, NULL,
                             'queued', 'queued', NULL, NULL, ?2, ?2)",
                    rusqlite::params![task_registration, now],
                )?;
                // running execution + starting attempt + request link
                tx.execute(
                    "INSERT INTO task_requests
                         (id, registration_id, trigger_type, principal_type, principal_id,
                          package_generation, scheduled_at, inputs_digest, outcome, status,
                          reason, execution_id, created_at, updated_at)
                     VALUES ('req-run', ?1, 'manual', 'user', 'alice', 1, NULL, NULL,
                             'started', 'started', NULL, NULL, ?2, ?2)",
                    rusqlite::params![task_registration, now],
                )?;
                tx.execute(
                    "INSERT INTO executions
                         (id, task_id, request_id, state, attempt_count, started_at,
                          finished_at, next_retry_at, exit_code, failure_reason, summary,
                          created_at, updated_at)
                     VALUES ('exec-run', ?1, 'req-run', 'running', 1, ?2, NULL, NULL,
                             NULL, NULL, NULL, ?2, ?2)",
                    rusqlite::params![task_id, now],
                )?;
                tx.execute(
                    "UPDATE task_requests SET execution_id = 'exec-run' WHERE id = 'req-run'",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO attempts
                         (id, execution_id, attempt_no, state, exit_code, failure_reason,
                          started_at, finished_at, log_path, summary, created_at, updated_at)
                     VALUES ('attempt-1', 'exec-run', 1, 'running', NULL, NULL, ?1,
                             NULL, NULL, NULL, ?1, ?1)",
                    rusqlite::params![now],
                )?;
                // waiting retry execution
                tx.execute(
                    "INSERT INTO task_requests
                         (id, registration_id, trigger_type, principal_type, principal_id,
                          package_generation, scheduled_at, inputs_digest, outcome, status,
                          reason, execution_id, created_at, updated_at)
                     VALUES ('req-retry', ?1, 'manual', 'user', 'alice', 1, NULL, NULL,
                             'started', 'started', NULL, NULL, ?2, ?2)",
                    rusqlite::params![task_registration, now],
                )?;
                tx.execute(
                    "INSERT INTO executions
                         (id, task_id, request_id, state, attempt_count, started_at,
                          finished_at, next_retry_at, exit_code, failure_reason, summary,
                          created_at, updated_at)
                     VALUES ('exec-retry', ?1, 'req-retry', 'waiting_retry', 1, ?2, NULL,
                             '2026-01-01T00:01:00.000Z', 1, 'non_zero_exit', NULL, ?2, ?2)",
                    rusqlite::params![task_id, now],
                )?;
                tx.execute(
                    "UPDATE task_requests SET execution_id = 'exec-retry'
                     WHERE id = 'req-retry'",
                    [],
                )?;
                // waiting_restart service session + chain
                tx.execute(
                    "INSERT INTO recovery_chains
                         (id, service_id, restart_attempt, restart_budget_used,
                          next_restart_at, state, created_at, updated_at)
                     VALUES ('chain-wait', ?1, 1, 1, '2026-01-01T00:05:00.000Z',
                             'waiting_restart', ?2, ?2)",
                    rusqlite::params![service_def_id, now],
                )?;
                tx.execute(
                    "INSERT INTO service_sessions
                         (id, service_id, recovery_chain_id, trigger_type, caller_id, state,
                          pid, started_at, ready_at, finished_at, exit_code,
                          ready_addresses_json, log_path, summary, created_at, updated_at)
                     VALUES ('sess-wait', ?1, 'chain-wait', 'manual', NULL, 'waiting_restart',
                             999, ?2, NULL, NULL, 1, NULL, NULL, NULL, ?2, ?2)",
                    rusqlite::params![service_def_id, now],
                )?;
                Ok(())
            })
            .unwrap();
        }
        // Run directories with context files (active + orphan).
        for id in ["exec-run", "exec-retry", "orphan"] {
            let run_dir = data_dir.join("runs").join(id);
            fs::create_dir_all(&run_dir).unwrap();
            fs::write(run_dir.join("context.json"), b"secret-context-bytes").unwrap();
        }

        let clock = Arc::new(TestClock::new(t0()));
        let sink = FakeSink::new();
        let executor = ScriptedExecutor::new();
        let factory = FakeServiceFactory::new();
        let bus = Arc::new(InstanceBus::default());
        let comps = components(
            clock.clone(),
            Arc::new(FakeSingleInstance::new(bus)),
            sink,
            executor,
            factory,
            &data_dir,
        );
        let outcome = Lifecycle::start(quiet_config(&data_dir), comps, None).unwrap();
        let lifecycle = match outcome {
            StartupOutcome::Started(lifecycle) => lifecycle,
            other => panic!("expected started, got {other:?}"),
        };
        let report = lifecycle.startup_report();
        assert_eq!(report.repaired_executions, 2);
        assert_eq!(report.repaired_attempts, 1);
        assert_eq!(report.cancelled_queued_requests, 1);
        assert_eq!(report.repaired_service_sessions, 1);
        assert_eq!(report.cancelled_recovery_chains, 1);
        assert_eq!(report.scrubbed_runs, 3);

        let db = lifecycle.database();
        let executions = rows(&db, "SELECT * FROM executions ORDER BY id");
        for row in &executions {
            assert_eq!(text(row, "state"), "interrupted");
            assert_eq!(text(row, "failure_reason"), "client_interrupted");
            assert!(row["finished_at"].as_str().is_some());
            assert!(row["next_retry_at"].is_null());
        }
        let attempts = rows(&db, "SELECT * FROM attempts");
        assert_eq!(text(&attempts[0], "state"), "interrupted");
        assert_eq!(text(&attempts[0], "failure_reason"), "client_interrupted");
        assert!(attempts[0]["finished_at"].as_str().is_some());
        let queued = rows(&db, "SELECT * FROM task_requests WHERE id = 'req-queued'");
        assert_eq!(text(&queued[0], "status"), "cancelled");
        assert_eq!(text(&queued[0], "reason"), "recovery");
        assert_eq!(text(&queued[0], "outcome"), "queued");
        assert!(queued[0]["execution_id"].is_null());
        let sessions = rows(&db, "SELECT * FROM service_sessions");
        assert_eq!(text(&sessions[0], "state"), "stopped");
        assert_eq!(text(&sessions[0], "summary"), "client_interrupted");
        assert!(sessions[0]["finished_at"].as_str().is_some());
        let chains = rows(&db, "SELECT * FROM recovery_chains");
        assert_eq!(text(&chains[0], "state"), "cancelled");
        assert!(chains[0]["next_restart_at"].is_null());
        let kinds = activity_kinds(&db);
        assert!(kinds.contains(&"execution_interrupted".to_string()));
        assert!(kinds.contains(&"request_cancelled".to_string()));
        assert!(kinds.contains(&"service_interrupted".to_string()));
        assert!(kinds.contains(&"recovery_chain_cancelled".to_string()));
        for id in ["exec-run", "exec-retry", "orphan"] {
            assert!(
                !data_dir.join("runs").join(id).exists(),
                "run directory {id} must be scrubbed"
            );
        }
        assert_eq!(count(&db, "service_sessions"), 1);
        // service_id is preserved in the interrupted session row
        assert_eq!(text(&sessions[0], "service_id"), service_def_id);
        lifecycle.shutdown().unwrap();
    }

    // -- Revalidation, auto-start and scheduler ------------------------------

    #[test]
    fn startup_revalidates_packages_and_auto_starts_only_trusted_services() {
        let root = TempRoot::new("revalidate");
        let data_dir = root.data_dir();
        fs::create_dir_all(&data_dir).unwrap();
        let valid_pkg = TempPackage::service("auto-valid");
        let invalid_pkg = TempPackage::service("auto-invalid");
        let valid_id;
        let invalid_id;
        {
            let db = Database::open_file(&data_dir.join("app.db")).unwrap();
            valid_id = register_service(&db, &valid_pkg, auto_start_service_policy());
            invalid_id = register_service(&db, &invalid_pkg, auto_start_service_policy());
        }
        invalid_pkg.corrupt_manifest();

        let clock = Arc::new(TestClock::new(t0()));
        let sink = FakeSink::new();
        let executor = ScriptedExecutor::new();
        let factory = FakeServiceFactory::new();
        let bus = Arc::new(InstanceBus::default());
        let comps = components(
            clock.clone(),
            Arc::new(FakeSingleInstance::new(bus)),
            sink,
            executor,
            factory.clone(),
            &data_dir,
        );
        let outcome = Lifecycle::start(quiet_config(&data_dir), comps, None).unwrap();
        let lifecycle = match outcome {
            StartupOutcome::Started(lifecycle) => lifecycle,
            other => panic!("expected started, got {other:?}"),
        };
        let report = lifecycle.startup_report();
        assert_eq!(report.revalidation.checked, 2);
        assert_eq!(report.revalidation.ok, 1);
        assert_eq!(report.revalidation.failed.len(), 1);
        assert_eq!(report.revalidation.failed[0].registration_id, invalid_id);
        assert_eq!(report.auto_started_services, vec![valid_id.clone()]);
        assert!(report.auto_start_failures.is_empty());

        let db = lifecycle.database();
        let invalid_row = rows(
            &db,
            &format!("SELECT available FROM registered_scripts WHERE id = '{invalid_id}'"),
        );
        assert_eq!(invalid_row[0]["available"].as_i64(), Some(0));
        assert!(activity_kinds(&db).contains(&"registration_validation_failed".to_string()));
        let sessions = rows(&db, "SELECT * FROM service_sessions ORDER BY rowid");
        assert_eq!(sessions.len(), 1);
        assert_eq!(text(&sessions[0], "trigger_type"), "auto-start");
        assert_eq!(text(&sessions[0], "state"), "starting");
        let chain = rows(&db, "SELECT * FROM recovery_chains");
        assert_eq!(chain.len(), 1);
        assert_eq!(text(&chain[0], "state"), "active");
        assert_eq!(chain[0]["restart_attempt"].as_i64(), Some(0));
        assert_eq!(factory.processes.lock().unwrap().len(), 1);
        lifecycle.shutdown().unwrap();
    }

    #[test]
    fn scheduler_computes_only_future_ticks_and_fires_after_clock_advance() {
        let root = TempRoot::new("schedule");
        let data_dir = root.data_dir();
        fs::create_dir_all(&data_dir).unwrap();
        let task_pkg = TempPackage::task("scheduled");
        let task_registration;
        let task_id;
        {
            let db = Database::open_file(&data_dir.join("app.db")).unwrap();
            let (reg, def) = register_task(&db, &task_pkg, task_policy("skip", 0, 30));
            task_registration = reg;
            task_id = def;
            let spec = ScheduleSpec::Interval {
                anchor_at: t0(),
                period_secs: 3600,
            };
            let spec_json = serde_json::to_string(&spec).unwrap();
            db.with_write_txn(|tx| {
                tx.execute(
                    "INSERT INTO schedules
                         (id, task_id, spec_json, enabled, last_occurrence_utc,
                          next_occurrence_utc, last_scheduled_at, created_at, updated_at)
                     VALUES ('sched-1', ?1, ?2, 1, NULL, '2025-12-31T00:00:00.000Z',
                             NULL, ?3, ?3)",
                    rusqlite::params![task_id, spec_json, "2026-01-01T00:00:00.000Z"],
                )?;
                Ok(())
            })
            .unwrap();
        }
        let clock = Arc::new(TestClock::new(t0()));
        let sink = FakeSink::new();
        let executor = ScriptedExecutor::new();
        let factory = FakeServiceFactory::new();
        let bus = Arc::new(InstanceBus::default());
        let comps = components(
            clock.clone(),
            Arc::new(FakeSingleInstance::new(bus)),
            sink,
            executor.clone(),
            factory,
            &data_dir,
        );
        let outcome = Lifecycle::start(quiet_config(&data_dir), comps, None).unwrap();
        let lifecycle = match outcome {
            StartupOutcome::Started(lifecycle) => lifecycle,
            other => panic!("expected started, got {other:?}"),
        };
        assert_eq!(lifecycle.startup_report().schedules_planned, 1);
        let db = lifecycle.database();
        let schedule = rows(&db, "SELECT * FROM schedules WHERE id = 'sched-1'");
        assert_eq!(
            text(&schedule[0], "next_occurrence_utc"),
            "2026-01-01T01:00:00.000Z",
            "startup must compute the next strictly future occurrence"
        );
        let report = lifecycle.run_scheduler_tick().unwrap();
        assert_eq!(report.fired, 0, "a missed past occurrence must not fire");
        assert_eq!(count(&db, "task_requests"), 0);

        clock.advance_secs(3600);
        let report = lifecycle.run_scheduler_tick().unwrap();
        assert_eq!(report.fired, 1);
        let _ = task_registration;
        let requests = rows(&db, "SELECT * FROM task_requests ORDER BY rowid");
        assert_eq!(requests.len(), 1);
        assert_eq!(text(&requests[0], "trigger_type"), "schedule");
        assert_eq!(
            text(&requests[0], "scheduled_at"),
            "2026-01-01T01:00:00.000Z"
        );
        assert!(!rows(&db, "SELECT * FROM executions").is_empty());
        let _ = task_id;
        lifecycle.shutdown().unwrap();
    }

    // -- Notifications -------------------------------------------------------

    fn notification_event(source: &str, entity_id: &str) -> NotificationEvent {
        NotificationEvent {
            source: NotificationSource::Registration(source.to_string()),
            level: NotificationLevel::Warning,
            title: format!("title-{entity_id}"),
            message: format!("message-{entity_id}"),
            activation: NotificationActivation::task(entity_id, Some("run-1".to_string())),
        }
    }

    #[test]
    fn notify_persists_activity_and_rate_limits_each_source_without_losing_history() {
        let root = TempRoot::new("notify-limit");
        let data_dir = root.data_dir();
        let clock = Arc::new(TestClock::new(t0()));
        let sink = FakeSink::new();
        let executor = ScriptedExecutor::new();
        let factory = FakeServiceFactory::new();
        let bus = Arc::new(InstanceBus::default());
        let comps = components(
            clock.clone(),
            Arc::new(FakeSingleInstance::new(bus)),
            sink.clone(),
            executor,
            factory,
            &data_dir,
        );
        let config =
            quiet_config(&data_dir).with_notification_rate_limit(5, StdDuration::from_secs(60));
        let outcome = Lifecycle::start(config, comps, None).unwrap();
        let lifecycle = match outcome {
            StartupOutcome::Started(lifecycle) => lifecycle,
            other => panic!("expected started, got {other:?}"),
        };
        for index in 0..7 {
            let disposition = lifecycle
                .publish_notification(notification_event("reg-a", &format!("exec-{index}")))
                .unwrap();
            if index < 5 {
                assert_eq!(disposition, NotificationDisposition::Delivered);
            } else {
                assert_eq!(disposition, NotificationDisposition::SuppressedRateLimit);
            }
        }
        wait_until("five delivered notifications", || {
            (sink.shown().len() == 5).then_some(())
        });
        let db = lifecycle.database();
        let activities = rows(&db, "SELECT * FROM activities WHERE entity_type = 'notify'");
        assert_eq!(
            activities.len(),
            7,
            "rate limit must not drop Activity rows"
        );
        assert_eq!(sink.shown().len(), 5);

        // Independent buckets for other sources.
        assert_eq!(
            lifecycle
                .publish_notification(notification_event("reg-b", "exec-b"))
                .unwrap(),
            NotificationDisposition::Delivered
        );
        wait_until("source b delivered", || {
            (sink.shown().len() == 6).then_some(())
        });

        // Sliding window re-opens after 60 seconds.
        clock.advance_secs(61);
        assert_eq!(
            lifecycle
                .publish_notification(notification_event("reg-a", "exec-late"))
                .unwrap(),
            NotificationDisposition::Delivered
        );
        wait_until("late notification delivered", || {
            (sink.shown().len() == 7).then_some(())
        });
        assert_eq!(
            rows(&db, "SELECT * FROM activities WHERE entity_type = 'notify'").len(),
            9
        );
        lifecycle.shutdown().unwrap();
    }

    #[test]
    fn notification_delivery_is_non_blocking_and_click_routes_navigation() {
        let root = TempRoot::new("notify-nonblocking");
        let data_dir = root.data_dir();
        let clock = Arc::new(TestClock::new(t0()));
        let sink = FakeSink::new();
        let executor = ScriptedExecutor::new();
        let factory = FakeServiceFactory::new();
        let bus = Arc::new(InstanceBus::default());
        let comps = components(
            clock,
            Arc::new(FakeSingleInstance::new(bus)),
            sink.clone(),
            executor,
            factory,
            &data_dir,
        );
        let outcome = Lifecycle::start(quiet_config(&data_dir), comps, None).unwrap();
        let lifecycle = match outcome {
            StartupOutcome::Started(lifecycle) => lifecycle,
            other => panic!("expected started, got {other:?}"),
        };
        let (entered_rx, release_tx) = sink.install_gate();
        assert_eq!(
            lifecycle
                .publish_notification(notification_event("reg-a", "exec-slow"))
                .unwrap(),
            NotificationDisposition::Delivered
        );
        entered_rx
            .recv_timeout(StdDuration::from_secs(2))
            .expect("worker blocked in sink");
        let started = Instant::now();
        assert_eq!(
            lifecycle
                .publish_notification(notification_event("reg-a", "exec-fast"))
                .unwrap(),
            NotificationDisposition::Delivered
        );
        assert!(
            started.elapsed() < StdDuration::from_millis(300),
            "dispatch must not block on the sink; took {:?}",
            started.elapsed()
        );
        let db = lifecycle.database();
        assert_eq!(
            rows(&db, "SELECT * FROM activities WHERE entity_type = 'notify'").len(),
            2,
            "Activity commits before/independent of slow delivery"
        );
        release_tx.send(()).unwrap();
        wait_until("both delivered", || (sink.shown().len() == 2).then_some(()));
        let shown = sink.shown();
        let argument = shown[0].activation_argument();
        let target = lifecycle
            .handle_activation_argument(&argument)
            .expect("click argument parses");
        assert_eq!(target.route, "/tasks/exec-slow");
        assert_eq!(
            lifecycle.last_navigation().unwrap().route,
            "/tasks/exec-slow"
        );
        let gateway = NotificationActivation::gateway();
        let target = lifecycle
            .handle_activation_argument(&gateway.to_argument())
            .expect("gateway activation");
        assert_eq!(target.route, "/gateway");
        lifecycle.shutdown().unwrap();
    }

    // -- Shutdown ------------------------------------------------------------

    #[test]
    fn shutdown_refuses_new_tasks_stops_scheduler_cancels_queue_and_waiting_retry() {
        let root = TempRoot::new("shutdown");
        let data_dir = root.data_dir();
        fs::create_dir_all(&data_dir).unwrap();
        let task_a_pkg = TempPackage::task("shutdown-running");
        let task_b_pkg = TempPackage::task("shutdown-retry");
        let reg_a;
        let task_a;
        let reg_b;
        let task_b;
        {
            let db = Database::open_file(&data_dir.join("app.db")).unwrap();
            let (reg, id) = register_task(&db, &task_a_pkg, task_policy("queue_one", 0, 30));
            reg_a = reg;
            task_a = id;
            let (reg, id) = register_task(&db, &task_b_pkg, task_policy("skip", 1, 60));
            reg_b = reg;
            task_b = id;
        }
        let clock = Arc::new(TestClock::new(t0()));
        let sink = FakeSink::new();
        let executor = ScriptedExecutor::new();
        let (a_started_tx, a_started_rx) = mpsc::channel();
        executor.set_behavior(
            &task_a,
            TaskBehavior::WaitCancel {
                started: a_started_tx,
            },
        );
        executor.set_behavior(&task_b, TaskBehavior::ImmediateFailure);
        let factory = FakeServiceFactory::new();
        let bus = Arc::new(InstanceBus::default());
        let comps = components(
            clock.clone(),
            Arc::new(FakeSingleInstance::new(bus)),
            sink,
            executor,
            factory,
            &data_dir,
        );
        let outcome = Lifecycle::start(quiet_config(&data_dir), comps, None).unwrap();
        let lifecycle = match outcome {
            StartupOutcome::Started(lifecycle) => lifecycle,
            other => panic!("expected started, got {other:?}"),
        };
        // Schedule a future tick to prove shutdown stops the scheduler.
        let spec = ScheduleSpec::Interval {
            anchor_at: t0(),
            period_secs: 60,
        };
        lifecycle
            .scheduler()
            .put_schedule(&reg_a, &spec, true)
            .unwrap();

        let first = lifecycle
            .submit_task(SubmitRequest::new(&reg_a, Principal::user("alice")))
            .unwrap();
        let queued = lifecycle
            .submit_task(SubmitRequest::new(&reg_a, Principal::user("alice")))
            .unwrap();
        let _ = first;
        a_started_rx
            .recv_timeout(StdDuration::from_secs(2))
            .expect("running task started");
        let retry = lifecycle
            .submit_task(SubmitRequest::new(&reg_b, Principal::user("alice")))
            .unwrap();
        wait_until("waiting retry execution", || {
            let rows = rows(
                &lifecycle.database(),
                "SELECT state FROM executions ORDER BY rowid",
            );
            rows.iter()
                .any(|row| row["state"].as_str() == Some("waiting_retry"))
                .then_some(())
        });

        let started = Instant::now();
        let report = lifecycle.shutdown().unwrap();
        assert!(
            !report.forced,
            "cooperative executor should stop within the deadline"
        );
        assert!(started.elapsed() < StdDuration::from_secs(3));
        assert!(report.tasks_cancelled >= 2);
        let db = lifecycle.database();
        // The queued request is cancelled with shutdown reason and keeps history.
        let queued_rows = rows(
            &db,
            &format!(
                "SELECT * FROM task_requests WHERE id = '{}'",
                queued.request_id
            ),
        );
        assert_eq!(text(&queued_rows[0], "status"), "cancelled");
        assert_eq!(text(&queued_rows[0], "reason"), "shutdown");
        // Waiting retry is cancelled, not resumed later.
        let retry_exec = rows(
            &db,
            &format!(
                "SELECT * FROM executions WHERE request_id = '{}'",
                retry.request_id
            ),
        );
        assert_eq!(text(&retry_exec[0], "state"), "cancelled");
        // Running task is cancelled and its context scrubbed.
        let exec_rows = rows(&db, "SELECT * FROM executions");
        assert!(exec_rows.iter().all(|row| !matches!(
            text(row, "state").as_str(),
            "starting" | "running" | "waiting_retry" | "stopping"
        )));
        let runs = data_dir.join("runs");
        if runs.exists() {
            for entry in fs::read_dir(&runs).unwrap() {
                let entry = entry.unwrap();
                assert!(!entry.path().join("context.json").exists());
            }
        }
        // New tasks are refused after shutdown begins.
        let refused = lifecycle.submit_task(SubmitRequest::new(&reg_a, Principal::user("alice")));
        assert!(refused.is_err());
        // Scheduler is stopped: advancing the clock cannot fire the plan.
        clock.advance_secs(600);
        let tick = lifecycle.run_scheduler_tick().unwrap();
        assert_eq!(tick.fired, 0);
        assert_eq!(count(&db, "task_requests"), 3);
        let scheduled = rows(
            &db,
            "SELECT COUNT(*) AS n FROM task_requests WHERE trigger_type = 'schedule'",
        );
        assert_eq!(scheduled[0]["n"].as_i64(), Some(0));
        assert!(report.notifications_stopped);
    }

    #[test]
    fn shutdown_enforces_global_deadline_then_forces_and_scrubs_contexts() {
        let root = TempRoot::new("shutdown-deadline");
        let data_dir = root.data_dir();
        fs::create_dir_all(&data_dir).unwrap();
        let task_pkg = TempPackage::task("deadline-task");
        let reg;
        let task_id;
        {
            let db = Database::open_file(&data_dir.join("app.db")).unwrap();
            let (r, id) = register_task(&db, &task_pkg, task_policy("skip", 0, 30));
            reg = r;
            task_id = id;
        }
        let clock = Arc::new(TestClock::new(t0()));
        let sink = FakeSink::new();
        let executor = ScriptedExecutor::new();
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        executor.set_behavior(
            &task_id,
            TaskBehavior::BlockIgnoreCancel {
                started: started_tx,
                release: Mutex::new(release_rx),
            },
        );
        let factory = FakeServiceFactory::new();
        let bus = Arc::new(InstanceBus::default());
        let comps = components(
            clock.clone(),
            Arc::new(FakeSingleInstance::new(bus)),
            sink,
            executor,
            factory,
            &data_dir,
        );
        let config = quiet_config(&data_dir).with_shutdown_deadline(StdDuration::from_millis(200));
        let outcome = Lifecycle::start(config, comps, None).unwrap();
        let lifecycle = match outcome {
            StartupOutcome::Started(lifecycle) => lifecycle,
            other => panic!("expected started, got {other:?}"),
        };
        lifecycle
            .submit_task(SubmitRequest::new(&reg, Principal::user("alice")))
            .unwrap();
        started_rx
            .recv_timeout(StdDuration::from_secs(2))
            .expect("task started");
        wait_until("context exists", || {
            let runs = data_dir.join("runs");
            if !runs.exists() {
                return None;
            }
            let has_context = fs::read_dir(&runs)
                .ok()?
                .filter_map(|entry| entry.ok())
                .any(|entry| entry.path().join("context.json").exists());
            has_context.then_some(())
        });
        let started = Instant::now();
        let report = lifecycle.shutdown().unwrap();
        let elapsed = started.elapsed();
        assert!(
            elapsed < StdDuration::from_secs(2),
            "global shutdown deadline must be enforced; took {elapsed:?}"
        );
        assert!(
            report.forced,
            "uncooperative task must mark forced shutdown"
        );
        assert!(report.notifications_stopped);
        assert!(
            report.scrubbed_runs >= 1,
            "late context directories must be scrubbed"
        );
        let runs = data_dir.join("runs");
        if runs.exists() {
            for entry in fs::read_dir(&runs).unwrap() {
                let entry = entry.unwrap();
                assert!(
                    !entry.path().join("context.json").exists(),
                    "context must be gone after forced cleanup"
                );
            }
        }
        // Release the blocked fixture so the worker can finish and clean up.
        release_tx.send(()).unwrap();
        wait_until("execution reaches terminal after release", || {
            let rows = rows(&lifecycle.database(), "SELECT state FROM executions");
            rows.iter()
                .all(|row| {
                    matches!(
                        row["state"].as_str(),
                        Some("succeeded")
                            | Some("failed")
                            | Some("timed_out")
                            | Some("cancelled")
                            | Some("interrupted")
                    )
                })
                .then_some(())
        });
        assert!(lifecycle
            .submit_task(SubmitRequest::new(&reg, Principal::user("alice")))
            .is_err());
    }

    #[test]
    fn lifecycle_shutdown_covers_service_pending_exit_race_fix() {
        let root = TempRoot::new("service-pending-exit");
        let data_dir = root.data_dir();
        fs::create_dir_all(&data_dir).unwrap();
        let service_pkg = TempPackage::service("pending-exit");
        let registration_id;
        {
            let db = Database::open_file(&data_dir.join("app.db")).unwrap();
            registration_id = register_service(
                &db,
                &service_pkg,
                ServicePolicy {
                    auto_start: true,
                    stop_grace_seconds: 300,
                    ..ServicePolicy::default()
                },
            );
        }
        let clock = Arc::new(TestClock::new(t0()));
        let sink = FakeSink::new();
        let executor = ScriptedExecutor::new();
        let factory = FakeServiceFactory::new();
        let bus = Arc::new(InstanceBus::default());
        let comps = components(
            clock,
            Arc::new(FakeSingleInstance::new(bus)),
            sink,
            executor,
            factory.clone(),
            &data_dir,
        );
        let config = quiet_config(&data_dir).with_shutdown_deadline(StdDuration::from_millis(150));
        let outcome = Lifecycle::start(config, comps, None).unwrap();
        let lifecycle = match outcome {
            StartupOutcome::Started(lifecycle) => lifecycle,
            other => panic!("expected started, got {other:?}"),
        };
        let db = lifecycle.database();
        let sessions = rows(&db, "SELECT * FROM service_sessions ORDER BY rowid");
        assert_eq!(sessions.len(), 1);
        let session_id = text(&sessions[0], "id");
        let run_dir = data_dir.join("runs").join(&session_id);
        assert!(run_dir.join("context.json").is_file());
        let process = factory.process_for_session(&session_id);
        let (finish_entered_tx, finish_entered_rx) = mpsc::channel();
        let (finish_release_tx, finish_release_rx) = mpsc::channel();
        *process.finish_barrier.lock().unwrap() = Some((finish_entered_tx, finish_release_rx));
        {
            let mut state = process.state.lock().unwrap();
            state.exited = true;
            state.exit_code = 0;
        }
        finish_entered_rx
            .recv_timeout(StdDuration::from_secs(2))
            .expect("service actor blocked in finish");
        let report = lifecycle.shutdown().unwrap();
        assert!(report.forced);
        finish_release_tx.send(()).unwrap();
        wait_until("service pending exit consumed", || {
            let rows = rows(&db, "SELECT * FROM service_sessions ORDER BY rowid");
            let last = rows.last()?;
            let kinds = activity_kinds(&db);
            (text(last, "state") == "stopped"
                && last["exit_code"].as_i64() == Some(0)
                && kinds.iter().any(|kind| kind == "service_stopped"))
            .then_some(())
        });
        let final_row = rows(&db, "SELECT * FROM service_sessions ORDER BY rowid");
        assert_eq!(text(&final_row[0], "state"), "stopped");
        assert_eq!(final_row[0]["exit_code"].as_i64(), Some(0));
        assert!(!run_dir.exists(), "context must be scrubbed");
        assert_eq!(count(&db, "service_sessions"), 1);
        assert_eq!(count(&db, "recovery_chains"), 1);
        assert!(!activity_kinds(&db).contains(&"service_crashed".to_string()));
        let _ = registration_id;
    }

    #[test]
    fn real_windows_single_instance_lock_forwards_activation() {
        let root = TempRoot::new("real-single-instance");
        let dir = root.data_dir();
        let first = crate::platform::windows::WindowsSingleInstance::new(&dir);
        assert!(first.try_acquire_primary().unwrap());
        let second = crate::platform::windows::WindowsSingleInstance::new(&dir);
        assert!(!second.try_acquire_primary().unwrap());
        let activation = NotificationActivation::service("svc-real", None);
        second.forward_activation(&activation).unwrap();
        let pending = first.take_forwarded_activations();
        assert_eq!(pending, vec![activation.to_argument()]);
        drop(second);
        drop(first);
        let third = crate::platform::windows::WindowsSingleInstance::new(&dir);
        assert!(third.try_acquire_primary().unwrap());
    }

    struct CancelAwarePluginExecutor {
        started: Mutex<Option<mpsc::Sender<()>>>,
        observed_cancel: AtomicBool,
    }

    impl crate::application::plugins::PluginActionExecutor for CancelAwarePluginExecutor {
        fn execute(
            &self,
            _job: crate::application::plugins::PluginActionJob,
            control: Arc<crate::application::plugins::PluginActionControl>,
        ) -> Result<
            crate::application::plugins::PluginActionOutcome,
            crate::application::plugins::PluginActionExecError,
        > {
            if let Some(sender) = self.started.lock().unwrap().as_ref() {
                let _ = sender.send(());
            }
            loop {
                if control.is_cancelled() {
                    self.observed_cancel.store(true, Ordering::SeqCst);
                    return Ok(crate::application::plugins::PluginActionOutcome::exited(0));
                }
                std::thread::sleep(StdDuration::from_millis(5));
            }
        }
    }

    #[test]
    fn shutdown_requests_plugin_action_cancel_before_run_scrubbing() {
        let root = TempRoot::new("plugin-shutdown");
        let data_dir = root.data_dir();
        fs::create_dir_all(&data_dir).unwrap();
        let plugin_pkg = TempPackage::with_manifest(
            "shutdown-plugin",
            serde_json::json!({
                "manifestVersion": 1,
                "protocolVersion": "1.2",
                "id": "pm.test.lifecycle.shutdown-plugin",
                "name": "Shutdown Plugin",
                "version": "1.0.0",
                "kind": "plugin",
                "permissions": ["actions"],
                "actions": [{"id": "act", "label": "Act", "executable": "./run.exe"}],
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
        let plugin_id;
        {
            let db = Database::open_file(&data_dir.join("app.db")).unwrap();
            plugin_id = RegistrationService::new(&db)
                .register(RegisterRequest::new(&plugin_pkg.root).with_trust_confirmed(true))
                .unwrap()
                .id;
        }
        let clock = Arc::new(TestClock::new(t0()));
        let sink = FakeSink::new();
        let executor = ScriptedExecutor::new();
        let factory = FakeServiceFactory::new();
        let bus = Arc::new(InstanceBus::default());
        let (started_tx, started_rx) = mpsc::channel();
        let plugin_executor = Arc::new(CancelAwarePluginExecutor {
            started: Mutex::new(Some(started_tx)),
            observed_cancel: AtomicBool::new(false),
        });
        let comps = components(
            clock,
            Arc::new(FakeSingleInstance::new(bus)),
            sink,
            executor,
            factory,
            &data_dir,
        )
        .with_plugin_action_executor(plugin_executor.clone());
        let lifecycle = match Lifecycle::start(quiet_config(&data_dir), comps, None).unwrap() {
            StartupOutcome::Started(lifecycle) => lifecycle,
            other => panic!("expected started, got {other:?}"),
        };
        let manager = lifecycle.plugin_actions();
        let run = manager
            .start(
                crate::application::plugins::StartPluginActionRequest::new(
                    &plugin_id,
                    "act",
                    "sidebarPage:main",
                ),
            )
            .unwrap();
        started_rx
            .recv_timeout(StdDuration::from_secs(2))
            .expect("plugin action started");
        let _ = lifecycle.shutdown().unwrap();
        wait_until("plugin action cooperative cancel observed", || {
            plugin_executor
                .observed_cancel
                .load(Ordering::SeqCst)
                .then_some(())
        });
        wait_until("plugin action run cancelled after shutdown", || {
            let view = manager.get_run(&run.id).ok()?;
            (view.state != crate::application::plugins::PluginActionState::Running).then_some(view)
        });
    }

    fn plugin_package_for_shutdown(label: &str) -> TempPackage {
        TempPackage::with_manifest(
            label,
            serde_json::json!({
                "manifestVersion": 1,
                "protocolVersion": "1.2",
                "id": format!("pm.test.lifecycle.{label}"),
                "name": "Shutdown Plugin",
                "version": "1.0.0",
                "kind": "plugin",
                "permissions": ["actions"],
                "actions": [{"id": "act", "label": "Act", "executable": "./run.exe"}],
                "contributions": {
                    "sidebarPages": [{
                        "id": "main",
                        "title": "Main",
                        "renderer": "declarative",
                        "actionId": "act"
                    }]
                }
            }),
        )
    }

    fn start_plugin_lifecycle(
        label: &str,
        deadline: StdDuration,
        plugin_executor: Arc<dyn crate::application::plugins::PluginActionExecutor>,
    ) -> (TempRoot, TempPackage, Lifecycle, String) {
        let root = TempRoot::new(label);
        let data_dir = root.data_dir();
        fs::create_dir_all(&data_dir).unwrap();
        let plugin_pkg = plugin_package_for_shutdown(label);
        let plugin_id = {
            let db = Database::open_file(&data_dir.join("app.db")).unwrap();
            RegistrationService::new(&db)
                .register(RegisterRequest::new(&plugin_pkg.root).with_trust_confirmed(true))
                .unwrap()
                .id
        };
        let clock = Arc::new(TestClock::new(t0()));
        let sink = FakeSink::new();
        let executor = ScriptedExecutor::new();
        let factory = FakeServiceFactory::new();
        let bus = Arc::new(InstanceBus::default());
        let comps = components(
            clock,
            Arc::new(FakeSingleInstance::new(bus)),
            sink,
            executor,
            factory,
            &data_dir,
        )
        .with_plugin_action_executor(plugin_executor);
        let lifecycle = match Lifecycle::start(
            quiet_config(&data_dir).with_shutdown_deadline(deadline),
            comps,
            None,
        )
        .unwrap()
        {
            StartupOutcome::Started(lifecycle) => lifecycle,
            other => panic!("expected started, got {other:?}"),
        };
        (root, plugin_pkg, lifecycle, plugin_id)
    }

    struct BlockingPluginExecutor {
        started: Mutex<Option<mpsc::Sender<()>>>,
        release: Mutex<mpsc::Receiver<()>>,
    }

    impl crate::application::plugins::PluginActionExecutor for BlockingPluginExecutor {
        fn execute(
            &self,
            _job: crate::application::plugins::PluginActionJob,
            _control: Arc<crate::application::plugins::PluginActionControl>,
        ) -> Result<
            crate::application::plugins::PluginActionOutcome,
            crate::application::plugins::PluginActionExecError,
        > {
            if let Some(sender) = self.started.lock().unwrap().as_ref() {
                let _ = sender.send(());
            }
            let release = self.release.lock().unwrap();
            loop {
                match release.try_recv() {
                    Ok(()) | Err(mpsc::TryRecvError::Disconnected) => {
                        return Ok(crate::application::plugins::PluginActionOutcome::exited(0));
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        std::thread::sleep(StdDuration::from_millis(5));
                    }
                }
            }
        }
    }

    #[test]
    fn shutdown_waits_for_active_plugin_action_before_scrubbing_runs() {
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let plugin_executor = Arc::new(BlockingPluginExecutor {
            started: Mutex::new(Some(started_tx)),
            release: Mutex::new(release_rx),
        });
        let (root, _plugin_pkg, lifecycle, plugin_id) = start_plugin_lifecycle(
            "plugin-drain",
            StdDuration::from_secs(5),
            plugin_executor,
        );
        let manager = lifecycle.plugin_actions();
        let run = manager
            .start(
                crate::application::plugins::StartPluginActionRequest::new(
                    &plugin_id,
                    "act",
                    "sidebarPage:main",
                ),
            )
            .unwrap();
        started_rx
            .recv_timeout(StdDuration::from_secs(2))
            .expect("plugin action started");
        assert_eq!(manager.active_run_count(), 1);
        let run_context = root
            .data_dir()
            .join("runs")
            .join(&run.id)
            .join("context.json");
        assert!(run_context.is_file(), "run context must exist while active");

        let (done_tx, done_rx) = mpsc::channel();
        let shutdown_lifecycle = lifecycle.clone();
        let shutdown_thread = std::thread::spawn(move || {
            let report = shutdown_lifecycle.shutdown();
            let _ = done_tx.send(report);
        });
        assert!(
            done_rx.recv_timeout(StdDuration::from_millis(150)).is_err(),
            "shutdown must not complete while a plugin action is still active"
        );
        assert!(
            run_context.is_file(),
            "shutdown must not scrub run directories before active plugin actions drain"
        );
        release_tx.send(()).unwrap();
        let report = done_rx
            .recv_timeout(StdDuration::from_secs(5))
            .expect("shutdown completes after the plugin action exits")
            .unwrap();
        let _ = shutdown_thread.join();
        assert!(!report.forced, "cooperative drain must not be forced");
        assert_eq!(manager.active_run_count(), 0);
        assert!(!run_context.exists(), "run context must be scrubbed at exit");
    }

    struct ForceAwarePluginExecutor {
        started: Mutex<Option<mpsc::Sender<()>>>,
        force_observed: AtomicBool,
    }

    impl crate::application::plugins::PluginActionExecutor for ForceAwarePluginExecutor {
        fn execute(
            &self,
            _job: crate::application::plugins::PluginActionJob,
            control: Arc<crate::application::plugins::PluginActionControl>,
        ) -> Result<
            crate::application::plugins::PluginActionOutcome,
            crate::application::plugins::PluginActionExecError,
        > {
            if let Some(sender) = self.started.lock().unwrap().as_ref() {
                let _ = sender.send(());
            }
            let give_up = Instant::now() + StdDuration::from_secs(5);
            loop {
                if control.force_terminate_requested() {
                    self.force_observed.store(true, Ordering::SeqCst);
                    return Ok(crate::application::plugins::PluginActionOutcome::exited(0));
                }
                if Instant::now() >= give_up {
                    return Ok(crate::application::plugins::PluginActionOutcome::exited(0));
                }
                std::thread::sleep(StdDuration::from_millis(5));
            }
        }
    }

    #[test]
    fn shutdown_force_terminates_uncooperative_plugin_action_after_deadline() {
        let (started_tx, started_rx) = mpsc::channel();
        let plugin_executor = Arc::new(ForceAwarePluginExecutor {
            started: Mutex::new(Some(started_tx)),
            force_observed: AtomicBool::new(false),
        });
        let (root, _plugin_pkg, lifecycle, plugin_id) = start_plugin_lifecycle(
            "plugin-force",
            StdDuration::from_millis(120),
            plugin_executor.clone(),
        );
        let manager = lifecycle.plugin_actions();
        let run = manager
            .start(
                crate::application::plugins::StartPluginActionRequest::new(
                    &plugin_id,
                    "act",
                    "sidebarPage:main",
                ),
            )
            .unwrap();
        started_rx
            .recv_timeout(StdDuration::from_secs(2))
            .expect("plugin action started");
        let run_dir = root.data_dir().join("runs").join(&run.id);
        assert!(run_dir.join("context.json").is_file());

        let started = Instant::now();
        let report = lifecycle.shutdown().unwrap();
        let elapsed = started.elapsed();
        assert!(
            elapsed < StdDuration::from_secs(3),
            "bounded shutdown deadline must be enforced; took {elapsed:?}"
        );
        assert!(
            report.forced,
            "uncooperative plugin action must mark forced shutdown"
        );
        assert!(
            plugin_executor.force_observed.load(Ordering::SeqCst),
            "force termination must be requested after the shutdown deadline"
        );
        assert_eq!(
            manager.active_run_count(),
            0,
            "forced shutdown must drain active plugin runs before scrubbing"
        );
        assert!(
            !run_dir.join("context.json").exists(),
            "forced plugin action run context must be scrubbed"
        );
    }
}
