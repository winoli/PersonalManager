//! Task request admission, queueing, idempotency and execution/attempt
//! lifecycle (doc/01 §6.2, §6.2.2, §8; doc/02 §10, §13; doc/03 §28).
//!
//! All request decisions for one target are serialized by a per-target lock.
//! Each decision writes the request row, its Execution / queue replacement,
//! Activity rows and the global read-model revision in one
//! `Database::with_write_txn` transaction. Process waits never happen inside
//! a transaction or under a target lock.
#![allow(dead_code)]

mod admission;
mod cleanup;
mod execution;
mod queue;
mod repo;
mod retry;
mod state;
mod types;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::application::request_repository as request_repo;
use crate::application::request_repository::{Principal, RequestReceipt, RequestView, TriggerType};
use crate::infrastructure::db::Database;
use crate::platform::windows::credentials::RequestKeyStore;
use crate::protocol::event_parser::EventKind;
use crate::runtime::process_supervisor::CancelReason as ProcessCancelReason;

pub use cleanup::{
    scrub_and_remove_context_path, scrub_and_remove_run_directory, ContextCleanupError,
    RunContextFile,
};
pub use execution::{AttemptJob, ExecutorError, ExecutorOutcome, ProcessExecutor, ScriptExecutor};
pub use state::RunControl;
pub use types::{
    AllowAllAuthorizer, Clock, ExecutionListener, ExecutionSnapshot, ExecutionUpdate, ProgressInfo,
    ScheduleAcceptance, StageInfo, SubmitRequest, SystemClock, TaskAuthorizer, TaskComponents,
    TaskError, TaskErrorCode, TaskService,
};

use types::TaskServiceInner;

impl TaskService {
    /// Construct the service with the production clock/executor and an
    /// explicit caller authorizer (authorization is never silently bypassed).
    pub fn new(
        db: Arc<Database>,
        data_dir: impl Into<PathBuf>,
        key_store: Arc<RequestKeyStore>,
        authorizer: Arc<dyn TaskAuthorizer>,
    ) -> Self {
        Self::with_components(
            db,
            data_dir,
            key_store,
            TaskComponents::new().with_authorizer(authorizer),
        )
    }

    pub fn with_components(
        db: Arc<Database>,
        data_dir: impl Into<PathBuf>,
        key_store: Arc<RequestKeyStore>,
        components: TaskComponents,
    ) -> Self {
        Self {
            inner: Arc::new(TaskServiceInner {
                db,
                data_dir: data_dir.into(),
                key_store,
                clock: components.clock,
                authorizer: components.authorizer,
                executor: components.executor,
                host: components.host,
                ai_gateway: components.ai_gateway,
                target_locks: Mutex::new(HashMap::new()),
                exec_locks: Mutex::new(HashMap::new()),
                frozen: Mutex::new(HashMap::new()),
                queued: Mutex::new(HashMap::new()),
                runtimes: Mutex::new(HashMap::new()),
                revisions: Mutex::new(HashMap::new()),
                attempt_updates: Mutex::new(HashMap::new()),
                listeners: Mutex::new(Vec::new()),
                next_listener_id: AtomicU64::new(1),
                shutting_down: AtomicBool::new(false),
                #[cfg(test)]
                hooks: types::TestHooks::default(),
            }),
        }
    }

    /// Mark the application as shutting down: new submissions and due retry
    /// launches are refused from this point on.
    pub fn begin_shutdown(&self) {
        self.inner.shutting_down.store(true, Ordering::SeqCst);
    }

    pub fn is_shutting_down(&self) -> bool {
        self.inner.shutting_down.load(Ordering::SeqCst)
    }

    pub fn submit(&self, request: SubmitRequest) -> Result<RequestReceipt, TaskError> {
        if self.is_shutting_down() {
            return Err(TaskError::conflict("application is shutting down"));
        }
        self.inner.submit(request, None)
    }

