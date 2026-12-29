//! Application startup orchestration: single-instance gate, recovery, service
//! wiring, notifications, revalidation, auto-start and gateway listener.

use crate::application::ai_gateway::{
    AiGateway, AiGatewayOptions, GatewayNotificationSink, GatewaySettings,
};
use crate::application::capabilities::{CapabilitiesService, GatewayTaskAuthorizer};
use crate::application::notification_router::{NotificationRouter, NotificationRouterOptions};
use crate::application::plugins::PluginActionManager;
use crate::application::service_service::{ServiceComponents, ServiceService};
use crate::application::task_service::{TaskComponents, TaskService};
use crate::infrastructure::channels::WinHttpTransport;
use crate::infrastructure::db::Database;
use crate::interfaces::http::GatewayHttpServer;
use crate::interfaces::tauri::media_protocol::MediaProtocol;
use crate::platform::windows::credentials::{
    DpapiProtector, DpapiSecretProtector, RequestKeyStore,
};
use crate::platform::windows::notifications::{
    NotificationActivation, NotificationEvent, NotificationLevel, NotificationSource,
};
use crate::runtime::scheduler::Scheduler;
use crate::runtime::service_supervisor::RecoveryNotificationKind;
use std::fs;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

use super::notifications::NotificationRuntime;
use super::recovery::{
    auto_start_services, recover_database, revalidate_registrations, scrub_all_run_directories,
};
use super::types::{LifecycleError, StartupReport};
use super::{
    Lifecycle, LifecycleComponents, LifecycleConfig, LifecycleInner, NavigationState,
    StartupOutcome, TaskClockServiceAdapter,
};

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
        let task_authorizer: Arc<dyn crate::application::task_service::TaskAuthorizer> = Arc::new(
            GatewayTaskAuthorizer::new(db.clone(), components.task_authorizer),
        );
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
}
