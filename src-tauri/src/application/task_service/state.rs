//! In-memory runtime state accessors for the task service: per-target and
//! per-execution locks, revision tracking, attempt update snapshots and
//! cancellation/shutdown flags.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use crate::application::request_repository as repo;
use crate::protocol::event_parser::EventKind;
use crate::runtime::process_supervisor::CancelReason as ProcessCancelReason;

use super::types::{
    AttemptUpdateState, ExecutionListener, ExecutionUpdate, ProgressInfo, StageInfo, TaskError,
    TaskEventSink, TaskServiceInner,
};

/// Cancellation and runtime event state shared between the service and a
/// running attempt.
pub struct RunControl {
    reason: AtomicU8,
    force_terminate: AtomicBool,
    event_sink: Mutex<Option<TaskEventSink>>,
}

impl fmt::Debug for RunControl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunControl")
            .field("reason", &self.reason.load(Ordering::SeqCst))
            .finish()
    }
}

impl Default for RunControl {
    fn default() -> Self {
        Self {
            reason: AtomicU8::new(Self::NONE),
            force_terminate: AtomicBool::new(false),
            event_sink: Mutex::new(None),
        }
    }
}

impl RunControl {
    const NONE: u8 = 0;
    const USER: u8 = 1;
    const TIMEOUT: u8 = 2;
    const SHUTDOWN: u8 = 3;
    const RESTART: u8 = 4;

    fn code(reason: ProcessCancelReason) -> u8 {
        match reason {
            ProcessCancelReason::User => Self::USER,
            ProcessCancelReason::Timeout => Self::TIMEOUT,
            ProcessCancelReason::Shutdown => Self::SHUTDOWN,
            ProcessCancelReason::Restart => Self::RESTART,
        }
    }

    fn reason_from_code(code: u8) -> Option<ProcessCancelReason> {
        match code {
            Self::USER => Some(ProcessCancelReason::User),
            Self::TIMEOUT => Some(ProcessCancelReason::Timeout),
            Self::SHUTDOWN => Some(ProcessCancelReason::Shutdown),
            Self::RESTART => Some(ProcessCancelReason::Restart),
            _ => None,
        }
    }

    /// First cancellation reason wins. Returns `true` when this call set it.
    pub fn request_cancel(&self, reason: ProcessCancelReason) -> bool {
        let code = Self::code(reason);
        self.reason
            .compare_exchange(Self::NONE, code, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    pub fn cancel_reason(&self) -> Option<ProcessCancelReason> {
        Self::reason_from_code(self.reason.load(Ordering::SeqCst))
    }

    pub fn is_cancelled(&self) -> bool {
        self.reason.load(Ordering::SeqCst) != Self::NONE
    }

    /// Shutdown global deadline elapsed: the process executor must drop its
    /// owned Job Object immediately instead of waiting for the grace period.
    pub fn request_force_terminate(&self) {
        self.force_terminate.store(true, Ordering::SeqCst);
    }

    pub fn force_terminate_requested(&self) -> bool {
        self.force_terminate.load(Ordering::SeqCst)
    }

    pub fn set_event_sink(&self, sink: TaskEventSink) {
        *self
            .event_sink
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(sink);
    }

    pub fn clear_event_sink(&self) {
        *self
            .event_sink
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    /// Forward one parsed protocol event to the service-side runtime sink.
    pub fn emit_event(&self, kind: EventKind) {
        let sink = self
            .event_sink
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(sink) = sink {
            sink(kind);
        }
    }
}

impl TaskServiceInner {
    pub(super) fn run_submit_hook(&self) {
        #[cfg(test)]
        {
            let hook = self
                .hooks
                .submit_after_commit
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            if let Some(hook) = hook {
                hook();
            }
        }
    }

    pub(super) fn run_dequeue_hook(&self) {
        #[cfg(test)]
        {
            let hook = self
                .hooks
                .dequeue_after_commit
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            if let Some(hook) = hook {
                hook();
            }
        }
    }

    pub(super) fn target_lock(&self, registration_id: &str) -> Arc<Mutex<()>> {
        let mut map = self
            .target_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.entry(registration_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    pub(super) fn exec_lock(&self, execution_id: &str) -> Arc<Mutex<()>> {
        let mut map = self
            .exec_locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.entry(execution_id.to_string())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    pub(super) fn execution_revision(&self, execution_id: &str) -> u64 {
        *self
            .revisions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(execution_id)
            .unwrap_or(&0)
    }

    pub(super) fn bump_execution_revision(&self, execution_id: &str) -> u64 {
        let value = {
            let mut map = self
                .revisions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let value = map.entry(execution_id.to_string()).or_insert(0);
            *value += 1;
            *value
        };
        let listeners: Vec<ExecutionListener> = self
            .listeners
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .map(|(_, listener)| listener.clone())
            .collect();
        for listener in listeners {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                listener(execution_id);
            }));
        }
        value
    }

    pub(super) fn begin_attempt_update(&self, execution_id: &str, attempt_no: u32) {
        self.attempt_updates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(
                execution_id.to_string(),
                AttemptUpdateState {
                    attempt_no,
                    stage: None,
                    progress: None,
                    closed: false,
                },
            );
    }

    pub(super) fn close_attempt_update(&self, execution_id: &str, attempt_no: u32) {
        let mut updates = self
            .attempt_updates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(state) = updates.get_mut(execution_id) {
            if state.attempt_no == attempt_no {
                state.closed = true;
            }
        }
    }

    pub(super) fn attempt_stage_progress(
        &self,
        execution_id: &str,
        attempt_no: u32,
    ) -> (Option<StageInfo>, Option<ProgressInfo>) {
        if attempt_no == 0 {
            return (None, None);
        }
        let updates = self
            .attempt_updates
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match updates.get(execution_id) {
            Some(state) if state.attempt_no == attempt_no => {
                (state.stage.clone(), state.progress.clone())
            }
            _ => (None, None),
        }
    }

    pub(super) fn apply_execution_update(
        &self,
        execution_id: &str,
        attempt_no: u32,
        update: ExecutionUpdate,
    ) -> Result<bool, TaskError> {
        let Some(execution) =
            repo::load_execution(&self.db, execution_id).map_err(TaskError::from)?
        else {
            return Ok(false);
        };
        if execution.state.is_terminal() || execution.attempt_count != attempt_no {
            return Ok(false);
        }
        let changed = {
            let mut updates = self
                .attempt_updates
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let Some(state) = updates.get_mut(execution_id) else {
                return Ok(false);
            };
            if state.attempt_no != attempt_no || state.closed {
                return Ok(false);
            }
            let mut changed = false;
            if let Some(stage) = update.stage {
                if state.stage.as_ref() != Some(&stage) {
                    state.stage = Some(stage);
                    changed = true;
                }
            }
            if let Some(progress) = update.progress {
                if state.progress.as_ref() != Some(&progress) {
                    state.progress = Some(progress);
                    changed = true;
                }
            }
            changed
        };
        if changed {
            self.bump_execution_revision(execution_id);
        }
        Ok(changed)
    }

    pub(super) fn clear_frozen(&self, owner_id: &str) {
        let removed = self
            .frozen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(owner_id);
        drop(removed);
    }

    pub(super) fn has_frozen_input(&self, owner_id: &str) -> bool {
        self.frozen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(owner_id)
    }

    pub(super) fn frozen_input_count(&self) -> usize {
        self.frozen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }
}
