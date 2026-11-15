mod application;
mod bootstrap;
mod domain;
mod infrastructure;
mod interfaces;
mod platform;
mod protocol;
mod runtime;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
