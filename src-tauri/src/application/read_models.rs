//! Read-side application models for the Tauri IPC bridge (doc/02 §8.3,
//! doc/04 §4). Every DTO in this module is plain serializable data produced
//! from a read-only SQLite view (`Database::read_json`) plus the global
//! read-model revision; no DTO can write state except the two explicit
//! appearance / notification-cursor helpers at the bottom, which go through
//! `Database::with_write_txn` and therefore bump the revision atomically.
//!
//! Anything the storage layer does not record yet (plugin contributions,
//! AI policies, scheduled inputs, gateway listeners, structured UI blocks)
//! is reported honestly as an empty collection / `None` — never fabricated.

#![allow(dead_code)]

mod activity;
mod appearance;
mod dashboard;
mod detail;
mod error;
mod navigation;
mod notifications;
mod search;
mod shared;

pub use activity::{
    ActivityCategory, ActivityItem, ActivityPage, ActivityQuery, ActivitySeverity,
    ArchivedRegistrationDetail, DEFAULT_ACTIVITY_PAGE_LIMIT, MAX_ACTIVITY_PAGE_LIMIT,
};
pub use appearance::{
    AppearanceSettings, UpdateAppearanceSettingsRequest, BUILT_IN_PREFERRED_THEMES,
    BUILT_IN_THEMES, DEFAULT_DENSITY, DEFAULT_PREFERRED_DARK_THEME,
    DEFAULT_PREFERRED_LIGHT_THEME, DEFAULT_THEME, DENSITIES,
};
pub use dashboard::{
    DashboardService, DashboardSnapshot, DashboardSummary, ExecutionCard, ScheduleSummary,
    TaskSchedule,
};
pub use detail::{
    ArtifactDto, AttemptDto, ExecutionDetail, ExecutionResultDto, QueuedRequestCard,
    RecoveryChainDto, ServiceDetail, ServiceSessionDto, StructuredEventDto, TaskDetail,
};
pub use error::{ReadModelError, ReadModelErrorCode};
pub use navigation::{
    GatewayNavStatus, GatewayNavSummary, NavigationItem, PluginSidebarEntry,
    ShellNavigationSnapshot,
};
pub use notifications::{
    NotificationItem, NotificationPage, NotificationQuery, NotificationReadState,
    DEFAULT_NOTIFICATION_PAGE_LIMIT, MAX_NOTIFICATION_PAGE_LIMIT, NOTIFICATION_READ_CURSOR_KEY,
};
pub use search::{
    ShellSearchResponse, ShellSearchResult, DEFAULT_SEARCH_LIMIT, MAX_SEARCH_LIMIT,
    MAX_SEARCH_QUERY_CHARS,
};
pub use shared::{AllowedAction, ReadyLinkDto, ServicePolicyDto, SummaryKind, TaskPolicyDto};

use crate::infrastructure::db::Database;
use std::sync::Arc;

#[derive(Clone)]
pub struct ReadModels {
    db: Arc<Database>,
}

impl ReadModels {
    pub fn new(db: Arc<Database>) -> Self {
        Self { db }
    }

    pub fn database(&self) -> Arc<Database> {
        self.db.clone()
    }
}

#[cfg(test)]
mod tests;
