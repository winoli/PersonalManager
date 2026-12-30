//! Execution watch subscriptions (doc/03 §28.3; doc/01 §12.4 #3; doc/02 §10.4).
//!
//! A subscription is bound to one caller identity + mount and one execution.
//! Snapshots come from the real `TaskService` execution state/progress; only
//! strictly higher revisions are forwarded, progress/stage updates are
//! coalesced and rate-limited to 5/s (terminal snapshots are never throttled),
//! and every delivery re-checks the caller's current authorization.

use crate::application::request_repository::Principal;
use crate::application::task_service::{Clock, ExecutionSnapshot, TaskService};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::Duration as StdDuration;

pub const MAX_SUBSCRIPTIONS_PER_MOUNT: usize = 32;
pub const MAX_GLOBAL_SUBSCRIPTIONS: usize = 512;
/// Minimum spacing between progress/stage-only snapshot frames per
/// subscription (5 frames per second; doc/03 §28.3).
pub const PROGRESS_MIN_INTERVAL_MS: i64 = 200;

pub type WatchCallback = Arc<dyn Fn(WatchFrame) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WatchCaller {
    pub mount_id: String,
    pub principal: Principal,
}

impl WatchCaller {
    pub fn new(mount_id: impl Into<String>, principal: Principal) -> Self {
        Self {
            mount_id: mount_id.into(),
            principal,
        }
    }
}

/// Current target grant for a caller (doc/03 §30.1). Ownership is checked by
/// `RequestWatch` itself: `TriggerOwned` may only watch requests whose
/// immutable principal equals the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchAccess {
    Read,
    TriggerOwned,
}

pub trait WatchAuthorizer: Send + Sync {
    /// Check the caller's current permission (`bridge.watch` capability and
    /// target ACL) for `registration_id`.
    fn access(
        &self,
        caller: &WatchCaller,
        registration_id: &str,
    ) -> Result<WatchAccess, WatchError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "snake_case")]
pub enum WatchErrorCode {
    Forbidden,
    AclDenied,
    NotFound,
    HistoryGone,
    InvalidArgument,
    ConcurrencyLimit,
    Cancelled,
    InternalError,
}

impl WatchErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Forbidden => "forbidden",
            Self::AclDenied => "acl_denied",
            Self::NotFound => "not_found",
            Self::HistoryGone => "history_gone",
            Self::InvalidArgument => "invalid_argument",
            Self::ConcurrencyLimit => "concurrency_limit",
            Self::Cancelled => "cancelled",
            Self::InternalError => "internal_error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchError {
    pub code: WatchErrorCode,
    pub message: String,
}

impl WatchError {
    pub fn new(code: WatchErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(WatchErrorCode::NotFound, message)
    }

    pub fn invalid_argument(message: impl Into<String>) -> Self {
        Self::new(WatchErrorCode::InvalidArgument, message)
    }
}

impl fmt::Display for WatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for WatchError {}

/// Callback frame (doc/03 §28.3, PMSP Bridge 1.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum WatchFrame {
    Snapshot {
        execution: Box<ExecutionSnapshot>,
    },
    Error {
        code: WatchErrorCode,
        message: String,
    },
}

impl WatchFrame {
    pub fn snapshot(execution: ExecutionSnapshot) -> Self {
        Self::Snapshot {
            execution: Box::new(execution),
        }
    }

    pub fn error(code: WatchErrorCode, message: impl Into<String>) -> Self {
        Self::Error {
            code,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatchHandle {
    id: u64,
    caller: WatchCaller,
}

impl WatchHandle {
    pub fn mount_id(&self) -> &str {
        &self.caller.mount_id
    }
}

#[derive(Clone)]
pub struct RequestWatch {
    inner: Arc<RequestWatchInner>,
}

struct WatchShared {
    state: Mutex<WatchState>,
    cv: Condvar,
    shutdown: AtomicBool,
}

struct WatchState {
    next_id: u64,
    subs: HashMap<u64, Subscription>,
}

struct Subscription {
    id: u64,
    caller: WatchCaller,
    execution_id: String,
    request_id: String,
    callback: WatchCallback,
    /// True once the authoritative initial read was authorized and merged.
    initialized: bool,
    activated: bool,
    last_offered_revision: Option<u64>,
    last_delivered: Option<ExecutionSnapshot>,
    pending: Option<ExecutionSnapshot>,
    pending_error: Option<PendingError>,
    /// True from delivery claim until the callback has returned, including
    /// evaluation, the callback itself and finalization.
    delivering: bool,
    last_progress_emit_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
struct PendingError {
    code: WatchErrorCode,
    message: String,
}

struct RequestWatchInner {
    shared: Arc<WatchShared>,
    tasks: TaskService,
    authorizer: Arc<dyn WatchAuthorizer>,
    clock: Arc<dyn Clock>,
    listener_id: AtomicU64,
    #[cfg(test)]
    subscribe_after_read_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Drop for RequestWatchInner {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::SeqCst);
        self.shared.cv.notify_all();
        let listener_id = self.listener_id.load(Ordering::SeqCst);
        if listener_id != 0 {
            self.tasks.remove_execution_listener(listener_id);
        }
    }
}

enum SelectedKind {
    Error(PendingError),
    Terminal(ExecutionSnapshot),
    Snapshot {
        snapshot: ExecutionSnapshot,
        progress_only: bool,
    },
}

struct SelectedDelivery {
    id: u64,
    caller: WatchCaller,
    execution_id: String,
    request_id: String,
    callback: WatchCallback,
    kind: SelectedKind,
}

fn is_progress_only(
    previous: Option<&ExecutionSnapshot>,
    next: &ExecutionSnapshot,
) -> bool {
    let Some(previous) = previous else {
        return false;
    };
    previous.status == next.status
        && previous.attempt == next.attempt
        && (previous.stage != next.stage || previous.progress != next.progress)
}

fn invoke_callback(callback: WatchCallback, frame: WatchFrame) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| callback(frame)));
}

fn live_error_message(code: WatchErrorCode) -> &'static str {
    match code {
        WatchErrorCode::AclDenied => "authorization changed",
        WatchErrorCode::HistoryGone => "execution history is no longer available",
        WatchErrorCode::Cancelled => "watch stream disconnected",
        WatchErrorCode::InternalError => "internal error",
        _ => "watch stream closed",
    }
}

fn dispatcher_loop(shared: Arc<WatchShared>, weak: Weak<RequestWatchInner>) {
    loop {
        if shared.shutdown.load(Ordering::SeqCst) {
            break;
        }
        let next_due = match weak.upgrade() {
            Some(inner) => {
                let now = inner.clock.now();
                inner.process_due(now)
            }
            None => break,
        };
        let guard = shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if shared.shutdown.load(Ordering::SeqCst) {
            break;
        }
        let wait = if next_due.is_some() {
            StdDuration::from_millis(10)
        } else {
            StdDuration::from_millis(50)
        };
        let _ = shared.cv.wait_timeout(guard, wait);
    }
}

impl RequestWatch {
    pub fn new(
        tasks: TaskService,
        authorizer: Arc<dyn WatchAuthorizer>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let shared = Arc::new(WatchShared {
            state: Mutex::new(WatchState {
                next_id: 1,
                subs: HashMap::new(),
            }),
            cv: Condvar::new(),
            shutdown: AtomicBool::new(false),
        });
        let inner = Arc::new(RequestWatchInner {
            shared: shared.clone(),
            tasks: tasks.clone(),
            authorizer,
            clock,
            listener_id: AtomicU64::new(0),
            #[cfg(test)]
            subscribe_after_read_hook: Mutex::new(None),
        });
        let weak = Arc::downgrade(&inner);
        let listener_id = tasks.add_execution_listener(Arc::new(move |execution_id: &str| {
            if let Some(inner) = weak.upgrade() {
                inner.on_execution_changed(execution_id);
            }
        }));
        inner.listener_id.store(listener_id, Ordering::SeqCst);
        let thread_shared = shared;
        let thread_weak = Arc::downgrade(&inner);
        let _ = std::thread::Builder::new()
            .name("pm-request-watch".into())
            .spawn(move || dispatcher_loop(thread_shared, thread_weak));
        Self { inner }
    }

    /// Register and buffer a subscription. The first snapshot is delivered
    /// only after [`RequestWatch::activate`] (handle hand-off barrier).
    ///
    /// A placeholder is registered and reserved *before* the authoritative
    /// snapshot read, so an update (including a terminal snapshot) committed
    /// between the read and activation is buffered and merged by revision.
    /// The placeholder is released on any read/authorization/setup failure.
    pub fn subscribe(
        &self,
        caller: WatchCaller,
        execution_id: &str,
        callback: WatchCallback,
    ) -> Result<WatchHandle, WatchError> {
        if execution_id.trim().is_empty() {
            return Err(WatchError::invalid_argument(
                "executionId must be a non-empty string",
            ));
        }
        let handle = {
            let mut state = self
                .inner
                .shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mount_count = state
                .subs
                .values()
                .filter(|sub| sub.caller.mount_id == caller.mount_id)
                .count();
            if mount_count >= MAX_SUBSCRIPTIONS_PER_MOUNT
                || state.subs.len() >= MAX_GLOBAL_SUBSCRIPTIONS
            {
                return Err(WatchError::new(
                    WatchErrorCode::ConcurrencyLimit,
                    "active subscription limit reached",
                ));
            }
            let id = state.next_id;
            state.next_id += 1;
            let subscription = Subscription {
                id,
                caller: caller.clone(),
                execution_id: execution_id.to_string(),
                request_id: String::new(),
                callback,
                initialized: false,
                activated: false,
                last_offered_revision: None,
                last_delivered: None,
                pending: None,
                pending_error: None,
                delivering: false,
                last_progress_emit_at: None,
            };
            state.subs.insert(id, subscription);
            WatchHandle { id, caller }
        };
        self.inner.shared.cv.notify_all();
        self.inner.complete_subscription(&handle, execution_id)
    }

    pub fn activate(&self, handle: &WatchHandle) -> Result<bool, WatchError> {
        let activated = {
            let mut state = self
                .inner
                .shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match state.subs.get_mut(&handle.id) {
                Some(sub) if sub.caller == handle.caller => {
                    sub.activated = true;
                    true
                }
                _ => false,
            }
        };
        if activated {
            self.inner.shared.cv.notify_all();
            self.pump();
        }
        Ok(activated)
    }

    /// Idempotent unsubscribe; only the owning caller handle can remove it.
    pub fn unsubscribe(&self, handle: &WatchHandle) -> bool {
        let removed = {
            let mut state = self
                .inner
                .shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match state.subs.get(&handle.id) {
                Some(sub) if sub.caller == handle.caller => {
                    state.subs.remove(&handle.id).is_some()
                }
                _ => false,
            }
        };
        if removed {
            self.inner.shared.cv.notify_all();
        }
        removed
    }

    /// Internal notification seam used by `TaskService` updates and tests.
    pub fn offer_snapshot(&self, snapshot: ExecutionSnapshot) {
        self.inner.offer_snapshot(snapshot);
    }

    /// Deliver currently due frames (also driven by the background pump).
    pub fn pump(&self) {
        let _ = self.inner.process_due(self.inner.clock.now());
    }

