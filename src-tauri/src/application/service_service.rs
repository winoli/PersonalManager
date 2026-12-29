//! Service lifecycle use cases: manual start/stop/restart, session and
//! recovery-chain persistence, Activity/revision projection and recovery
//! notification requests (doc/01 §6.3/§8.4, doc/02 §11/§15, doc/03 §17/§19).
//!
//! The module root keeps the existing public path (`application::service_service`)
//! and re-exports the full public surface. Implementation is split by
//! subdomain: `commands` (manual lifecycle orchestration), `session` (session
//! persistence projections and recovery notifications), `events` (supervisor
//! session start/launch/event projection), `types` (DTOs, components and
//! target loading) and `error` (typed service errors).
#![allow(dead_code)]

mod commands;
mod error;
mod events;
mod session;
mod types;

pub use commands::ServiceService;
pub use error::{ServiceError, ServiceErrorCode};
pub use types::{
    ServiceComponents, ServiceEventHook, ServiceNotificationListener, ServiceNotificationRequest,
    ServicePersistHook,
};

#[cfg(test)]
mod tests;
