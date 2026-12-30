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
    // Single source of truth for the Tauri command list lives in
    // `interfaces::tauri::commands::bindings::specta_builder()` so the runtime
    // invoke handler and the TypeScript export cannot drift.
    let specta_builder = commands::bindings::specta_builder();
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
        .invoke_handler(specta_builder.invoke_handler())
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