    /// Re-check current authorization for every active subscription.
    /// Denials are queued as error frames on the subscription and delivered
    /// in order by the serialized delivery owner; no callback is invoked here.
    pub fn revalidate(&self) {
        let subscriptions: Vec<(u64, WatchCaller, String, String)> = {
            let state = self
                .inner
                .shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state
                .subs
                .values()
                .filter(|sub| sub.initialized)
                .map(|sub| {
                    (
                        sub.id,
                        sub.caller.clone(),
                        sub.execution_id.clone(),
                        sub.request_id.clone(),
                    )
                })
                .collect()
        };
        let mut queued = false;
        for (id, caller, execution_id, request_id) in subscriptions {
            if let Err(code) =
                self.inner
                    .evaluate_live_access(&caller, &execution_id, &request_id)
            {
                let changed = {
                    let mut state = self
                        .inner
                        .shared
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    match state.subs.get_mut(&id) {
                        Some(sub) if sub.activated => {
                            if sub.pending_error.is_none() {
                                sub.pending_error = Some(PendingError {
                                    code,
                                    message: live_error_message(code).to_string(),
                                });
                            }
                            sub.pending = None;
                            true
                        }
                        Some(_) => {
                            state.subs.remove(&id);
                            true
                        }
                        None => false,
                    }
                };
                queued |= changed;
            }
        }
        if queued {
            self.inner.shared.cv.notify_all();
        }
    }

    /// Silently release all subscriptions of one mount (unmount/reload/close).
    pub fn release_mount(&self, mount_id: &str) -> usize {
        let released = {
            let mut state = self
                .inner
                .shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let ids: Vec<u64> = state
                .subs
                .values()
                .filter(|sub| sub.caller.mount_id == mount_id)
                .map(|sub| sub.id)
                .collect();
            for id in &ids {
                state.subs.remove(id);
            }
            ids.len()
        };
        if released > 0 {
            self.inner.shared.cv.notify_all();
        }
        released
    }

    /// Disconnected transport: send a `cancelled` error frame then release.
    pub fn cancel_mount(&self, mount_id: &str, message: &str) -> usize {
        self.inner.queue_mount_error(
            mount_id,
            PendingError {
                code: WatchErrorCode::Cancelled,
                message: message.to_string(),
            },
        )
    }

    /// History cleanup: send `history_gone` to every subscription of the
    /// execution and release it.
    pub fn history_cleaned(&self, execution_id: &str) -> usize {
        self.inner.fail_execution(
            execution_id,
            WatchErrorCode::HistoryGone,
            "execution history is no longer available",
        )
    }

    pub fn active_subscription_count(&self) -> usize {
        self.inner
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .subs
            .len()
    }

    pub fn active_subscriptions_for_mount(&self, mount_id: &str) -> usize {
        self.inner
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .subs
            .values()
            .filter(|sub| sub.caller.mount_id == mount_id)
            .count()
    }

    #[cfg(test)]
    fn set_subscribe_after_read_hook(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self
            .inner
            .subscribe_after_read_hook
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = hook;
    }
}

