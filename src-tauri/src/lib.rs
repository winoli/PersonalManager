mod application;
mod bootstrap;
mod domain;
mod infrastructure;
mod interfaces;
mod platform;
mod protocol;
mod runtime;

use bootstrap::lifecycle::{Lifecycle, LifecycleComponents, LifecycleConfig, StartupOutcome};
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
    tauri::Builder::default()
        .manage(lifecycle)
        .setup(move |app| {
            let handle = app.handle().clone();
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
                let lifecycle = window.app_handle().state::<Lifecycle>();
                if let Err(error) = lifecycle.shutdown() {
                    eprintln!("Personal Manager shutdown failed: {error}");
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