    /// Admit a scheduled trigger and persist the schedule high-water mark in
    /// the same write transaction (doc/01 §6.2.1, doc/02 §10.2/§13.1).
    pub fn submit_scheduled(
        &self,
        request: SubmitRequest,
        schedule: ScheduleAcceptance,
    ) -> Result<RequestReceipt, TaskError> {
        if self.is_shutting_down() {
            return Err(TaskError::conflict("application is shutting down"));
        }
        if request.trigger_type != TriggerType::Schedule {
            return Err(TaskError::invalid_argument(
                "scheduled admission requires trigger_type schedule",
            ));
        }
        if request.scheduled_at.as_deref() != Some(schedule.scheduled_at.as_str()) {
            return Err(TaskError::invalid_argument(
                "scheduled admission requires matching scheduledAt",
            ));
        }
        if request.idempotency_key.is_some() {
            return Err(TaskError::invalid_argument(
                "scheduled admission does not accept an idempotency key",
            ));
        }
        self.inner.submit(request, Some(schedule))
    }

    /// Immutable principal that originally submitted a request.
    pub fn request_principal(&self, request_id: &str) -> Result<Option<Principal>, TaskError> {
        Ok(request_repo::load_request(&self.inner.db, request_id)
            .map_err(TaskError::from)?
            .map(|record| Principal::new(record.principal_type, record.principal_id)))
    }

    /// Apply one parsed protocol event to the current attempt's stage or
    /// progress. Stale attempts and terminal executions are ignored.
    pub fn record_attempt_event(
        &self,
        execution_id: &str,
        attempt_no: u32,
        kind: &EventKind,
    ) -> Result<bool, TaskError> {
        match ExecutionUpdate::from_event(kind) {
            Some(update) => self
                .inner
                .apply_execution_update(execution_id, attempt_no, update),
            None => Ok(false),
        }
    }

    pub fn database(&self) -> Arc<Database> {
        self.inner.db.clone()
    }

    pub fn clock(&self) -> Arc<dyn Clock> {
        self.inner.clock.clone()
    }

    /// Subscribe to execution snapshot changes. Notifications happen after
    /// the revision is bumped and without holding any database lock; the
    /// listener should only buffer/signal work.
    pub fn add_execution_listener(&self, listener: ExecutionListener) -> u64 {
        let id = self.inner.next_listener_id.fetch_add(1, Ordering::SeqCst);
        self.inner
            .listeners
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((id, listener));
        id
    }

    pub fn remove_execution_listener(&self, id: u64) {
        self.inner
            .listeners
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|(listener_id, _)| *listener_id != id);
    }

    pub fn get_request(&self, request_id: &str) -> Result<Option<RequestView>, TaskError> {
        self.inner.get_request(request_id)
    }

    pub fn get_execution(
        &self,
        execution_id: &str,
    ) -> Result<Option<ExecutionSnapshot>, TaskError> {
        self.inner.get_execution(execution_id)
    }

    pub fn cancel_request(&self, request_id: &str) -> Result<RequestView, TaskError> {
        self.inner.cancel_request(request_id)
    }

    pub fn stop_execution(&self, execution_id: &str) -> Result<ExecutionSnapshot, TaskError> {
        self.inner.stop_execution(execution_id)
    }

    pub fn stop_all(&self) -> Result<Vec<ExecutionSnapshot>, TaskError> {
        self.inner.stop_all()
    }

    /// Shutdown cancellation: queued requests and active executions are
    /// cancelled with the `shutdown` reason/cancel marker.
    pub fn stop_all_for_shutdown(&self) -> Result<Vec<ExecutionSnapshot>, TaskError> {
        self.inner.stop_all_for_shutdown()
    }

    /// Global shutdown deadline elapsed: ask process executors to drop their
    /// owned Job Objects immediately (no extra grace wait).
    pub fn force_shutdown(&self) {
        for control in self
            .inner
            .runtimes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
        {
            control.request_cancel(ProcessCancelReason::Shutdown);
            control.request_force_terminate();
        }
    }

    pub fn stop_all_for_registration(
        &self,
        registration_id: &str,
    ) -> Result<Vec<ExecutionSnapshot>, TaskError> {
        self.inner.stop_all_for_registration(registration_id)
    }

    /// Start attempts whose retry instant has been reached.
    pub fn process_due_retries(&self) -> Result<usize, TaskError> {
        if self.is_shutting_down() {
            return Ok(0);
        }
        self.inner.process_due_retries()
    }

    pub fn has_frozen_input(&self, owner_id: &str) -> bool {
        self.inner.has_frozen_input(owner_id)
    }

    pub fn frozen_input_count(&self) -> usize {
        self.inner.frozen_input_count()
    }
}