impl RequestWatchInner {
    #[cfg(test)]
    fn run_subscribe_after_read_hook(&self) {
        let hook = self
            .subscribe_after_read_hook
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    fn release_setup_placeholder(&self, handle: &WatchHandle) {
        let removed = {
            let mut state = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match state.subs.get(&handle.id) {
                Some(sub) if sub.caller == handle.caller && !sub.initialized => {
                    state.subs.remove(&handle.id).is_some()
                }
                _ => false,
            }
        };
        if removed {
            self.shared.cv.notify_all();
        }
    }

    fn complete_subscription(
        &self,
        handle: &WatchHandle,
        execution_id: &str,
    ) -> Result<WatchHandle, WatchError> {
        let snapshot = match self.tasks.get_execution(execution_id) {
            Ok(Some(snapshot)) => snapshot,
            Ok(None) => {
                self.release_setup_placeholder(handle);
                return Err(WatchError::not_found(format!(
                    "execution `{execution_id}` was not found"
                )));
            }
            Err(error) => {
                self.release_setup_placeholder(handle);
                return Err(WatchError::new(
                    WatchErrorCode::InternalError,
                    error.to_string(),
                ));
            }
        };
        #[cfg(test)]
        self.run_subscribe_after_read_hook();
        if let Err(error) = self.authorize_initial(&handle.caller, &snapshot) {
            self.release_setup_placeholder(handle);
            return Err(error);
        }

        let outcome = {
            let mut state = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mismatch = match state.subs.get(&handle.id) {
                Some(sub) if sub.caller == handle.caller && !sub.initialized => sub
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.request_id != snapshot.request_id),
                _ => {
                    return Err(WatchError::new(
                        WatchErrorCode::Cancelled,
                        "subscription setup was cancelled",
                    ))
                }
            };
            if mismatch {
                state.subs.remove(&handle.id);
                Err(WatchError::new(
                    WatchErrorCode::Cancelled,
                    "subscription setup observed a mismatched execution",
                ))
            } else {
                let sub = state
                    .subs
                    .get_mut(&handle.id)
                    .expect("placeholder checked above");
                // Merge the authoritative read with anything buffered while
                // it was in flight; keep the highest revision (including 0)
                // so a stale read never overwrites a newer terminal update.
                let keep_pending = sub
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.revision >= snapshot.revision);
                if !keep_pending {
                    sub.pending = Some(snapshot.clone());
                }
                sub.last_offered_revision = match (sub.last_offered_revision, snapshot.revision) {
                    (Some(last), revision) => Some(last.max(revision)),
                    (None, revision) => Some(revision),
                };
                sub.request_id = snapshot.request_id.clone();
                sub.initialized = true;
                Ok(handle.clone())
            }
        };
        if outcome.is_ok() {
            self.shared.cv.notify_all();
        }
        outcome
    }

    fn authorize_initial(
        &self,
        caller: &WatchCaller,
        snapshot: &ExecutionSnapshot,
    ) -> Result<(), WatchError> {
        let access = self.authorizer.access(caller, &snapshot.registration_id)?;
        match access {
            WatchAccess::Read => Ok(()),
            WatchAccess::TriggerOwned => {
                let owner = self
                    .tasks
                    .request_principal(&snapshot.request_id)
                    .map_err(|error| {
                        WatchError::new(WatchErrorCode::InternalError, error.to_string())
                    })?;
                match owner {
                    Some(owner) if owner == caller.principal => Ok(()),
                    _ => Err(WatchError::not_found(format!(
                        "execution `{}` was not found",
                        snapshot.execution_id
                    ))),
                }
            }
        }
    }

    fn evaluate_live_access(
        &self,
        caller: &WatchCaller,
        execution_id: &str,
        expected_request_id: &str,
    ) -> Result<(), WatchErrorCode> {
        let snapshot = match self.tasks.get_execution(execution_id) {
            Ok(Some(snapshot)) => snapshot,
            Ok(None) => return Err(WatchErrorCode::HistoryGone),
            Err(_) => return Err(WatchErrorCode::InternalError),
        };
        if snapshot.request_id != expected_request_id {
            return Err(WatchErrorCode::HistoryGone);
        }
        let access = match self.authorizer.access(caller, &snapshot.registration_id) {
            Ok(access) => access,
            Err(_) => return Err(WatchErrorCode::AclDenied),
        };
        match access {
            WatchAccess::Read => Ok(()),
            WatchAccess::TriggerOwned => match self.tasks.request_principal(&snapshot.request_id)
            {
                Ok(Some(owner)) if owner == caller.principal => Ok(()),
                Ok(Some(_)) => Err(WatchErrorCode::AclDenied),
                Ok(None) => Err(WatchErrorCode::HistoryGone),
                Err(_) => Err(WatchErrorCode::InternalError),
            },
        }
    }

    fn on_execution_changed(&self, execution_id: &str) {
        match self.tasks.get_execution(execution_id) {
            Ok(Some(snapshot)) => self.offer_snapshot(snapshot),
            Ok(None) => {
                let _ = self.fail_execution(
                    execution_id,
                    WatchErrorCode::HistoryGone,
                    "execution history is no longer available",
                );
            }
            Err(_) => {}
        }
    }

    fn offer_snapshot(&self, snapshot: ExecutionSnapshot) {
        {
            let mut state = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for sub in state.subs.values_mut() {
                if sub.execution_id != snapshot.execution_id || sub.pending_error.is_some() {
                    continue;
                }
                if sub.initialized && sub.request_id != snapshot.request_id {
                    continue;
                }
                if let Some(last) = sub.last_offered_revision {
                    if snapshot.revision <= last {
                        continue;
                    }
                }
                sub.last_offered_revision = Some(snapshot.revision);
                sub.pending = Some(snapshot.clone());
            }
        }
        self.shared.cv.notify_all();
    }

    fn fail_execution(
        &self,
        execution_id: &str,
        code: WatchErrorCode,
        message: &str,
    ) -> usize {
        self.queue_execution_error(
            execution_id,
            PendingError {
                code,
                message: message.to_string(),
            },
        )
    }

    fn queue_execution_error(&self, execution_id: &str, error: PendingError) -> usize {
        let count = {
            let mut state = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let ids: Vec<u64> = state
                .subs
                .values()
                .filter(|sub| sub.execution_id == execution_id)
                .map(|sub| sub.id)
                .collect();
            let mut count = 0usize;
            for id in ids {
                let remove_silently = state
                    .subs
                    .get(&id)
                    .is_some_and(|sub| !sub.initialized || !sub.activated);
                if remove_silently {
                    if state.subs.remove(&id).is_some() {
                        count += 1;
                    }
                    continue;
                }
                if let Some(sub) = state.subs.get_mut(&id) {
                    if sub.pending_error.is_none() {
                        sub.pending_error = Some(error.clone());
                    }
                    sub.pending = None;
                    count += 1;
                }
            }
            count
        };
        if count > 0 {
            self.shared.cv.notify_all();
        }
        count
    }

    fn queue_mount_error(&self, mount_id: &str, error: PendingError) -> usize {
        let count = {
            let mut state = self
                .shared
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let ids: Vec<u64> = state
                .subs
                .values()
                .filter(|sub| sub.caller.mount_id == mount_id)
                .map(|sub| sub.id)
                .collect();
            let mut count = 0usize;
            for id in ids {
                let remove_silently = state
                    .subs
                    .get(&id)
                    .is_some_and(|sub| !sub.initialized || !sub.activated);
                if remove_silently {
                    if state.subs.remove(&id).is_some() {
                        count += 1;
                    }
                    continue;
                }
                if let Some(sub) = state.subs.get_mut(&id) {
                    if sub.pending_error.is_none() {
                        sub.pending_error = Some(error.clone());
                    }
                    sub.pending = None;
                    count += 1;
                }
            }
            count
        };
        if count > 0 {
            self.shared.cv.notify_all();
        }
        count
    }

    fn process_due(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        loop {
            let (selected, next_due) = self.take_next_delivery(now);
            let Some(selected) = selected else {
                return next_due;
            };
            self.deliver_selected(selected);
        }
    }

    fn take_next_delivery(
        &self,
        now: DateTime<Utc>,
    ) -> (Option<SelectedDelivery>, Option<DateTime<Utc>>) {
        let mut state = self
            .shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut next_due: Option<DateTime<Utc>> = None;
        let ids: Vec<u64> = state.subs.keys().copied().collect();
        for id in ids {
            let candidate = {
                let Some(sub) = state.subs.get(&id) else {
                    continue;
                };
                if !sub.initialized || !sub.activated || sub.delivering {
                    continue;
                }
                if let Some(error) = sub.pending_error.clone() {
                    Some(Err(error))
                } else {
                    sub.pending.clone().map(Ok)
                }
            };
            let Some(candidate) = candidate else {
                continue;
            };
            let snapshot = match candidate {
                Err(error) => {
                    let sub = state.subs.remove(&id).expect("subscription checked above");
                    return (
                        Some(SelectedDelivery {
                            id,
                            caller: sub.caller,
                            execution_id: sub.execution_id,
                            request_id: sub.request_id,
                            callback: sub.callback,
                            kind: SelectedKind::Error(error),
                        }),
                        next_due,
                    );
                }
                Ok(snapshot) => snapshot,
            };
            let (stale, terminal, progress_only, last_progress_emit_at) = {
                let sub = state.subs.get(&id).expect("subscription checked above");
                (
                    sub.last_delivered
                        .as_ref()
                        .is_some_and(|last| snapshot.revision <= last.revision),
                    snapshot.status.is_terminal(),
                    is_progress_only(sub.last_delivered.as_ref(), &snapshot),
                    sub.last_progress_emit_at,
                )
            };
            if stale {
                if let Some(sub) = state.subs.get_mut(&id) {
                    sub.pending = None;
                }
                continue;
            }
            if progress_only && !terminal {
                if let Some(last) = last_progress_emit_at {
                    let due = last + Duration::milliseconds(PROGRESS_MIN_INTERVAL_MS);
                    if now < due {
                        if next_due.is_none_or(|current| due < current) {
                            next_due = Some(due);
                        }
                        continue;
                    }
                }
            }
            if terminal {
                let sub = state.subs.remove(&id).expect("subscription checked above");
                return (
                    Some(SelectedDelivery {
                        id,
                        caller: sub.caller,
                        execution_id: sub.execution_id,
                        request_id: sub.request_id,
                        callback: sub.callback,
                        kind: SelectedKind::Terminal(snapshot),
                    }),
                    next_due,
                );
            }
            let sub = state.subs.get_mut(&id).expect("subscription checked above");
            sub.delivering = true;
            let selected = SelectedDelivery {
                id,
                caller: sub.caller.clone(),
                execution_id: sub.execution_id.clone(),
                request_id: sub.request_id.clone(),
                callback: sub.callback.clone(),
                kind: SelectedKind::Snapshot {
                    snapshot,
                    progress_only,
                },
            };
            return (Some(selected), next_due);
        }
        (None, next_due)
    }

    fn deliver_selected(&self, selected: SelectedDelivery) {
        let SelectedDelivery {
            id,
            caller,
            execution_id,
            request_id,
            callback,
            kind,
        } = selected;
        match kind {
            SelectedKind::Error(error) => {
                invoke_callback(callback, WatchFrame::error(error.code, error.message));
                self.shared.cv.notify_all();
            }
            SelectedKind::Terminal(snapshot) => {
                let frame = match self.evaluate_live_access(&caller, &execution_id, &request_id) {
                    Ok(()) => WatchFrame::snapshot(snapshot),
                    Err(code) => WatchFrame::error(code, live_error_message(code)),
                };
                invoke_callback(callback, frame);
                self.shared.cv.notify_all();
            }
            SelectedKind::Snapshot {
                snapshot,
                progress_only,
            } => {
                let access =
                    self.evaluate_live_access(&caller, &execution_id, &request_id);
                let pre = {
                    let mut state = self
                        .shared
                        .state
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    match state.subs.get_mut(&id) {
                        Some(sub)
                            if sub.delivering
                                && sub.caller == caller
                                && sub.execution_id == execution_id
                                && sub.request_id == request_id =>
                        {
                            let error = match (sub.pending_error.take(), access) {
                                (Some(error), _) => Some(error),
                                (None, Err(code)) => Some(PendingError {
                                    code,
                                    message: live_error_message(code).to_string(),
                                }),
                                (None, Ok(())) => None,
                            };
                            if let Some(error) = error {
                                let sub = state
                                    .subs
                                    .remove(&id)
                                    .expect("subscription checked above");
                                Some(Err((sub.callback, error)))
                            } else {
                                Some(Ok(sub.callback.clone()))
                            }
                        }
                        _ => None,
                    }
                };
                match pre {
                    None => {
                        // Unsubscribed/released/superseded while authorizing:
                        // drop the stale frame without invoking the callback.
                    }
                    Some(Err((callback, error))) => {
                        self.shared.cv.notify_all();
                        invoke_callback(callback, WatchFrame::error(error.code, error.message));
                    }
                    Some(Ok(callback)) => {
                        invoke_callback(callback, WatchFrame::snapshot(snapshot.clone()));
                        let delivered_at = self.clock.now();
                        let mut state = self
                            .shared
                            .state
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if let Some(sub) = state.subs.get_mut(&id) {
                            if sub.delivering
                                && sub.caller == caller
                                && sub.execution_id == execution_id
                                && sub.request_id == request_id
                            {
                                if sub
                                    .pending
                                    .as_ref()
                                    .is_some_and(|pending| pending.revision <= snapshot.revision)
                                {
                                    sub.pending = None;
                                }
                                sub.last_delivered = Some(snapshot);
                                if progress_only {
                                    sub.last_progress_emit_at = Some(delivered_at);
                                }
                                sub.delivering = false;
                            }
                        }
                        drop(state);
                        self.shared.cv.notify_all();
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::registration_service::{
        RegisterRequest, RegistrationService, TaskPolicy,
    };
    use crate::application::request_repository::{PrincipalType, TriggerType};
    use crate::application::task_service::{
        AllowAllAuthorizer, AttemptJob, ExecutorError, ExecutorOutcome, ProgressInfo, RunControl,
        ScriptExecutor, StageInfo, SubmitRequest, TaskComponents,
    };
    use crate::domain::types::{ExecutionState, OverlapPolicy};
    use crate::infrastructure::db::Database;
    use crate::platform::windows::credentials::RequestKeyStore;
    use crate::protocol::event_parser::{EventKind, ProgressEvent, StatusEvent};
    use chrono::{DateTime, Duration, Utc};
    use serde_json::json;
    use std::collections::VecDeque;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc::{Receiver, Sender};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration as StdDuration, Instant};
    use uuid::Uuid;

    fn utc(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    struct TempEnv {
        root: PathBuf,
        data_dir: PathBuf,
        db: Arc<Database>,
    }

    impl TempEnv {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "pm-watch-{label}-{}",
                Uuid::new_v4()
            ));
            let data_dir = root.join("data");
            fs::create_dir_all(&data_dir).unwrap();
            let db = Arc::new(Database::open_file(&data_dir.join("app.db")).unwrap());
            Self {
                root,
                data_dir,
                db,
            }
        }

        fn service(&self, components: TaskComponents) -> TaskService {
            let key_store = Arc::new(RequestKeyStore::dpapi(self.data_dir.join("request_dedup.key")));
            TaskService::with_components(self.db.clone(), &self.data_dir, key_store, components)
        }
    }

    impl Drop for TempEnv {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    struct TempPackage {
        root: PathBuf,
    }

    impl TempPackage {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "pm-watch-pkg-{label}-{}",
                Uuid::new_v4()
            ));
            fs::create_dir_all(&root).unwrap();
            let manifest = json!({
                "manifestVersion": 1,
                "protocolVersion": "1.1",
                "id": format!("pm.test.watch.{label}"),
                "name": "Watch Test Task",
                "version": "1.0.0",
                "kind": "task",
                "entry": {
                    "executable": "./run.exe",
                    "args": [],
                    "workingDirectory": "."
                }
            });
            fs::write(root.join("manifest.json"), manifest.to_string()).unwrap();
            fs::write(root.join("run.exe"), "").unwrap();
            Self { root }
        }
    }

    impl Drop for TempPackage {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

        #[allow(dead_code)] // 测试支撑：注册任务辅助函数保留用于后续观察用例
fn register_task(env: &TempEnv, label: &str) -> (TempPackage, String) {
        register_task_policy(env, label, 0, 30)
    }

    fn register_task_policy(
        env: &TempEnv,
        label: &str,
        max_retries: u32,
        retry_interval: u64,
    ) -> (TempPackage, String) {
        let pkg = TempPackage::new(label);
        let policy = TaskPolicy {
            timeout_seconds: None,
            max_retries,
            retry_interval_seconds: retry_interval,
            stop_grace_seconds: 10,
            overlap_policy: OverlapPolicy::Parallel,
            max_parallel_executions: 4,
        };
        let record = RegistrationService::new(&env.db)
            .register(
                RegisterRequest::new(&pkg.root)
                    .with_trust_confirmed(true)
                    .with_task_policy(policy),
            )
            .unwrap_or_else(|error| panic!("register {label}: {error}"));
        (pkg, record.id)
    }

    struct TestClock {
        now: Mutex<DateTime<Utc>>,
    }

    impl TestClock {
        fn new(now: DateTime<Utc>) -> Self {
            Self {
                now: Mutex::new(now),
            }
        }

        fn advance_millis(&self, millis: i64) {
            *self.now.lock().unwrap() += Duration::milliseconds(millis);
        }
    }

    impl Clock for TestClock {
        fn now(&self) -> DateTime<Utc> {
            *self.now.lock().unwrap()
        }
    }

    #[derive(Default)]
    struct TestAuth {
        watch_permission: AtomicBool,
        default_access: Mutex<Option<WatchAccess>>,
        grants: Mutex<HashMap<(String, String, String), WatchAccess>>,
    }

    impl TestAuth {
        fn new() -> Self {
            Self {
                watch_permission: AtomicBool::new(true),
                default_access: Mutex::new(None),
                grants: Mutex::new(HashMap::new()),
            }
        }

        fn grant(&self, caller: &WatchCaller, registration_id: &str, access: WatchAccess) {
            self.grants.lock().unwrap().insert(
                (
                    caller.mount_id.clone(),
                    caller.principal.principal_id.clone(),
                    registration_id.to_string(),
                ),
                access,
            );
        }

        fn revoke(&self, caller: &WatchCaller, registration_id: &str) {
            self.grants.lock().unwrap().remove(&(
                caller.mount_id.clone(),
                caller.principal.principal_id.clone(),
                registration_id.to_string(),
            ));
        }

        fn allow_all(&self, access: WatchAccess) {
            *self.default_access.lock().unwrap() = Some(access);
        }

        fn set_watch_permission(&self, allowed: bool) {
            self.watch_permission.store(allowed, Ordering::SeqCst);
        }
    }

    impl WatchAuthorizer for TestAuth {
        fn access(
            &self,
            caller: &WatchCaller,
            registration_id: &str,
        ) -> Result<WatchAccess, WatchError> {
            if !self.watch_permission.load(Ordering::SeqCst) {
                return Err(WatchError::new(
                    WatchErrorCode::Forbidden,
                    "bridge.watch permission is disabled",
                ));
            }
            if let Some(access) = *self.default_access.lock().unwrap() {
                return Ok(access);
            }
            self.grants
                .lock()
                .unwrap()
                .get(&(
                    caller.mount_id.clone(),
                    caller.principal.principal_id.clone(),
                    registration_id.to_string(),
                ))
                .copied()
                .ok_or_else(|| {
                    WatchError::new(
                        WatchErrorCode::AclDenied,
                        "caller has no target grant",
                    )
                })
        }
    }

    struct WatchExecutor {
        calls: AtomicUsize,
        controls: Mutex<HashMap<String, Arc<RunControl>>>,
        waiting: Mutex<VecDeque<(String, u32, Sender<ExecutorOutcome>)>>,
        started: Mutex<usize>,
        cv: Condvar,
    }

    impl WatchExecutor {
        fn new() -> Self {
            Self {
                calls: AtomicUsize::new(0),
                controls: Mutex::new(HashMap::new()),
                waiting: Mutex::new(VecDeque::new()),
                started: Mutex::new(0),
                cv: Condvar::new(),
            }
        }

            #[allow(dead_code)] // 测试支撑：调用记录读取器保留用于后续断言
    fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        fn wait_started(&self, count: usize) {
            let deadline = Instant::now() + StdDuration::from_secs(5);
            let mut started = self.started.lock().unwrap();
            while *started < count {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    panic!("timed out waiting for {count} executor starts");
                }
                let (guard, _) = self
                    .cv
                    .wait_timeout(started, remaining)
                    .unwrap_or_else(|p| p.into_inner());
                started = guard;
            }
        }

        fn control_for(&self, execution_id: &str) -> Arc<RunControl> {
            self.controls
                .lock()
                .unwrap()
                .get(execution_id)
                .cloned()
                .unwrap_or_else(|| panic!("no control for {execution_id}"))
        }

        fn wait_ready(&self, execution_id: &str) {
            let deadline = Instant::now() + StdDuration::from_secs(5);
            loop {
                if self.controls.lock().unwrap().contains_key(execution_id) {
                    return;
                }
                if Instant::now() >= deadline {
                    panic!("timed out waiting for executor to start {execution_id}");
                }
                std::thread::sleep(StdDuration::from_millis(5));
            }
        }

        fn release(&self, execution_id: &str, outcome: ExecutorOutcome) {
            let sender = {
                let mut waiting = self.waiting.lock().unwrap();
                let pos = waiting
                    .iter()
                    .position(|(id, _, _)| id == execution_id)
                    .unwrap_or_else(|| panic!("no blocked attempt for {execution_id}"));
                waiting.remove(pos).unwrap().2
            };
            sender.send(outcome).expect("release blocked attempt");
        }
    }

    impl ScriptExecutor for WatchExecutor {
        fn execute(
            &self,
            job: AttemptJob,
            control: Arc<RunControl>,
            on_started: &(dyn Fn() + Send + Sync),
        ) -> Result<ExecutorOutcome, ExecutorError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let (tx, rx) = std::sync::mpsc::channel();
            self.waiting
                .lock()
                .unwrap()
                .push_back((job.execution_id.clone(), job.attempt_no, tx));
            self.controls
                .lock()
                .unwrap()
                .insert(job.execution_id.clone(), control.clone());
            on_started();
            {
                let mut started = self.started.lock().unwrap();
                *started += 1;
                self.cv.notify_all();
            }
            loop {
                match rx.recv_timeout(StdDuration::from_millis(20)) {
                    Ok(outcome) => return Ok(outcome),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if control.is_cancelled() {
                            return Ok(ExecutorOutcome::Exited { exit_code: 0 });
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        return Ok(ExecutorOutcome::Exited { exit_code: 0 })
                    }
                }
            }
        }
    }

    struct Fixture {
        _pkg: TempPackage,
        _env: TempEnv,
        reg: String,
        clock: Arc<TestClock>,
        service: TaskService,
        watch: RequestWatch,
        auth: Arc<TestAuth>,
        executor: Arc<WatchExecutor>,
    }

    fn fixture(label: &str) -> Fixture {
        fixture_with_policy(label, 0, 30)
    }

    fn fixture_with_policy(label: &str, max_retries: u32, retry_interval: u64) -> Fixture {
        let env = TempEnv::new(label);
        let clock = Arc::new(TestClock::new(utc("2026-06-01T12:00:00Z")));
        let (pkg, reg) = register_task_policy(&env, label, max_retries, retry_interval);
        let executor = Arc::new(WatchExecutor::new());
        let components = TaskComponents::new()
            .with_clock(clock.clone())
            .with_authorizer(Arc::new(AllowAllAuthorizer))
            .with_executor(executor.clone());
        let service = env.service(components);
        let auth = Arc::new(TestAuth::new());
        let watch = RequestWatch::new(service.clone(), auth.clone(), clock.clone());
        Fixture {
            _pkg: pkg,
            _env: env,
            reg,
            clock,
            service,
            watch,
            auth,
            executor,
        }
    }

    fn plugin_caller(mount_id: &str, principal_id: &str) -> WatchCaller {
        WatchCaller::new(
            mount_id,
            Principal::new(PrincipalType::Plugin, principal_id),
        )
    }

    fn channel_callback() -> (WatchCallback, Receiver<WatchFrame>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let cb: WatchCallback = Arc::new(move |frame| {
            let _ = tx.send(frame);
        });
        (cb, rx)
    }

    fn expect_frame(rx: &Receiver<WatchFrame>) -> WatchFrame {
        rx.recv_timeout(StdDuration::from_secs(3))
            .expect("expected a watch frame")
    }

    fn snapshot_of(frame: WatchFrame) -> ExecutionSnapshot {
        match frame {
            WatchFrame::Snapshot { execution } => *execution,
            other => panic!("expected snapshot frame, got {other:?}"),
        }
    }

    fn error_code_of(frame: WatchFrame) -> WatchErrorCode {
        match frame {
            WatchFrame::Error { code, .. } => code,
            other => panic!("expected error frame, got {other:?}"),
        }
    }

    fn wait_for_execution(
        service: &TaskService,
        execution_id: &str,
        predicate: impl Fn(&ExecutionSnapshot) -> bool,
    ) -> ExecutionSnapshot {
        let deadline = Instant::now() + StdDuration::from_secs(5);
        loop {
            if let Some(snapshot) = service.get_execution(execution_id).unwrap() {
                if predicate(&snapshot) {
                    return snapshot;
                }
            }
            if Instant::now() >= deadline {
                panic!("timed out waiting for execution {execution_id}");
            }
            std::thread::sleep(StdDuration::from_millis(10));
        }
    }

    fn submit_running(f: &Fixture, caller: &WatchCaller) -> (String, String) {
        let receipt = f
            .service
            .submit(
                SubmitRequest::new(&f.reg, caller.principal.clone())
                    .with_trigger(TriggerType::Plugin),
            )
            .unwrap();
        let execution_id = receipt.execution_id.clone().expect("started execution");
        wait_for_execution(&f.service, &execution_id, |s| {
            s.status == ExecutionState::Running
        });
        f.executor.wait_ready(&execution_id);
        (receipt.request_id, execution_id)
    }

    fn progress_event(current: f64, total: f64) -> EventKind {
        EventKind::Progress(ProgressEvent {
            current,
            total,
            message: Some(format!("step {current}")),
        })
    }

    fn cleanup(f: &Fixture, executions: &[String]) {
        let _ = f.service.stop_all();
        for execution_id in executions {
            if f.service.get_execution(execution_id).unwrap().is_some() {
                wait_for_execution(&f.service, execution_id, |s| s.status.is_terminal());
            }
        }
    }

    #[test]
    fn subscribe_enforces_watch_permission_acl_and_owner_isolation() {
        let f = fixture("auth");
        let caller_a = plugin_caller("m1", "plugin-a");
        let caller_b = plugin_caller("m2", "plugin-b");
        let (_request, exec) = submit_running(&f, &caller_a);

        let (cb, _rx) = channel_callback();
        // No target grant -> acl_denied.
        let err = f
            .watch
            .subscribe(caller_a.clone(), &exec, cb.clone())
            .unwrap_err();
        assert_eq!(err.code, WatchErrorCode::AclDenied);

        // trigger grant only watches the caller's own requests; another
        // caller gets not_found rather than leaking someone else's execution.
        f.auth.grant(&caller_a, &f.reg, WatchAccess::TriggerOwned);
        f.auth.grant(&caller_b, &f.reg, WatchAccess::TriggerOwned);
        let err = f
            .watch
            .subscribe(caller_b.clone(), &exec, cb.clone())
            .unwrap_err();
        assert_eq!(err.code, WatchErrorCode::NotFound);

        // Missing/disabled bridge.watch permission -> forbidden.
        f.auth.set_watch_permission(false);
        let err = f
            .watch
            .subscribe(caller_a.clone(), &exec, cb.clone())
            .unwrap_err();
        assert_eq!(err.code, WatchErrorCode::Forbidden);
        f.auth.set_watch_permission(true);

        // Owner with trigger grant is accepted; read grant lets other
        // callers watch.
        let handle_a = f
            .watch
            .subscribe(caller_a.clone(), &exec, cb.clone())
            .unwrap();
        f.auth.grant(&caller_b, &f.reg, WatchAccess::Read);
        let handle_b = f.watch.subscribe(caller_b.clone(), &exec, cb).unwrap();
        assert_eq!(f.watch.active_subscription_count(), 2);
        f.watch.release_mount(&caller_a.mount_id);
        f.watch.release_mount(&caller_b.mount_id);
        let _ = (handle_a, handle_b);
        cleanup(&f, &[exec]);
    }

    #[test]
    fn parallel_execution_streams_and_callers_do_not_cross_talk() {
        let f = fixture("isolation");
        let caller = plugin_caller("m1", "plugin-a");
        f.auth.grant(&caller, &f.reg, WatchAccess::TriggerOwned);
        let (_req1, exec1) = submit_running(&f, &caller);
        let (_req2, exec2) = submit_running(&f, &caller);
        assert_ne!(exec1, exec2);

        let (cb1, rx1) = channel_callback();
        let (cb2, rx2) = channel_callback();
        let h1 = f.watch.subscribe(caller.clone(), &exec1, cb1).unwrap();
        let h2 = f.watch.subscribe(caller.clone(), &exec2, cb2).unwrap();
        assert!(f.watch.activate(&h1).unwrap());
        assert!(f.watch.activate(&h2).unwrap());
        let first1 = snapshot_of(expect_frame(&rx1));
        let first2 = snapshot_of(expect_frame(&rx2));
        assert_eq!(first1.execution_id, exec1);
        assert_eq!(first2.execution_id, exec2);

        let control1 = f.executor.control_for(&exec1);
        let control2 = f.executor.control_for(&exec2);
        control1.emit_event(progress_event(10.0, 100.0));
        let frame = snapshot_of(expect_frame(&rx1));
        assert_eq!(frame.execution_id, exec1);
        assert_eq!(frame.progress.as_ref().map(|p| p.current), Some(10.0));
        assert!(
            rx2.recv_timeout(StdDuration::from_millis(80)).is_err(),
            "progress from execution 1 leaked into execution 2's stream"
        );

        control2.emit_event(progress_event(20.0, 100.0));
        let frame = snapshot_of(expect_frame(&rx2));
        assert_eq!(frame.execution_id, exec2);
        assert_eq!(frame.progress.as_ref().map(|p| p.current), Some(20.0));
        assert!(
            rx1.recv_timeout(StdDuration::from_millis(80)).is_err(),
            "progress from execution 2 leaked into execution 1's stream"
        );
        cleanup(&f, &[exec1, exec2]);
    }

    #[test]
    fn streams_status_progress_throttles_coalesces_and_pushes_terminal() {
        let f = fixture("stream");
        let caller = plugin_caller("m1", "plugin-a");
        f.auth.grant(&caller, &f.reg, WatchAccess::TriggerOwned);
        let (_req, exec) = submit_running(&f, &caller);
        let control = f.executor.control_for(&exec);

        let (cb, rx) = channel_callback();
        let handle = f.watch.subscribe(caller.clone(), &exec, cb).unwrap();
        // No frame before activation (handle hand-off barrier).
        assert!(rx.try_recv().is_err());
        assert!(f.watch.activate(&handle).unwrap());
        let initial = snapshot_of(expect_frame(&rx));
        assert_eq!(initial.execution_id, exec);
        assert_eq!(initial.status, ExecutionState::Running);
        let mut last_revision = initial.revision;

        // A status event reaches the real execution snapshot and the stream.
        control.emit_event(EventKind::Status(StatusEvent {
            message: "scanning".into(),
            phase: Some("scan".into()),
        }));
        let frame = snapshot_of(expect_frame(&rx));
        assert!(frame.revision > last_revision);
        last_revision = frame.revision;
        assert_eq!(
            frame.stage,
            Some(StageInfo {
                phase: Some("scan".into()),
                message: Some("scanning".into())
            })
        );
        let from_service = f.service.get_execution(&exec).unwrap().unwrap();
        assert_eq!(from_service.stage, frame.stage);

        // Stage updates share the same 5/s budget; wait out the window.
        f.clock.advance_millis(200);
        // First progress update after the window delivers immediately.
        control.emit_event(progress_event(1.0, 100.0));
        let frame = snapshot_of(expect_frame(&rx));
        assert!(frame.revision > last_revision);
        last_revision = frame.revision;
        assert_eq!(
            frame.progress,
            Some(ProgressInfo {
                current: 1.0,
                total: Some(100.0),
                message: Some("step 1".into())
            })
        );

        // Subsequent progress bursts inside 200ms are coalesced to the latest
        // snapshot and rate-limited to <= 5/s.
        f.clock.advance_millis(50);
        control.emit_event(progress_event(2.0, 100.0));
        control.emit_event(progress_event(3.0, 100.0));
        control.emit_event(progress_event(4.0, 100.0));
        f.watch.pump();
        assert!(
            rx.recv_timeout(StdDuration::from_millis(80)).is_err(),
            "progress frames must be throttled within 200ms"
        );
        f.clock.advance_millis(150);
        f.watch.pump();
        let frame = snapshot_of(expect_frame(&rx));
        assert!(frame.revision > last_revision);
        last_revision = frame.revision;
        assert_eq!(
            frame.progress.as_ref().map(|p| p.current),
            Some(4.0),
            "coalesced frame must skip intermediate progress and keep latest"
        );
        assert!(rx.try_recv().is_err(), "burst must collapse to one frame");

        // Terminal snapshot is never throttled even though no time advanced
        // since the last progress frame, and it auto-releases the subscription.
        f.executor.release(&exec, ExecutorOutcome::Exited { exit_code: 0 });
        let frame = snapshot_of(expect_frame(&rx));
        assert!(frame.revision > last_revision);
        assert_eq!(frame.status, ExecutionState::Succeeded);
        assert!(frame.status.is_terminal());
        assert_eq!(
            frame.progress.as_ref().map(|p| p.current),
            Some(4.0),
            "terminal snapshot keeps the latest stage/progress values"
        );
        assert_eq!(f.watch.active_subscription_count(), 0);
        assert!(!f.watch.unsubscribe(&handle), "terminal auto-released");
        // Late updates are dropped.
        control.emit_event(progress_event(5.0, 100.0));
        f.watch.pump();
        assert!(rx.recv_timeout(StdDuration::from_millis(80)).is_err());
    }

    #[test]
    fn retry_attempt_clears_stage_progress_and_stays_isolated() {
        let f = fixture_with_policy("attempt-isolation", 1, 5);
        let caller = plugin_caller("m1", "plugin-a");
        f.auth.grant(&caller, &f.reg, WatchAccess::TriggerOwned);
        let (_req, exec) = submit_running(&f, &caller);
        let control1 = f.executor.control_for(&exec);
        let (cb, rx) = channel_callback();
        let handle = f.watch.subscribe(caller.clone(), &exec, cb).unwrap();
        assert!(f.watch.activate(&handle).unwrap());
        let initial = snapshot_of(expect_frame(&rx));
        assert_eq!(initial.attempt, 1);
        let mut last_revision = initial.revision;

        control1.emit_event(progress_event(7.0, 100.0));
        let frame = snapshot_of(expect_frame(&rx));
        assert_eq!(frame.attempt, 1);
        assert_eq!(frame.progress.as_ref().map(|p| p.current), Some(7.0));
        assert!(frame.revision > last_revision);
        last_revision = frame.revision;

        // First attempt fails with a retryable non-zero exit.
        f.executor.release(&exec, ExecutorOutcome::Exited { exit_code: 1 });
        let waiting = snapshot_of(expect_frame(&rx));
        assert_eq!(waiting.status, ExecutionState::WaitingRetry);
        assert_eq!(waiting.attempt, 1);
        assert_eq!(waiting.progress.as_ref().map(|p| p.current), Some(7.0));
        assert!(waiting.revision > last_revision);
        last_revision = waiting.revision;

        // Retry begins as attempt 2: stage/progress are cleared and the old
        // attempt's progress is never carried into the new attempt.
        f.clock.advance_millis(5_000);
        assert_eq!(f.service.process_due_retries().unwrap(), 1);
        f.executor.wait_started(2);
        let second = snapshot_of(expect_frame(&rx));
        assert_eq!(second.attempt, 2);
        assert_eq!(second.status, ExecutionState::Running);
        assert_eq!(second.stage, None);
        assert_eq!(second.progress, None);
        assert!(second.revision > last_revision);
        last_revision = second.revision;

        let control2 = f.executor.control_for(&exec);
        control2.emit_event(progress_event(42.0, 100.0));
        let frame = loop {
            let snapshot = snapshot_of(expect_frame(&rx));
            assert_eq!(snapshot.attempt, 2);
            assert!(snapshot.revision > last_revision);
            last_revision = snapshot.revision;
            if snapshot.progress.as_ref().map(|p| p.current) == Some(42.0) {
                break snapshot;
            }
        };
        assert_eq!(frame.attempt, 2);
        assert_eq!(frame.progress.as_ref().map(|p| p.current), Some(42.0));

        f.executor.release(&exec, ExecutorOutcome::Exited { exit_code: 0 });
        let terminal = loop {
            let snapshot = snapshot_of(expect_frame(&rx));
            assert_eq!(snapshot.attempt, 2);
            if snapshot.status.is_terminal() {
                break snapshot;
            }
        };
        assert_eq!(terminal.status, ExecutionState::Succeeded);
        assert_eq!(terminal.attempt, 2);
        assert_eq!(terminal.progress.as_ref().map(|p| p.current), Some(42.0));
        assert_eq!(f.watch.active_subscription_count(), 0);
    }

    #[test]
    fn late_subscription_after_terminal_gets_final_snapshot_once() {
        let f = fixture("late");
        let caller = plugin_caller("m1", "plugin-a");
        f.auth.grant(&caller, &f.reg, WatchAccess::TriggerOwned);
        let (_req, exec) = submit_running(&f, &caller);
        f.executor.release(&exec, ExecutorOutcome::Exited { exit_code: 0 });
        wait_for_execution(&f.service, &exec, |s| s.status.is_terminal());
        let (cb, rx) = channel_callback();
        let handle = f.watch.subscribe(caller, &exec, cb).unwrap();
        assert!(f.watch.activate(&handle).unwrap());
        let frame = snapshot_of(expect_frame(&rx));
        assert_eq!(frame.execution_id, exec);
        assert_eq!(frame.status, ExecutionState::Succeeded);
        assert!(frame.finished_at.is_some());
        assert_eq!(f.watch.active_subscription_count(), 0);
        f.watch.pump();
        assert!(rx.recv_timeout(StdDuration::from_millis(80)).is_err());
        assert!(!f.watch.unsubscribe(&handle));
    }

    #[test]
    fn revision_guard_drops_stale_and_duplicate_snapshots() {
        let f = fixture("revision");
        let caller = plugin_caller("m1", "plugin-a");
        f.auth.grant(&caller, &f.reg, WatchAccess::TriggerOwned);
        let (_req, exec) = submit_running(&f, &caller);
        let (cb, rx) = channel_callback();
        let handle = f.watch.subscribe(caller, &exec, cb).unwrap();
        assert!(f.watch.activate(&handle).unwrap());
        let base = snapshot_of(expect_frame(&rx));

        let mut high = base.clone();
        high.revision = base.revision + 2;
        high.stage = Some(StageInfo {
            phase: Some("phase".into()),
            message: Some("high".into()),
        });
        high.progress = Some(ProgressInfo {
            current: 90.0,
            total: Some(100.0),
            message: None,
        });
        f.watch.offer_snapshot(high.clone());
        f.watch.pump();
        let received = snapshot_of(expect_frame(&rx));
        assert_eq!(received.revision, high.revision);
        assert_eq!(received.progress.as_ref().map(|p| p.current), Some(90.0));

        let mut stale = base.clone();
        stale.revision = base.revision + 1;
        stale.progress = Some(ProgressInfo {
            current: 50.0,
            total: Some(100.0),
            message: None,
        });
        f.watch.offer_snapshot(stale);
        f.watch.pump();
        assert!(
            rx.recv_timeout(StdDuration::from_millis(80)).is_err(),
            "an older revision must not overwrite a newer snapshot"
        );
        // Duplicate revision is ignored as well.
        f.watch.offer_snapshot(high);
        f.watch.pump();
        assert!(rx.recv_timeout(StdDuration::from_millis(80)).is_err());
        cleanup(&f, &[exec]);
    }

    #[test]
    fn revocation_sends_acl_denied_releases_and_blocks_further_frames() {
        let f = fixture("revoke");
        let caller = plugin_caller("m1", "plugin-a");
        f.auth.grant(&caller, &f.reg, WatchAccess::TriggerOwned);
        let (_req, exec) = submit_running(&f, &caller);
        let control = f.executor.control_for(&exec);
        let (cb, rx) = channel_callback();
        let handle = f.watch.subscribe(caller.clone(), &exec, cb.clone()).unwrap();
        assert!(f.watch.activate(&handle).unwrap());
        let _ = snapshot_of(expect_frame(&rx));

        // Explicit revalidate after target ACL revocation sends acl_denied
        // and releases the subscription.
        f.auth.revoke(&caller, &f.reg);
        f.watch.revalidate();
        assert_eq!(error_code_of(expect_frame(&rx)), WatchErrorCode::AclDenied);
        assert_eq!(f.watch.active_subscription_count(), 0);
        control.emit_event(progress_event(10.0, 100.0));
        f.watch.pump();
        assert!(rx.recv_timeout(StdDuration::from_millis(80)).is_err());

        // Revocation detected during delivery: a pending progress frame turns
        // into acl_denied and releases instead of leaking the snapshot.
        f.auth.grant(&caller, &f.reg, WatchAccess::TriggerOwned);
        let (cb2, rx2) = channel_callback();
        let handle2 = f.watch.subscribe(caller.clone(), &exec, cb2).unwrap();
        assert!(f.watch.activate(&handle2).unwrap());
        let _ = snapshot_of(expect_frame(&rx2));
        f.auth.revoke(&caller, &f.reg);
        control.emit_event(progress_event(20.0, 100.0));
        assert_eq!(error_code_of(expect_frame(&rx2)), WatchErrorCode::AclDenied);
        assert_eq!(f.watch.active_subscription_count(), 0);

        // Disabled bridge.watch permission is also treated as a revocation.
        f.auth.grant(&caller, &f.reg, WatchAccess::TriggerOwned);
        let (cb3, rx3) = channel_callback();
        let handle3 = f.watch.subscribe(caller.clone(), &exec, cb3).unwrap();
        assert!(f.watch.activate(&handle3).unwrap());
        let _ = snapshot_of(expect_frame(&rx3));
        f.auth.set_watch_permission(false);
        f.watch.revalidate();
        assert_eq!(error_code_of(expect_frame(&rx3)), WatchErrorCode::AclDenied);
        assert_eq!(f.watch.active_subscription_count(), 0);
        f.auth.set_watch_permission(true);
        cleanup(&f, &[exec]);
    }

    #[test]
    fn mount_release_drops_late_frames_and_disconnect_sends_cancelled() {
        let f = fixture("mount");
        let caller = plugin_caller("m1", "plugin-a");
        f.auth.grant(&caller, &f.reg, WatchAccess::TriggerOwned);
        let (_req, exec) = submit_running(&f, &caller);
        let control = f.executor.control_for(&exec);

        let (cb, rx) = channel_callback();
        let handle = f.watch.subscribe(caller.clone(), &exec, cb).unwrap();
        assert!(f.watch.activate(&handle).unwrap());
        let _ = snapshot_of(expect_frame(&rx));

        // Unmount/reload: silent release, late frames dropped, re-subscribe
        // and query still work.
        assert_eq!(f.watch.release_mount(&caller.mount_id), 1);
        assert_eq!(f.watch.active_subscription_count(), 0);
        control.emit_event(progress_event(10.0, 100.0));
        f.watch.pump();
        assert!(rx.recv_timeout(StdDuration::from_millis(80)).is_err());
        assert!(f.service.get_execution(&exec).unwrap().is_some());
        let (cb2, rx2) = channel_callback();
        let handle2 = f.watch.subscribe(caller.clone(), &exec, cb2).unwrap();
        assert!(f.watch.activate(&handle2).unwrap());
        let _ = snapshot_of(expect_frame(&rx2));

        // Disconnected transport sends a cancelled error frame then releases.
        assert_eq!(f.watch.cancel_mount(&caller.mount_id, "disconnected"), 1);
        assert_eq!(error_code_of(expect_frame(&rx2)), WatchErrorCode::Cancelled);
        assert_eq!(f.watch.active_subscription_count(), 0);
        assert_eq!(f.watch.cancel_mount(&caller.mount_id, "again"), 0);
        cleanup(&f, &[exec]);
    }

    #[test]
    fn history_cleanup_sends_history_gone_and_releases() {
        let f = fixture("history");
        let caller = plugin_caller("m1", "plugin-a");
        f.auth.grant(&caller, &f.reg, WatchAccess::TriggerOwned);
        let (_req, exec) = submit_running(&f, &caller);
        let control = f.executor.control_for(&exec);
        let (cb, rx) = channel_callback();
        let handle = f.watch.subscribe(caller.clone(), &exec, cb).unwrap();
        assert!(f.watch.activate(&handle).unwrap());
        let _ = snapshot_of(expect_frame(&rx));

        assert_eq!(f.watch.history_cleaned(&exec), 1);
        assert_eq!(error_code_of(expect_frame(&rx)), WatchErrorCode::HistoryGone);
        assert_eq!(f.watch.active_subscription_count(), 0);
        control.emit_event(progress_event(10.0, 100.0));
        f.watch.pump();
        assert!(rx.recv_timeout(StdDuration::from_millis(80)).is_err());
        cleanup(&f, &[exec]);
    }

    #[test]
    fn subscription_limits_enforce_per_mount_and_global_caps() {
        let f = fixture("limits");
        let caller = plugin_caller("mount-0", "plugin-a");
        f.auth.allow_all(WatchAccess::Read);
        let (_req, exec) = submit_running(&f, &caller);
        let noop: WatchCallback = Arc::new(|_| {});

        for _ in 0..MAX_SUBSCRIPTIONS_PER_MOUNT {
            f.watch
                .subscribe(caller.clone(), &exec, noop.clone())
                .unwrap();
        }
        assert_eq!(
            f.watch.active_subscriptions_for_mount("mount-0"),
            MAX_SUBSCRIPTIONS_PER_MOUNT
        );
        let err = f
            .watch
            .subscribe(caller.clone(), &exec, noop.clone())
            .unwrap_err();
        assert_eq!(err.code, WatchErrorCode::ConcurrencyLimit);

        // Fill the global cap with one subscription per extra mount.
        let mut index = 0usize;
        while f.watch.active_subscription_count() < MAX_GLOBAL_SUBSCRIPTIONS {
            let extra = plugin_caller(&format!("fill-{index}"), "plugin-a");
            f.watch.subscribe(extra, &exec, noop.clone()).unwrap();
            index += 1;
        }
        assert_eq!(
            f.watch.active_subscription_count(),
            MAX_GLOBAL_SUBSCRIPTIONS
        );
        let overflow = plugin_caller("fill-overflow", "plugin-a");
        let err = f
            .watch
            .subscribe(overflow, &exec, noop.clone())
            .unwrap_err();
        assert_eq!(err.code, WatchErrorCode::ConcurrencyLimit);

        // Releasing a mount frees its slots and allows new subscriptions.
        assert_eq!(f.watch.release_mount("mount-0"), MAX_SUBSCRIPTIONS_PER_MOUNT);
        let _freed = f
            .watch
            .subscribe(caller, &exec, noop)
            .unwrap();
        assert_eq!(
            f.watch.active_subscription_count(),
            MAX_GLOBAL_SUBSCRIPTIONS - MAX_SUBSCRIPTIONS_PER_MOUNT + 1
        );
        cleanup(&f, &[exec]);
    }

    #[test]
    fn activation_barrier_unsubscribe_and_handle_isolation() {
        let f = fixture("barrier");
        let caller_a = plugin_caller("m1", "plugin-a");
        let caller_b = plugin_caller("m2", "plugin-b");
        f.auth.grant(&caller_a, &f.reg, WatchAccess::TriggerOwned);
        f.auth.grant(&caller_b, &f.reg, WatchAccess::Read);
        let (_req, exec) = submit_running(&f, &caller_a);
        let control = f.executor.control_for(&exec);

        let (cb, rx) = channel_callback();
        let handle = f.watch
            .subscribe(caller_a.clone(), &exec, cb)
            .unwrap();
        // Emit a newer snapshot before activation; it must be buffered, not
        // delivered, and delivered as the first frame after activation.
        control.emit_event(progress_event(5.0, 100.0));
        wait_for_execution(&f.service, &exec, |s| {
            s.progress.as_ref().map(|p| p.current) == Some(5.0)
        });
        f.watch.pump();
        assert!(
            rx.recv_timeout(StdDuration::from_millis(80)).is_err(),
            "first frame must wait for activation"
        );
        assert!(f.watch.activate(&handle).unwrap());
        let first = snapshot_of(expect_frame(&rx));
        assert_eq!(first.progress.as_ref().map(|p| p.current), Some(5.0));

        // Forged handle from another caller cannot unsubscribe this stream.
        let forged = WatchHandle {
            id: handle.id,
            caller: caller_b.clone(),
        };
        assert!(!f.watch.unsubscribe(&forged));
        assert_eq!(f.watch.active_subscription_count(), 1);

        // Unsubscribe is idempotent and drops late frames.
        assert!(f.watch.unsubscribe(&handle));
        assert!(!f.watch.unsubscribe(&handle));
        assert_eq!(f.watch.active_subscription_count(), 0);
        control.emit_event(progress_event(6.0, 100.0));
        f.watch.pump();
        assert!(rx.recv_timeout(StdDuration::from_millis(80)).is_err());
        cleanup(&f, &[exec]);
    }

    #[test]
    fn slow_callback_is_serialized_across_pump_background_and_terminal() {
        let f = fixture("serial-terminal");
        let caller = plugin_caller("m1", "plugin-a");
        f.auth.grant(&caller, &f.reg, WatchAccess::TriggerOwned);
        let (_req, exec) = submit_running(&f, &caller);
        let control = f.executor.control_for(&exec);
        let slow = SlowCallback::new(2, None);
        let handle = f
            .watch
            .subscribe(caller.clone(), &exec, slow.callback())
            .unwrap();
        assert!(f.watch.activate(&handle).unwrap());
        slow.wait_calls(1);
        assert_eq!(slow.calls(), 1, "initial frame delivered");

        control.emit_event(progress_event(1.0, 100.0));
        slow.wait_blocked();
        assert_eq!(slow.calls(), 2);

        // Terminal commits while the second callback is still running.
        f.executor.release(&exec, ExecutorOutcome::Exited { exit_code: 0 });
        wait_for_execution(&f.service, &exec, |s| s.status.is_terminal());
        wait_pending_terminal(&f.watch, &exec, &slow);
        // Concurrent pump must not invoke another callback for this
        // subscription while the in-flight callback has not returned.
        f.watch.pump();
        let calls_while_blocked = slow.calls();
        let max_while_blocked = slow.max_active();

        slow.release_blocked();
        if calls_while_blocked == 2 {
            // In the fixed implementation the terminal frame is delivered
            // only after the slow callback returns.
            wait_until(
                || {
                    f.watch.pump();
                    slow.calls() >= 3
                },
                "terminal frame after slow callback returns",
            );
        }
        assert_eq!(
            calls_while_blocked, 2,
            "no callback may overlap the in-flight callback"
        );
        assert_eq!(
            max_while_blocked, 1,
            "at most one callback per subscription may run at a time"
        );
        assert_eq!(slow.max_active(), 1);
        assert_eq!(slow.calls(), 3, "terminal frame delivered exactly once");
        let terminal = snapshot_of(slow.frame(2));
        assert_eq!(terminal.execution_id, exec);
        assert_eq!(terminal.status, ExecutionState::Succeeded);
        assert!(terminal.status.is_terminal());
        assert_eq!(f.watch.active_subscription_count(), 0);
        f.watch.pump();
        assert_eq!(slow.calls(), 3, "no frames after terminal auto-release");
    }

    #[test]
    fn slow_callback_serializes_revocation_error_and_drops_after_unmount() {
        let f = fixture("serial-revoke");
        let caller = plugin_caller("m1", "plugin-a");
        f.auth.grant(&caller, &f.reg, WatchAccess::TriggerOwned);
        let (_req, exec) = submit_running(&f, &caller);
        let control = f.executor.control_for(&exec);
        let slow = SlowCallback::new(2, None);
        let handle = f
            .watch
            .subscribe(caller.clone(), &exec, slow.callback())
            .unwrap();
        assert!(f.watch.activate(&handle).unwrap());
        control.emit_event(progress_event(1.0, 100.0));
        slow.wait_blocked();

        // Revocation while the slow callback is running must queue the
        // acl_denied frame behind it, never invoke it concurrently.
        f.auth.revoke(&caller, &f.reg);
        f.watch.revalidate();
        let calls_after_revoke = slow.calls();
        let max_after_revoke = slow.max_active();
        slow.release_blocked();
        if calls_after_revoke == 2 {
            wait_until(
                || {
                    f.watch.pump();
                    slow.calls() >= 3
                },
                "acl_denied frame after slow callback returns",
            );
        }
        assert_eq!(
            calls_after_revoke, 2,
            "revocation error must wait for the in-flight callback"
        );
        assert_eq!(max_after_revoke, 1);
        assert_eq!(slow.max_active(), 1);
        assert_eq!(slow.calls(), 3);
        assert_eq!(
            error_code_of(slow.frame(2)),
            WatchErrorCode::AclDenied,
            "error frame must follow the in-flight snapshot once"
        );
        assert_eq!(f.watch.active_subscription_count(), 0);
        f.watch.pump();
        assert_eq!(slow.calls(), 3);

        // Unmount/release drops the pending frame even when a callback is
        // still in flight; no callback or pending frame may survive it.
        let f = fixture("serial-unmount");
        let caller = plugin_caller("m1", "plugin-a");
        f.auth.grant(&caller, &f.reg, WatchAccess::TriggerOwned);
        let (_req, exec) = submit_running(&f, &caller);
        let control = f.executor.control_for(&exec);
        let slow = SlowCallback::new(2, None);
        let handle = f
            .watch
            .subscribe(caller.clone(), &exec, slow.callback())
            .unwrap();
        assert!(f.watch.activate(&handle).unwrap());
        control.emit_event(progress_event(1.0, 100.0));
        slow.wait_blocked();
        f.clock.advance_millis(200);
        control.emit_event(progress_event(2.0, 100.0));
        f.watch.pump();
        let calls_before_unmount = slow.calls();
        let max_before_unmount = slow.max_active();
        assert_eq!(f.watch.release_mount(&caller.mount_id), 1);
        assert_eq!(f.watch.active_subscription_count(), 0);
        slow.release_blocked();
        f.watch.pump();
        assert_eq!(
            calls_before_unmount, 2,
            "pending snapshot must not overlap the slow callback"
        );
        assert_eq!(max_before_unmount, 1);
        assert_eq!(slow.calls(), 2, "released subscription drops pending frames");
        assert_eq!(slow.max_active(), 1);
        cleanup(&f, &[exec]);
    }

    #[test]
    fn callback_panic_does_not_stall_or_leak_delivery() {
        let f = fixture("panic-callback");
        let caller = plugin_caller("m1", "plugin-a");
        f.auth.grant(&caller, &f.reg, WatchAccess::TriggerOwned);
        let (_req, exec) = submit_running(&f, &caller);
        let control = f.executor.control_for(&exec);
        let slow = SlowCallback::new(0, Some(2));
        let handle = f
            .watch
            .subscribe(caller.clone(), &exec, slow.callback())
            .unwrap();
        assert!(f.watch.activate(&handle).unwrap());
        // Activate triggers delivery, but the background dispatcher may claim
        // the frame first; wait for the callback instead of assuming the
        // synchronous pump finished it before activate returned.
        slow.wait_calls(1);
        assert_eq!(slow.calls(), 1);

        control.emit_event(progress_event(1.0, 100.0));
        slow.wait_calls(2);
        f.executor.release(&exec, ExecutorOutcome::Exited { exit_code: 0 });
        wait_for_execution(&f.service, &exec, |s| s.status.is_terminal());
        wait_until(
            || {
                f.watch.pump();
                slow.calls() >= 3
            },
            "terminal frame after panicking callback",
        );
        let terminal = snapshot_of(slow.frame(2));
        assert_eq!(terminal.status, ExecutionState::Succeeded);
        assert_eq!(slow.max_active(), 1);
        assert_eq!(f.watch.active_subscription_count(), 0);
        f.watch.pump();
        assert_eq!(slow.calls(), 3);
    }

    #[test]
    fn callback_can_reenter_pump_and_unsubscribe_without_deadlock() {
        let f = fixture("reentrant");
        let caller = plugin_caller("m1", "plugin-a");
        f.auth.grant(&caller, &f.reg, WatchAccess::TriggerOwned);
        let (_req, exec) = submit_running(&f, &caller);
        let control = f.executor.control_for(&exec);
        let watch = f.watch.clone();
        let handle_cell: Arc<Mutex<Option<WatchHandle>>> = Arc::new(Mutex::new(None));
        let probe = ReentrantProbe::new();
        let callback: WatchCallback = {
            let watch = watch.clone();
            let handle_cell = handle_cell.clone();
            let probe = probe.clone();
            Arc::new(move |_frame: WatchFrame| {
                let call_no = probe.begin_call();
                // Re-enter pump from inside the callback every time.
                watch.pump();
                if call_no == 2 {
                    let handle = handle_cell.lock().unwrap().clone();
                    if let Some(handle) = handle {
                        let result = watch.unsubscribe(&handle);
                        probe.record_unsubscribe(result);
                    }
                }
                probe.finish_call();
            })
        };
        let handle = watch.subscribe(caller.clone(), &exec, callback).unwrap();
        *handle_cell.lock().unwrap() = Some(handle.clone());
        assert!(watch.activate(&handle).unwrap());
        // `activate` triggers delivery, but a concurrent background pump may
        // claim the frame first; wait for the callback signal instead of
        // assuming the synchronous pump finished before activate returned.
        probe.wait_until("initial reentrant callback", |state| state.completed >= 1);
        assert_eq!(probe.calls(), 1);
        assert_eq!(watch.active_subscription_count(), 1);

        control.emit_event(progress_event(1.0, 100.0));
        f.watch.pump();
        probe.wait_until("reentrant callback to unsubscribe", |state| {
            state.completed >= 2 && state.unsubscribe.is_some()
        });
        assert_eq!(probe.unsubscribe(), Some(true));
        assert_eq!(watch.active_subscription_count(), 0);
        assert_eq!(probe.calls(), 2);
        control.emit_event(progress_event(2.0, 100.0));
        f.watch.pump();
        assert_eq!(probe.calls(), 2);
        cleanup(&f, &[exec]);
    }

    #[test]
    fn watch_frame_json_matches_bridge_shape() {
        let f = fixture("json");
        let caller = plugin_caller("m1", "plugin-a");
        f.auth.grant(&caller, &f.reg, WatchAccess::TriggerOwned);
        let (_req, exec) = submit_running(&f, &caller);
        let (cb, rx) = channel_callback();
        let handle = f.watch.subscribe(caller, &exec, cb).unwrap();
        assert!(f.watch.activate(&handle).unwrap());
        let frame = expect_frame(&rx);
        let value = serde_json::to_value(&frame).unwrap();
        assert_eq!(value["type"], "snapshot");
        assert_eq!(value["execution"]["executionId"], exec);
        assert!(value["execution"].get("failureReason").is_none());
        let error = WatchFrame::error(WatchErrorCode::AclDenied, "denied");
        let value = serde_json::to_value(&error).unwrap();
        assert_eq!(value["type"], "error");
        assert_eq!(value["code"], "acl_denied");
        cleanup(&f, &[exec]);
    }

    #[test]
    fn terminal_committed_between_initial_read_and_activation_is_delivered_once() {
        let f = fixture("b1-read-race");
        let caller = plugin_caller("m1", "plugin-a");
        f.auth.grant(&caller, &f.reg, WatchAccess::TriggerOwned);
        let (_req, exec) = submit_running(&f, &caller);
        let hook = {
            let executor = f.executor.clone();
            let service = f.service.clone();
            let exec = exec.clone();
            Arc::new(move || {
                executor.release(&exec, ExecutorOutcome::Exited { exit_code: 0 });
                wait_for_execution(&service, &exec, |s| s.status.is_terminal());
            })
        };
        f.watch.set_subscribe_after_read_hook(Some(hook));
        let (cb, rx) = channel_callback();
        let result = f.watch.subscribe(caller.clone(), &exec, cb);
        f.watch.set_subscribe_after_read_hook(None);
        let handle = result.unwrap();

        assert!(
            rx.try_recv().is_err(),
            "no callback may fire before the handle is delivered and activated"
        );
        assert!(f.watch.activate(&handle).unwrap());
        let frame = snapshot_of(expect_frame(&rx));
        assert_eq!(frame.execution_id, exec);
        assert_eq!(frame.status, ExecutionState::Succeeded);
        assert!(frame.status.is_terminal());
        assert!(frame.finished_at.is_some());
        assert!(
            rx.recv_timeout(StdDuration::from_millis(80)).is_err(),
            "the terminal snapshot must be delivered exactly once"
        );
        assert_eq!(f.watch.active_subscription_count(), 0);
        assert!(!f.watch.unsubscribe(&handle));
    }

    #[derive(Default)]
    struct ReentrantState {
        calls: usize,
        completed: usize,
        unsubscribe: Option<bool>,
    }

    struct ReentrantProbe {
        state: Mutex<ReentrantState>,
        cv: Condvar,
    }

    impl ReentrantProbe {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new(ReentrantState::default()),
                cv: Condvar::new(),
            })
        }

        fn begin_call(&self) -> usize {
            let mut state = self.state.lock().unwrap();
            state.calls += 1;
            let call_no = state.calls;
            self.cv.notify_all();
            call_no
        }

        fn record_unsubscribe(&self, result: bool) {
            let mut state = self.state.lock().unwrap();
            state.unsubscribe = Some(result);
            self.cv.notify_all();
        }

        fn finish_call(&self) {
            let mut state = self.state.lock().unwrap();
            state.completed += 1;
            self.cv.notify_all();
        }

        fn calls(&self) -> usize {
            self.state.lock().unwrap().calls
        }

        fn unsubscribe(&self) -> Option<bool> {
            self.state.lock().unwrap().unsubscribe
        }

        fn wait_until(&self, label: &str, mut predicate: impl FnMut(&ReentrantState) -> bool) {
            let deadline = Instant::now() + TEST_WAIT_LIMIT;
            let mut state = self.state.lock().unwrap();
            while !predicate(&state) {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    panic!("timed out waiting for {label}");
                }
                let (guard, _) = self
                    .cv
                    .wait_timeout(state, remaining)
                    .unwrap_or_else(|p| p.into_inner());
                state = guard;
            }
        }
    }

    struct SlowCallback {
        frames: Mutex<Vec<WatchFrame>>,
        frames_cv: Condvar,
        active: AtomicUsize,
        max_active: AtomicUsize,
        block_on_call: usize,
        entered: Mutex<bool>,
        entered_cv: Condvar,
        released: Mutex<bool>,
        released_cv: Condvar,
        panic_on_call: Option<usize>,
    }

    impl SlowCallback {
        fn new(block_on_call: usize, panic_on_call: Option<usize>) -> Arc<Self> {
            Arc::new(Self {
                frames: Mutex::new(Vec::new()),
                frames_cv: Condvar::new(),
                active: AtomicUsize::new(0),
                max_active: AtomicUsize::new(0),
                block_on_call,
                entered: Mutex::new(false),
                entered_cv: Condvar::new(),
                released: Mutex::new(false),
                released_cv: Condvar::new(),
                panic_on_call,
            })
        }

        fn callback(self: &Arc<Self>) -> WatchCallback {
            let state = self.clone();
            Arc::new(move |frame: WatchFrame| {
                let active = state.active.fetch_add(1, Ordering::SeqCst) + 1;
                state.max_active.fetch_max(active, Ordering::SeqCst);
                let call_no = {
                    let mut frames = state.frames.lock().unwrap();
                    frames.push(frame);
                    state.frames_cv.notify_all();
                    frames.len()
                };
                if state.block_on_call == call_no {
                    {
                        let mut entered = state.entered.lock().unwrap();
                        *entered = true;
                        state.entered_cv.notify_all();
                    }
                    let mut released = state.released.lock().unwrap();
                    while !*released {
                        released = state
                            .released_cv
                            .wait(released)
                            .unwrap_or_else(|p| p.into_inner());
                    }
                }
                state.active.fetch_sub(1, Ordering::SeqCst);
                if state.panic_on_call == Some(call_no) {
                    panic!("slow callback panic in test");
                }
            })
        }

        fn wait_blocked(&self) {
            let deadline = Instant::now() + TEST_WAIT_LIMIT;
            let mut entered = self.entered.lock().unwrap();
            while !*entered {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    panic!("timed out waiting for slow callback to block");
                }
                let (guard, _) = self
                    .entered_cv
                    .wait_timeout(entered, remaining)
                    .unwrap_or_else(|p| p.into_inner());
                entered = guard;
            }
        }

        fn wait_calls(&self, expected: usize) {
            let deadline = Instant::now() + TEST_WAIT_LIMIT;
            let mut frames = self.frames.lock().unwrap();
            while frames.len() < expected {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    panic!(
                        "timed out waiting for at least {expected} callback calls (observed {})",
                        frames.len()
                    );
                }
                let (guard, _) = self
                    .frames_cv
                    .wait_timeout(frames, remaining)
                    .unwrap_or_else(|p| p.into_inner());
                frames = guard;
            }
        }

        fn release_blocked(&self) {
            *self.released.lock().unwrap() = true;
            self.released_cv.notify_all();
        }

        fn calls(&self) -> usize {
            self.frames.lock().unwrap().len()
        }

        fn max_active(&self) -> usize {
            self.max_active.load(Ordering::SeqCst)
        }

        fn frame(&self, index: usize) -> WatchFrame {
            self.frames.lock().unwrap()[index].clone()
        }
    }

    /// Generous ceiling for waits on async worker progress: under a full
    /// parallel test run the background threads can be starved for seconds.
    const TEST_WAIT_LIMIT: StdDuration = StdDuration::from_secs(30);

    fn wait_until(mut condition: impl FnMut() -> bool, label: &str) {
        let deadline = Instant::now() + TEST_WAIT_LIMIT;
        loop {
            if condition() {
                return;
            }
            if Instant::now() >= deadline {
                panic!("timed out waiting for {label}");
            }
            std::thread::sleep(StdDuration::from_millis(5));
        }
    }

    fn wait_pending_terminal(watch: &RequestWatch, execution_id: &str, slow: &SlowCallback) {
        wait_until(
            || {
                let has_terminal = {
                    let state = watch
                        .inner
                        .shared
                        .state
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    state.subs.values().any(|sub| {
                        sub.execution_id == execution_id
                            && sub
                                .pending
                                .as_ref()
                                .is_some_and(|pending| pending.status.is_terminal())
                    })
                };
                has_terminal || slow.calls() >= 3
            },
            "terminal snapshot to be offered or delivered",
        );
    }

    struct BlockingAuth {
        entered: Mutex<bool>,
        entered_cv: Condvar,
        released: Mutex<bool>,
        released_cv: Condvar,
    }

    impl BlockingAuth {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                entered: Mutex::new(false),
                entered_cv: Condvar::new(),
                released: Mutex::new(false),
                released_cv: Condvar::new(),
            })
        }

        fn wait_entered(&self) {
            let deadline = Instant::now() + TEST_WAIT_LIMIT;
            let mut entered = self.entered.lock().unwrap();
            while !*entered {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    panic!("authorizer was not entered");
                }
                let (guard, _) = self
                    .entered_cv
                    .wait_timeout(entered, remaining)
                    .unwrap_or_else(|p| p.into_inner());
                entered = guard;
            }
        }

        fn release(&self) {
            *self.released.lock().unwrap() = true;
            self.released_cv.notify_all();
        }
    }

    impl WatchAuthorizer for BlockingAuth {
        fn access(
            &self,
            _caller: &WatchCaller,
            _registration_id: &str,
        ) -> Result<WatchAccess, WatchError> {
            {
                let mut entered = self.entered.lock().unwrap();
                *entered = true;
                self.entered_cv.notify_all();
            }
            let mut released = self.released.lock().unwrap();
            while !*released {
                released = self
                    .released_cv
                    .wait(released)
                    .unwrap_or_else(|p| p.into_inner());
            }
            Ok(WatchAccess::Read)
        }
    }

    #[test]
    fn subscribe_holds_no_state_lock_across_authorizer_or_db() {
        let f = fixture("no-lock");
        let caller = plugin_caller("m1", "plugin-a");
        let (_req, exec) = submit_running(&f, &caller);
        let auth = BlockingAuth::new();
        let watch = RequestWatch::new(f.service.clone(), auth.clone(), f.clock.clone());
        let (cb, rx) = channel_callback();
        let subscribe_watch = watch.clone();
        let subscribe_caller = caller.clone();
        let subscribe_exec = exec.clone();
        let subscriber = std::thread::spawn(move || {
            subscribe_watch.subscribe(subscribe_caller, &subscribe_exec, cb)
        });
        auth.wait_entered();

        // While the authorizer is blocked, the placeholder is reserved and
        // observable without waiting on any subscription lock.
        let (probe_tx, probe_rx) = std::sync::mpsc::channel();
        let probe_watch = watch.clone();
        std::thread::spawn(move || {
            let _ = probe_tx.send(probe_watch.active_subscription_count());
        });
        let while_blocked = probe_rx.recv_timeout(StdDuration::from_millis(200)).ok();
        auth.release();
        let handle = subscriber.join().unwrap().unwrap();
        assert_eq!(
            while_blocked,
            Some(1),
            "subscription state lock must not be held across authorizer/DB calls"
        );
        assert!(
            rx.try_recv().is_err(),
            "no callback may fire before activate"
        );
        assert!(watch.activate(&handle).unwrap());
        let frame = snapshot_of(expect_frame(&rx));
        assert_eq!(frame.execution_id, exec);
        watch.release_mount(&caller.mount_id);
        cleanup(&f, &[exec]);
    }

    #[test]
    fn initial_revision_zero_is_accepted_merged_and_delivered() {
        let f = fixture("rev0");
        let caller = plugin_caller("m1", "plugin-a");
        f.auth.grant(&caller, &f.reg, WatchAccess::TriggerOwned);
        let (_req, exec) = submit_running(&f, &caller);
        let components = TaskComponents::new()
            .with_clock(f.clock.clone())
            .with_authorizer(Arc::new(AllowAllAuthorizer))
            .with_executor(f.executor.clone());
        let restarted = f._env.service(components);
        let watch = RequestWatch::new(restarted, f.auth.clone(), f.clock.clone());
        let (cb, rx) = channel_callback();
        let handle = watch.subscribe(caller.clone(), &exec, cb).unwrap();
        assert!(watch.activate(&handle).unwrap());
        let first = snapshot_of(expect_frame(&rx));
        assert_eq!(first.execution_id, exec);
        assert_eq!(
            first.revision, 0,
            "initial revision 0 must not be treated as a missing sentinel"
        );
        assert_eq!(first.status, ExecutionState::Running);

        let mut next = first.clone();
        next.revision = 1;
        next.stage = Some(StageInfo {
            phase: Some("phase".into()),
            message: Some("next".into()),
        });
        watch.offer_snapshot(next.clone());
        watch.pump();
        let received = snapshot_of(expect_frame(&rx));
        assert_eq!(received.revision, 1);
        assert_eq!(received.stage, next.stage);

        watch.offer_snapshot(first);
        watch.pump();
        assert!(
            rx.recv_timeout(StdDuration::from_millis(80)).is_err(),
            "revision 0 must not overwrite a newer revision"
        );
        watch.release_mount(&caller.mount_id);
        assert_eq!(watch.active_subscription_count(), 0);
        cleanup(&f, &[exec]);
    }

    #[test]
    fn setup_failures_release_reservation_and_quota_without_callbacks() {
        let f = fixture("setup-fail");
        let caller = plugin_caller("m1", "plugin-a");
        f.auth.grant(&caller, &f.reg, WatchAccess::TriggerOwned);
        let (_req, exec) = submit_running(&f, &caller);
        let noop: WatchCallback = Arc::new(|_| {});

        for _ in 0..40 {
            let err = f
                .watch
                .subscribe(caller.clone(), "missing-exec", noop.clone())
                .unwrap_err();
            assert_eq!(err.code, WatchErrorCode::NotFound);
            assert_eq!(f.watch.active_subscription_count(), 0);
            assert_eq!(f.watch.active_subscriptions_for_mount("m1"), 0);
        }

        for _ in 0..(MAX_SUBSCRIPTIONS_PER_MOUNT - 1) {
            f.watch
                .subscribe(caller.clone(), &exec, noop.clone())
                .unwrap();
        }
        assert_eq!(
            f.watch.active_subscriptions_for_mount("m1"),
            MAX_SUBSCRIPTIONS_PER_MOUNT - 1
        );
        let err = f
            .watch
            .subscribe(caller.clone(), "missing-exec", noop.clone())
            .unwrap_err();
        assert_eq!(err.code, WatchErrorCode::NotFound);
        assert_eq!(
            f.watch.active_subscriptions_for_mount("m1"),
            MAX_SUBSCRIPTIONS_PER_MOUNT - 1,
            "failed read must release the reserved slot"
        );
        let other = plugin_caller("m1", "plugin-b");
        f.auth.grant(&other, &f.reg, WatchAccess::TriggerOwned);
        let err = f.watch.subscribe(other, &exec, noop.clone()).unwrap_err();
        assert_eq!(err.code, WatchErrorCode::NotFound);
        assert_eq!(
            f.watch.active_subscriptions_for_mount("m1"),
            MAX_SUBSCRIPTIONS_PER_MOUNT - 1,
            "failed authorization must release the reserved slot"
        );
        let last = f.watch.subscribe(caller.clone(), &exec, noop.clone()).unwrap();
        assert_eq!(
            f.watch.active_subscriptions_for_mount("m1"),
            MAX_SUBSCRIPTIONS_PER_MOUNT
        );
        assert!(f.watch.unsubscribe(&last));
        assert_eq!(
            f.watch.release_mount(&caller.mount_id),
            MAX_SUBSCRIPTIONS_PER_MOUNT - 1
        );
        assert_eq!(f.watch.active_subscription_count(), 0);

        let mount = caller.mount_id.clone();
        let watch = f.watch.clone();
        f.watch.set_subscribe_after_read_hook(Some(Arc::new(move || {
            watch.release_mount(&mount);
        })));
        let (cb, rx) = channel_callback();
        let result = f.watch.subscribe(caller.clone(), &exec, cb);
        f.watch.set_subscribe_after_read_hook(None);
        let err = result.unwrap_err();
        assert_eq!(err.code, WatchErrorCode::Cancelled);
        assert_eq!(f.watch.active_subscription_count(), 0);
        assert!(rx.try_recv().is_err());

        let watch = f.watch.clone();
        let exec_hook = exec.clone();
        f.watch.set_subscribe_after_read_hook(Some(Arc::new(move || {
            watch.history_cleaned(&exec_hook);
        })));
        let (cb, rx) = channel_callback();
        let result = f.watch.subscribe(caller.clone(), &exec, cb);
        f.watch.set_subscribe_after_read_hook(None);
        let err = result.unwrap_err();
        assert_eq!(err.code, WatchErrorCode::Cancelled);
        assert_eq!(f.watch.active_subscription_count(), 0);
        assert!(rx.try_recv().is_err());

        let mount = caller.mount_id.clone();
        let watch = f.watch.clone();
        f.watch.set_subscribe_after_read_hook(Some(Arc::new(move || {
            watch.cancel_mount(&mount, "disconnected");
        })));
        let (cb, rx) = channel_callback();
        let result = f.watch.subscribe(caller.clone(), &exec, cb);
        f.watch.set_subscribe_after_read_hook(None);
        let err = result.unwrap_err();
        assert_eq!(err.code, WatchErrorCode::Cancelled);
        assert_eq!(f.watch.active_subscription_count(), 0);
        assert!(rx.try_recv().is_err());

        let caller2 = plugin_caller("m2", "plugin-a");
        f.auth.grant(&caller2, &f.reg, WatchAccess::Read);
        let auth = f.auth.clone();
        let hook_caller = caller2.clone();
        let reg = f.reg.clone();
        f.watch.set_subscribe_after_read_hook(Some(Arc::new(move || {
            auth.revoke(&hook_caller, &reg);
        })));
        let (cb, rx) = channel_callback();
        let result = f.watch.subscribe(caller2, &exec, cb);
        f.watch.set_subscribe_after_read_hook(None);
        let err = result.unwrap_err();
        assert_eq!(err.code, WatchErrorCode::AclDenied);
        assert_eq!(f.watch.active_subscription_count(), 0);
        assert!(rx.try_recv().is_err());
        cleanup(&f, &[exec]);
    }
}
