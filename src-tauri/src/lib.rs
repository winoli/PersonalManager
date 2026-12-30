pub(crate) mod application;
pub(crate) mod bootstrap;
pub(crate) mod domain;
pub(crate) mod infrastructure;
pub(crate) mod interfaces;
pub(crate) mod platform;
pub(crate) mod protocol;
pub(crate) mod runtime;

/// Narrow, documented re-exports for the black-box acceptance suite
/// (`tests/acceptance.rs`). Not a stable public API; production code must use
/// the crate-internal modules / Tauri command surface.
#[doc(hidden)]
pub mod testing_facade {
    pub mod application {
        pub use crate::application::{
            plugins, read_models, registration_service, request_repository, service_service,
            task_service,
        };
    }
    pub mod bootstrap {
        pub use crate::bootstrap::lifecycle;
    }
    pub mod domain {
        pub use crate::domain::{request_state, types};
    }
    pub mod infrastructure {
        pub use crate::infrastructure::db;
    }
    pub mod platform {
        pub mod windows {
            pub use crate::platform::windows::{credentials, notifications};
        }
    }
    pub mod protocol {
        pub use crate::protocol::{event_parser, manifest_loader};
    }
    pub mod runtime {
        pub use crate::runtime::media_token;
    }
}

use bootstrap::lifecycle::{Lifecycle, LifecycleComponents, LifecycleConfig, StartupOutcome};
use interfaces::tauri::commands::{self, AppState};
use platform::windows::notifications::NotificationActivation;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{Emitter, Manager};

