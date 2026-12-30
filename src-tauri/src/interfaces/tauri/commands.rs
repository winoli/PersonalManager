//! Tauri IPC command surface (doc/02 §8.3, §13.1, §17; doc/04 §4).
//!
//! Every command is a thin, typed wrapper over the real application services
//! owned by [`crate::bootstrap::lifecycle::Lifecycle`]: reads go through
//! [`ReadModels`], writes go through `RegistrationService`, `TaskService` and
//! `ServiceService`. No command accepts SQL, shell commands or arbitrary
//! filesystem paths beyond a package directory for precheck/registration.
//!
//! Blocking database/process-actor work always runs on Tauri's blocking pool
//! (`spawn_blocking`) so the webview event loop is never stalled. Errors share
//! one stable JSON shape ([`IpcError`]) with a machine-readable snake_case
//! `code`, a human message, a source `detail`, and `retryable`.
//!
//! The module is split by subdomain under `commands/`; this file is the module
//! root and re-exports every public type and Tauri command unchanged.

pub mod bindings;
mod config;
mod error;
mod gateway;
mod history;
mod notifications;
mod plugins;
mod services;
mod shell;
mod state;
mod tasks;

#[cfg(test)]
mod tests;

pub use config::*;
#[allow(unused_imports)]
pub use error::{IpcError, IpcErrorCode};
pub use gateway::*;
pub use history::*;
pub use notifications::*;
pub use plugins::*;
pub use services::*;
pub use shell::*;
pub use state::AppState;
pub use tasks::*;