fn application_data_dir() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        PathBuf::from(local).join("PersonalManager")
    } else if let Some(roaming) = std::env::var_os("APPDATA") {
        PathBuf::from(roaming).join("PersonalManager")
    } else {
        std::env::temp_dir().join("PersonalManager")
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Notification click / secondary launch activation argument.
    let activation = NotificationActivation::from_args(std::env::args().skip(1));
    let data_dir = application_data_dir();
    let config = LifecycleConfig::new(&data_dir);
    let components = LifecycleComponents::production(&data_dir);
    let lifecycle = match Lifecycle::start(config, components, activation) {
        Ok(StartupOutcome::Started(lifecycle)) => lifecycle,
        Ok(StartupOutcome::AlreadyRunning { .. }) => return,
        Err(error) => {
            eprintln!("Personal Manager startup failed: {error}");
            return;
        }
    };
    let setup_lifecycle = lifecycle.clone();
    let plugin_protocol = lifecycle.media_protocol();
    let media_protocol_async = lifecycle.media_protocol();
    let log_append_state =
        runtime::log_stream::LogAppendState::new(lifecycle.database(), data_dir.clone());
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .register_uri_scheme_protocol(
            interfaces::tauri::media_protocol::PM_PLUGIN_SCHEME,
            move |_ctx, request| plugin_protocol.handle_plugin(&request),
        )
        .register_asynchronous_uri_scheme_protocol(
            interfaces::tauri::media_protocol::PM_MEDIA_SCHEME,
            move |_ctx, request, responder| {
                let protocol = Arc::clone(&media_protocol_async);
                std::thread::spawn(move || {
                    responder.respond(protocol.handle_media(&request));
                });
            },
        )
        .manage(AppState::new(lifecycle, data_dir.clone()))
        .manage(log_append_state)
        .invoke_handler(tauri::generate_handler![
            runtime::log_stream::subscribe_log_append,
            runtime::log_stream::unsubscribe_log_append,
            commands::get_shell_navigation,
            commands::get_dashboard,
            commands::get_activity_page,
            commands::get_archived_registration_detail,
            commands::get_task_detail,
            commands::get_service_detail,
            commands::get_execution_detail,
            commands::get_appearance_settings,
            commands::search_shell,
            commands::get_notifications,
            commands::list_notification_channels,
            commands::create_notification_channel,
            commands::update_notification_channel,
            commands::delete_notification_channel,
            commands::test_notification_channel,
            commands::list_notification_routes,
            commands::create_notification_route,
            commands::update_notification_route,
            commands::delete_notification_route,
            commands::get_notification_deliveries,
            commands::get_quiet_hours,
            commands::update_quiet_hours,
            commands::get_gateway_settings,
            commands::update_gateway_settings,
            commands::get_gateway_status,
            commands::get_gateway_usage_summary,
            commands::start_gateway,
            commands::stop_gateway,
            commands::list_ai_providers,
            commands::get_ai_provider,
            commands::create_ai_provider,
            commands::update_ai_provider,
            commands::delete_ai_provider,
            commands::test_ai_provider,
            commands::list_ai_model_routes,
            commands::get_ai_model_route,
            commands::create_ai_model_route,
            commands::update_ai_model_route,
            commands::delete_ai_model_route,
            commands::get_script_ai_policy,
            commands::save_script_ai_policy,
            commands::delete_script_ai_policy,
            commands::list_external_callers,
            commands::get_external_caller,
            commands::create_external_caller,
            commands::update_external_caller,
            commands::delete_external_caller,
            commands::set_external_caller_enabled,
            commands::rotate_external_caller_token,
            commands::revoke_external_caller_token,
            commands::list_caller_script_permissions,
            commands::set_caller_script_permission,
            commands::delete_caller_script_permission,
            commands::get_gateway_audit,
            commands::export_config,
            commands::preview_config_import,
            commands::apply_config_import,
            commands::preview_task_schedule,
            commands::get_task_schedule,
            commands::save_task_schedule,
            commands::set_task_schedule_enabled,
            commands::delete_task_schedule,
            commands::update_task_policy,
            commands::update_service_policy,
            commands::update_appearance_settings,
            commands::mark_notifications_read,
            commands::mark_notification_ids_read,
            commands::precheck_registration,
            commands::register_package,
            commands::archive_registration,
            commands::get_plugin_package_detail,
            commands::resolve_plugin_media,
            commands::resolve_plugin_media_artifact,
            commands::set_plugin_slot_enabled,
            commands::set_plugin_widget_order,
            commands::set_plugin_permissions,
            commands::set_plugin_authorized_targets,
            commands::set_plugin_media_roots,
            commands::set_plugin_dev_ui_url,
            commands::set_plugin_action_concurrency,
            commands::reload_plugin,
            commands::list_plugin_action_runs,
            commands::start_plugin_action,
            commands::cancel_plugin_action,
            commands::get_plugin_kv_usage,
            commands::clear_plugin_kv,
            commands::plugin_ai_models,
            commands::plugin_ai_chat,
            commands::plugin_ai_chat_stream,
            commands::abort_plugin_ai_stream,
            commands::list_plugin_capability_targets,
            commands::get_plugin_capability_task_status,
            commands::run_plugin_capability_task,
            commands::get_plugin_capability_request,
            commands::cancel_plugin_capability_request,
            commands::get_plugin_capability_execution,
            commands::get_plugin_capability_execution_result,
            commands::get_plugin_capability_artifacts,
            commands::stop_plugin_capability_execution,
            commands::get_plugin_capability_service_status,
            commands::get_plugin_capability_service_dependency,
            commands::start_plugin_capability_service,
            commands::restart_plugin_capability_service,
            commands::stop_plugin_capability_service,
            commands::get_plugin_kv,
            commands::set_plugin_kv,
            commands::delete_plugin_kv,
            commands::list_plugin_kv_keys,
            commands::send_plugin_notification,
            commands::open_plugin_external_url,
            commands::reveal_plugin_path,
            commands::get_plugin_theme_catalog,
            commands::get_plugin_contributions,
            commands::list_plugin_service_dependencies,
            commands::bind_plugin_service,
            commands::unbind_plugin_service,
            commands::control_plugin_service,
            commands::run_task,
            commands::stop_execution,
            commands::stop_task_executions,
            commands::cancel_queued_request,
            commands::start_service,
            commands::stop_service,
            commands::restart_service,
            commands::get_task_request_history,
            commands::get_request_detail,
            commands::get_execution_history,
            commands::get_service_session_history,
            commands::get_service_session_detail,
            commands::get_run_log_page,
            commands::tail_run_log,
            commands::get_service_log_page,
            commands::tail_service_log,
        ])
        .setup(move |app| {
            let handle = app.handle().clone();
            {
                let invalidation_handle = handle.clone();
                setup_lifecycle.database().set_invalidation_sink(Arc::new(move |event| {
                    let _ = invalidation_handle.emit("pm-invalidation", &event);
                }));
            }
            {
                let action_handle = handle.clone();
                setup_lifecycle.plugin_actions().set_event_sink(Arc::new(move |event| {
                    let _ = action_handle.emit("pm-plugin-action", &event);
                }));
            }
            let listener_handle = handle.clone();
            setup_lifecycle.add_navigation_listener(Arc::new(move |target| {
                if let Some(window) = listener_handle.get_webview_window("main") {
                    let _ = window.show();
                    let _ = window.unminimize();
                    let _ = window.set_focus();
                }
                let _ = listener_handle.emit("pm-navigate", target.route.clone());
            }));
            if let Some(target) = setup_lifecycle.last_navigation() {
                let _ = handle.emit("pm-navigate", target.route);
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::CloseRequested { .. }) {
                let lifecycle = window.app_handle().state::<AppState>().lifecycle().shutdown();
                if let Err(error) = lifecycle {
                    eprintln!("Personal Manager shutdown failed: {error}");
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
