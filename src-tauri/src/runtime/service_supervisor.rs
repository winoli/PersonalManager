//! Service supervision runtime (doc/01 §6.3/§8.4, doc/02 §11, doc/03 §17/§19).
//!
//! Actor-based runtime that owns one service's process handle, event
//! ordering, readiness timeout, backoff/stable timers and recovery budget.
//! Persistence and notification delivery are delegated to a
//! [`ServiceSupervisorHost`] so this module never touches the database.
#![allow(dead_code)]

use crate::domain::service_state::{
    FailureOutcome, RecoveryState, ServiceState, ServiceStateMachine,
};
use crate::protocol::event_parser::{EventContext, EventKind, EventParser, LineOutcome};
use crate::protocol::framer::FramedLine;
use crate::protocol::path_resolver::ResolvedExecutable;
use crate::runtime::log_writer::{LogQuota, LogWriter};
use crate::runtime::process_supervisor::{
    self, CancelReason, LaunchSpec, LineObserver, ManagedProcess, StopMode,
};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration as StdDuration;
use uuid::Uuid;

const POLL_INTERVAL: StdDuration = StdDuration::from_millis(5);

/// Longest stop grace allowed by the service policy (doc/01 §6.3).
pub const MAX_SERVICE_STOP_GRACE_SECONDS: u64 = 300;
/// Margin above the longest legal grace covering forced Job termination, pipe
/// drain, log flush and scheduling before a caller may report a timeout.
pub const SERVICE_RESPONSE_DRAIN_MARGIN_SECONDS: u64 = 20;

/// Upper bound for any supervisor response wait. It covers the longest legal
/// stop grace (including a session started under an older policy) plus drain
/// margin, so manual restart cannot report a timeout while the old session is
/// still within its legal grace window.
pub fn response_wait_budget() -> StdDuration {
    StdDuration::from_secs(MAX_SERVICE_STOP_GRACE_SECONDS + SERVICE_RESPONSE_DRAIN_MARGIN_SECONDS)
}

const FORCE_TERMINATE_DRAIN_TIMEOUT: StdDuration = StdDuration::from_secs(2);
/// Upper bound for waiting on a result after the actor already claimed a
/// manual restart. If exceeded, the typed accepted-pending result is returned.
const CLAIMED_RESULT_WAIT_MAX: StdDuration = StdDuration::from_secs(5);
/// Upper bound for Drop waiting for the actor to finish shutdown cleanup. The
/// shutdown flag is still set immediately; a blocked actor cleans up late.
const MAX_SHUTDOWN_JOIN_BUDGET: StdDuration = StdDuration::from_secs(2);

/// Returned when a claimed restart did not produce its final result within the
/// bounded follow-up wait. The restart is accepted but its outcome is unknown
/// to the caller and must be confirmed via snapshots.
pub const RESTART_ACCEPTED_PENDING_CODE: &str = "restart_accepted_pending_confirmation";

pub fn restart_accepted_pending_message() -> String {
    format!(
        "{RESTART_ACCEPTED_PENDING_CODE}: service restart accepted; result pending confirmation"
    )
}

/// Service trigger source persisted in `service_sessions.trigger_type` and
/// mapped into the runtime context (doc/03 §7.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceTrigger {
    Manual,
    AutoStart,
    Restart,
    Api {
        caller_id: String,
        caller_name: String,
    },
    Mcp {
        caller_id: String,
        caller_name: String,
    },
    Plugin {
        plugin_id: String,
        plugin_name: String,
    },
}

impl ServiceTrigger {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::AutoStart => "auto-start",
            Self::Restart => "restart",
            Self::Api { .. } => "api",
            Self::Mcp { .. } => "mcp",
            Self::Plugin { .. } => "plugin",
        }
    }

    pub fn caller_id(&self) -> Option<&str> {
        match self {
            Self::Api { caller_id, .. } | Self::Mcp { caller_id, .. } => Some(caller_id),
            Self::Plugin { plugin_id, .. } => Some(plugin_id),
            _ => None,
        }
    }
}

/// Policy snapshot consumed by one recovery chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisorPolicy {
    pub ready_timeout_seconds: u64,
    pub max_restarts: u32,
    pub backoff_seconds: Vec<u64>,
    pub auto_restart_enabled: bool,
    pub stable_reset_seconds: u64,
    pub stop_grace_seconds: u64,
}

impl Default for SupervisorPolicy {
    fn default() -> Self {
        Self {
            ready_timeout_seconds: 60,
            max_restarts: 3,
            backoff_seconds: vec![5, 15, 30],
            auto_restart_enabled: false,
            stable_reset_seconds: 300,
            stop_grace_seconds: 10,
        }
    }
}

/// Frozen identity handed to the host for a new service session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceRunRequest {
    pub session_id: String,
    pub recovery_chain_id: String,
    pub restart_attempt: u32,
    pub restart_budget_used: u32,
    pub trigger: ServiceTrigger,
    /// True when this request also inserts a fresh `recovery_chains` row.
    pub create_chain: bool,
    pub started_at: DateTime<Utc>,
}

/// Launch input resolved and validated by the host, still frozen before spawn.
#[derive(Debug, Clone)]
pub struct ServiceLaunchSpec {
    pub session_id: String,
    pub executable: ResolvedExecutable,
    pub args: Vec<String>,
    pub working_dir: PathBuf,
    pub environment: BTreeMap<String, String>,
    pub stop_grace_seconds: u64,
    pub log_file: PathBuf,
    pub parser_context: EventContext,
}

/// Final process outcome after stdout/stderr reached EOF.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceProcessOutcome {
    pub exit_code: i64,
    pub stop_mode: Option<StopMode>,
    pub logging_degraded: bool,
    pub log_truncated: bool,
}

pub type ServiceProcessObserver = Arc<dyn Fn(EventKind) + Send + Sync>;

/// Seam for the real process supervisor (production) and deterministic tests.
pub trait ServiceProcessFactory: Send + Sync {
    fn launch(
        &self,
        spec: ServiceLaunchSpec,
        observer: ServiceProcessObserver,
    ) -> Result<Box<dyn ServiceProcessHandle>, String>;
}

/// One supervised service process.
pub trait ServiceProcessHandle: Send {
    fn pid(&self) -> u32;
    fn wait_for_exit(&mut self, timeout: StdDuration) -> Result<Option<i64>, String>;
    fn request_cancel(&mut self, reason: CancelReason) -> Result<(), String>;
    fn finish(&mut self) -> Result<ServiceProcessOutcome, String>;
    /// Bounded forced termination of only the owned process tree. Must not
    /// depend on the cooperative cancel marker having been created.
    fn force_terminate(&mut self) -> Result<ServiceProcessOutcome, String>;
}

/// Production adapter over `runtime::process_supervisor::ManagedProcess`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcessServiceFactory;

struct ManagedServiceProcess {
    process: Option<ManagedProcess>,
    pid: u32,
}

impl ServiceProcessHandle for ManagedServiceProcess {
    fn pid(&self) -> u32 {
        self.pid
    }

    fn wait_for_exit(&mut self, timeout: StdDuration) -> Result<Option<i64>, String> {
        let process = self
            .process
            .as_ref()
            .ok_or_else(|| "process already finished".to_string())?;
        process
            .wait_for_exit(timeout)
            .map(|code| code.map(|code| code as i64))
            .map_err(|error| error.to_string())
    }

    fn request_cancel(&mut self, reason: CancelReason) -> Result<(), String> {
        let process = self
            .process
            .as_mut()
            .ok_or_else(|| "process already finished".to_string())?;
        process
            .request_cancel(reason)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn finish(&mut self) -> Result<ServiceProcessOutcome, String> {
        let process = self
            .process
            .take()
            .ok_or_else(|| "process already finished".to_string())?;
        let outcome = process.wait().map_err(|error| error.to_string())?;
        Ok(ServiceProcessOutcome {
            exit_code: outcome.exit_code as i64,
            stop_mode: Some(outcome.stop_mode),
            logging_degraded: outcome.logging_degraded,
            log_truncated: outcome.log_truncated,
        })
    }

    fn force_terminate(&mut self) -> Result<ServiceProcessOutcome, String> {
        let process = self
            .process
            .take()
            .ok_or_else(|| "process already finished".to_string())?;
        let outcome = process
            .force_terminate(FORCE_TERMINATE_DRAIN_TIMEOUT)
            .map_err(|error| error.to_string())?;
        Ok(ServiceProcessOutcome {
            exit_code: outcome.exit_code as i64,
            stop_mode: Some(outcome.stop_mode),
            logging_degraded: outcome.logging_degraded,
            log_truncated: outcome.log_truncated,
        })
    }
}

impl ServiceProcessFactory for ProcessServiceFactory {
    fn launch(
        &self,
        spec: ServiceLaunchSpec,
        observer: ServiceProcessObserver,
    ) -> Result<Box<dyn ServiceProcessHandle>, String> {
        let parser = EventParser::new(spec.parser_context);
        let observer_for_lines = observer.clone();
        let line_observer: LineObserver = Arc::new(move |line: FramedLine| {
            let parsed = parser.parse_line(&line);
            if let LineOutcome::Event(event) = parsed.outcome {
                observer_for_lines(event.kind);
            }
        });
        let log = LogWriter::open(&spec.log_file, LogQuota::default())
            .ok()
            .map(|writer| Arc::new(Mutex::new(writer)));
        let launch = LaunchSpec::from_resolved(
            &spec.executable,
            &spec.args,
            &spec.working_dir,
            &spec.environment,
            StdDuration::from_secs(spec.stop_grace_seconds),
        )
        .map_err(|error| error.to_string())?;
        let process = process_supervisor::spawn(launch, log, Some(line_observer))
            .map_err(|error| error.to_string())?;
        let pid = process.pid();
        Ok(Box::new(ManagedServiceProcess {
            process: Some(process),
            pid,
        }))
    }
}

/// Clock seam for readiness timeout, backoff and stable-reset windows.
pub trait ServiceClock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemServiceClock;

impl ServiceClock for SystemServiceClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceReadyDetails {
    pub url: String,
    pub message: Option<String>,
    pub links: Vec<ServiceReadyLink>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceReadyLink {
    pub label: String,
    pub url: String,
}

impl From<&crate::protocol::event_parser::ServiceReadyEvent> for ServiceReadyDetails {
    fn from(event: &crate::protocol::event_parser::ServiceReadyEvent) -> Self {
        Self {
            url: event.url.clone(),
            message: event.message.clone(),
            links: event
                .links
                .iter()
                .map(|link| ServiceReadyLink {
                    label: link.label.clone(),
                    url: link.url.clone(),
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FailureDisposition {
    Retained,
    RestartScheduled {
        backoff_seconds: u64,
        next_restart_attempt: u32,
        restart_budget_used: u32,
        next_restart_at: DateTime<Utc>,
    },
    Exhausted {
        restart_budget_used: u32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecoveryNotificationKind {
    FailureRetained,
    RecoveryCycleStarted,
    RecoveryExhausted,
    MergedFirstAndFinal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryNotification {
    pub kind: RecoveryNotificationKind,
    pub session_id: String,
    pub recovery_chain_id: String,
    pub restart_attempt: u32,
    pub restart_budget_used: u32,
    pub max_restarts: u32,
    pub failure_state: ServiceState,
    pub exit_code: Option<i64>,
    pub backoff_seconds: Option<u64>,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceSupervisorEvent {
    ProcessStarted {
        session_id: String,
        pid: u32,
    },
    Ready {
        session_id: String,
        recovery_chain_id: String,
        restart_attempt: u32,
        ready: ServiceReadyDetails,
        first_time: bool,
        at: DateTime<Utc>,
    },
    ReadyTimeout {
        session_id: String,
        recovery_chain_id: String,
        at: DateTime<Utc>,
    },
    Stopping {
        session_id: String,
        recovery_chain_id: String,
        reason: CancelReason,
        at: DateTime<Utc>,
    },
    Stopped {
        session_id: String,
        recovery_chain_id: String,
        exit_code: Option<i64>,
        stop_mode: Option<StopMode>,
        detail: Option<String>,
        at: DateTime<Utc>,
        recovery_cancelled: bool,
    },
    ProcessFailed {
        session_id: String,
        recovery_chain_id: String,
        restart_attempt: u32,
        failure_state: ServiceState,
        final_state: ServiceState,
        disposition: FailureDisposition,
        exit_code: Option<i64>,
        detail: Option<String>,
        at: DateTime<Utc>,
    },
    StableReset {
        session_id: Option<String>,
        recovery_chain_id: String,
        previous_budget_used: u32,
        restart_budget_used: u32,
        at: DateTime<Utc>,
    },
    Notification(RecoveryNotification),
}

/// Persistence/domain side of the supervisor. Called synchronously on the
/// actor thread; implementations own their transactions and must not block on
/// process waits inside a transaction.
pub trait ServiceSupervisorHost: Send + Sync {
    fn persist_session_start(&self, request: &ServiceRunRequest) -> Result<(), String>;
    fn build_launch(&self, request: &ServiceRunRequest) -> Result<ServiceLaunchSpec, String>;
    fn on_event(&self, event: ServiceSupervisorEvent);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceSnapshot {
    pub state: ServiceState,
    pub session_id: Option<String>,
    pub recovery_chain_id: Option<String>,
    pub restart_attempt: u32,
    pub restart_budget_used: u32,
    pub remaining_restarts: u32,
    pub pid: Option<u32>,
    pub ready: Option<ServiceReadyDetails>,
    pub next_restart_at: Option<DateTime<Utc>>,
    pub stop_requested: bool,
}

struct PendingExit {
    outcome: ServiceProcessOutcome,
    detail: Option<String>,
}

const RESTART_GATE_PENDING: u8 = 0;
const RESTART_GATE_CLAIMED: u8 = 1;
const RESTART_GATE_ABANDONED: u8 = 2;

/// Single atomic decision point for one manual restart request: either the
/// caller's timeout wins (`Pending -> Abandoned`, forbidding any later start)
/// or the actor commits to starting the new chain (`Pending -> Claimed`, in
/// which case the caller must wait for the actor's actual result instead of
/// reporting a false timeout). Lock-free; no lock is held over DB or process
/// work.
struct RestartGate {
    state: AtomicU8,
}

impl RestartGate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: AtomicU8::new(RESTART_GATE_PENDING),
        })
    }

    fn try_claim(&self) -> bool {
        self.state
            .compare_exchange(
                RESTART_GATE_PENDING,
                RESTART_GATE_CLAIMED,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
    }

    fn try_abandon(&self) -> bool {
        self.state
            .compare_exchange(
                RESTART_GATE_PENDING,
                RESTART_GATE_ABANDONED,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
    }

    fn is_abandoned(&self) -> bool {
        self.state.load(Ordering::SeqCst) == RESTART_GATE_ABANDONED
    }
}

struct PendingRestart {
    policy: SupervisorPolicy,
    trigger: ServiceTrigger,
    response: Sender<Result<ServiceSnapshot, String>>,
    /// Shared caller/actor decision gate; claimed only when the old session has
    /// exited and the new chain is about to start.
    gate: Arc<RestartGate>,
}

enum Command {
    Start {
        policy: SupervisorPolicy,
        trigger: ServiceTrigger,
        response: Sender<Result<ServiceSnapshot, String>>,
    },
    Stop {
        reason: CancelReason,
        response: Sender<Result<ServiceSnapshot, String>>,
    },
    Restart {
        policy: SupervisorPolicy,
        response: Sender<Result<ServiceSnapshot, String>>,
        gate: Arc<RestartGate>,
    },
    Snapshot {
        response: Sender<Result<ServiceSnapshot, String>>,
    },
    Shutdown {
        response: Option<Sender<()>>,
    },
}

enum Message {
    Command(Command),
    ProcessEvent {
        session_id: String,
        event: EventKind,
    },
}

/// Handle to one supervised service actor.
pub struct ServiceSupervisor {
    sender: Sender<Message>,
    join: Mutex<Option<JoinHandle<()>>>,
    done: Mutex<Option<Receiver<()>>>,
    wait_budget: StdDuration,
    shutdown_budget: StdDuration,
    shutdown_flag: Arc<AtomicBool>,
}

impl ServiceSupervisor {
    pub fn spawn(
        host: Arc<dyn ServiceSupervisorHost>,
        factory: Arc<dyn ServiceProcessFactory>,
        clock: Arc<dyn ServiceClock>,
    ) -> Self {
        Self::spawn_with_wait_budget(host, factory, clock, response_wait_budget())
    }

    /// Explicit response wait budget. Production callers use [`Self::spawn`],
    /// whose budget covers the maximum legal stop grace plus drain margin;
    /// tests may inject a smaller budget to exercise timeout handling.
    #[doc(hidden)]
    pub fn spawn_with_wait_budget(
        host: Arc<dyn ServiceSupervisorHost>,
        factory: Arc<dyn ServiceProcessFactory>,
        clock: Arc<dyn ServiceClock>,
        wait_budget: StdDuration,
    ) -> Self {
        let (sender, receiver) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let actor = Actor::new(
            host,
            factory,
            clock,
            sender.clone(),
            shutdown_flag.clone(),
            done_tx,
        );
        let join = thread::Builder::new()
            .name("pm-service-supervisor".to_string())
            .spawn(move || actor.run(receiver))
            .expect("failed to start service supervisor actor");
        Self {
            sender,
            join: Mutex::new(Some(join)),
            done: Mutex::new(Some(done_rx)),
            wait_budget,
            shutdown_budget: wait_budget.min(MAX_SHUTDOWN_JOIN_BUDGET),
            shutdown_flag,
        }
    }

    fn request(
        &self,
        build: impl FnOnce(Sender<Result<ServiceSnapshot, String>>) -> Command,
    ) -> Result<ServiceSnapshot, String> {
        let (response_tx, response_rx) = mpsc::channel();
        self.sender
            .send(Message::Command(build(response_tx)))
            .map_err(|_| "service supervisor stopped".to_string())?;
        response_rx
            .recv_timeout(self.wait_budget)
            .map_err(|_| "service supervisor response timed out".to_string())?
    }

    pub fn start(
        &self,
        policy: &SupervisorPolicy,
        trigger: ServiceTrigger,
    ) -> Result<ServiceSnapshot, String> {
        let policy = policy.clone();
        self.request(|response| Command::Start {
            policy,
            trigger,
            response,
        })
    }

    pub fn stop(&self) -> Result<ServiceSnapshot, String> {
        self.stop_with_reason(CancelReason::User)
    }

    pub fn stop_with_reason(&self, reason: CancelReason) -> Result<ServiceSnapshot, String> {
        self.request(|response| Command::Stop { reason, response })
    }

    /// Deliver a stop command without waiting for the actor response (used by
    /// the application shutdown pipeline; the actor may be blocked in a host
    /// callback). Any later response is ignored.
    pub fn request_stop(&self, reason: CancelReason) {
        let (response, _receiver) = mpsc::channel();
        let _ = self
            .sender
            .send(Message::Command(Command::Stop { reason, response }));
    }

    pub fn restart(&self, policy: &SupervisorPolicy) -> Result<ServiceSnapshot, String> {
        let policy = policy.clone();
        let gate = RestartGate::new();
        let (response_tx, response_rx) = mpsc::channel();
        self.sender
            .send(Message::Command(Command::Restart {
                policy,
                response: response_tx,
                gate: gate.clone(),
            }))
            .map_err(|_| "service supervisor stopped".to_string())?;
        match response_rx.recv_timeout(self.wait_budget) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => {
                if gate.try_abandon() {
                    match response_rx.try_recv() {
                        Ok(result) => result,
                        Err(TryRecvError::Disconnected) => {
                            Err("service supervisor stopped".to_string())
                        }
                        Err(TryRecvError::Empty) => {
                            Err("service supervisor response timed out".to_string())
                        }
                    }
                } else {
                    // The actor already claimed the restart commitment. Wait
                    // only a bounded follow-up window for the actual result;
                    // never block forever and never pretend the start failed.
                    let claimed_budget = self.wait_budget.min(CLAIMED_RESULT_WAIT_MAX);
                    match response_rx.recv_timeout(claimed_budget) {
                        Ok(result) => result,
                        Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => {
                            Err(restart_accepted_pending_message())
                        }
                    }
                }
            }
            Err(RecvTimeoutError::Disconnected) => Err("service supervisor stopped".to_string()),
        }
    }

    pub fn snapshot(&self) -> Result<ServiceSnapshot, String> {
        self.request(|response| Command::Snapshot { response })
    }

    /// Out-of-band shutdown: sets the flag immediately and wakes an idle
    /// actor with the Shutdown command. Does not wait for the actor.
    pub fn request_shutdown(&self) {
        self.shutdown_flag.store(true, Ordering::SeqCst);
        let _ = self
            .sender
            .send(Message::Command(Command::Shutdown { response: None }));
    }
}

impl Drop for ServiceSupervisor {
    fn drop(&mut self) {
        // Signal shutdown out-of-band so a blocked actor observes it as soon as
        // its current host/factory call returns; the queued Shutdown command
        // only wakes an idle actor quickly.
        self.request_shutdown();
        let completed = match self
            .done
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            Some(done) => !matches!(
                done.recv_timeout(self.shutdown_budget),
                Err(RecvTimeoutError::Timeout)
            ),
            None => true,
        };
        if completed {
            if let Some(join) = self
                .join
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
            {
                let _ = join.join();
            }
        } else {
            // Detach the still-running actor; it owns the cleanup path and will
            // exit as soon as the blocking call returns.
            let _ = self
                .join
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
        }
    }
}

struct Actor {
    host: Arc<dyn ServiceSupervisorHost>,
    factory: Arc<dyn ServiceProcessFactory>,
    clock: Arc<dyn ServiceClock>,
    tx: Sender<Message>,
    shutdown_flag: Arc<AtomicBool>,
    done: Option<Sender<()>>,
    policy: SupervisorPolicy,
    machine: ServiceStateMachine,
    recovery: RecoveryState,
    chain_id: Option<String>,
    session_id: Option<String>,
    process: Option<Box<dyn ServiceProcessHandle>>,
    pid: Option<u32>,
    ready: Option<ServiceReadyDetails>,
    ready_deadline: Option<DateTime<Utc>>,
    backoff_deadline: Option<DateTime<Utc>>,
    next_restart_at: Option<DateTime<Utc>>,
    stable_deadline: Option<DateTime<Utc>>,
    stop_deadline: Option<DateTime<Utc>>,
    stop_reason: Option<CancelReason>,
    last_exit_code: Option<i64>,
    pending_exit: Option<PendingExit>,
    pending_restart: Option<PendingRestart>,
    shutdown: bool,
}

impl Actor {
    fn new(
        host: Arc<dyn ServiceSupervisorHost>,
        factory: Arc<dyn ServiceProcessFactory>,
        clock: Arc<dyn ServiceClock>,
        tx: Sender<Message>,
        shutdown_flag: Arc<AtomicBool>,
        done: Sender<()>,
    ) -> Self {
        let policy = SupervisorPolicy::default();
        let recovery = RecoveryState::new_chain(
            policy.max_restarts,
            policy.stable_reset_seconds,
            policy.backoff_seconds.clone(),
        );
        Self {
            host,
            factory,
            clock,
            tx,
            shutdown_flag,
            done: Some(done),
            policy: policy.clone(),
            machine: ServiceStateMachine::new().with_auto_restart(policy.auto_restart_enabled),
            recovery,
            chain_id: None,
            session_id: None,
            process: None,
            pid: None,
            ready: None,
            ready_deadline: None,
            backoff_deadline: None,
            next_restart_at: None,
            stable_deadline: None,
            stop_deadline: None,
            stop_reason: None,
            last_exit_code: None,
            pending_exit: None,
            pending_restart: None,
            shutdown: false,
        }
    }

    fn snapshot(&self) -> ServiceSnapshot {
        ServiceSnapshot {
            state: self.machine.state(),
            session_id: self.session_id.clone(),
            recovery_chain_id: self.chain_id.clone(),
            restart_attempt: self.recovery.restart_attempt,
            restart_budget_used: self.recovery.restart_budget_used,
            remaining_restarts: self.recovery.remaining(),
            pid: self.pid,
            ready: self.ready.clone(),
            next_restart_at: self.next_restart_at,
            stop_requested: self.machine.stop_requested(),
        }
    }

    fn shutdown_requested(&self) -> bool {
        self.shutdown || self.shutdown_flag.load(Ordering::SeqCst)
    }

    fn signal_done(&mut self) {
        if let Some(done) = self.done.take() {
            let _ = done.send(());
        }
    }

    fn reset_to_stopped(&mut self) {
        self.machine =
            ServiceStateMachine::new().with_auto_restart(self.policy.auto_restart_enabled);
        self.recovery = RecoveryState::new_chain(
            self.policy.max_restarts,
            self.policy.stable_reset_seconds,
            self.policy.backoff_seconds.clone(),
        );
        self.chain_id = None;
        self.session_id = None;
        self.process = None;
        self.pid = None;
        self.ready = None;
        self.ready_deadline = None;
        self.backoff_deadline = None;
        self.next_restart_at = None;
        self.stable_deadline = None;
        self.stop_deadline = None;
        self.stop_reason = None;
        self.pending_exit = None;
        self.pending_restart = None;
    }

    fn run(mut self, receiver: Receiver<Message>) {
        loop {
            if self.shutdown_requested() && !self.shutdown {
                let now = self.clock.now();
                self.perform_shutdown_cleanup(now);
            }
            if self.shutdown {
                break;
            }
            if self.pending_exit.is_some() {
                self.drain_and_finalize(&receiver);
                if self.shutdown_requested() && !self.shutdown {
                    let now = self.clock.now();
                    self.perform_shutdown_cleanup(now);
                }
                if self.shutdown {
                    break;
                }
                continue;
            }
            match receiver.try_recv() {
                Ok(message) => {
                    self.handle_message(message);
                    if self.shutdown_requested() && !self.shutdown {
                        let now = self.clock.now();
                        self.perform_shutdown_cleanup(now);
                    }
                    if self.shutdown {
                        break;
                    }
                    continue;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    self.process = None;
                    break;
                }
            }
            let now = self.clock.now();
            self.tick(now);
            if self.pending_exit.is_none() {
                self.poll_process();
            }
            if self.pending_exit.is_some() {
                continue;
            }
            if self.shutdown_requested() && !self.shutdown {
                let now = self.clock.now();
                self.perform_shutdown_cleanup(now);
            }
            if self.shutdown {
                break;
            }
            match receiver.recv_timeout(POLL_INTERVAL) {
                Ok(message) => {
                    self.handle_message(message);
                    if self.shutdown_requested() && !self.shutdown {
                        let now = self.clock.now();
                        self.perform_shutdown_cleanup(now);
                    }
                    if self.shutdown {
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.process = None;
                    break;
                }
            }
        }
        self.signal_done();
    }

    fn handle_message(&mut self, message: Message) {
        match message {
            Message::ProcessEvent { session_id, event } => {
                let now = self.clock.now();
                self.handle_process_event(&session_id, event, now);
            }
            Message::Command(command) => {
                let now = self.clock.now();
                self.handle_command(command, now);
            }
        }
    }

    fn handle_command(&mut self, command: Command, now: DateTime<Utc>) {
        match command {
            Command::Start {
                policy,
                trigger,
                response,
            } => {
                let result = self.handle_start(policy, trigger, now);
                let _ = response.send(result);
            }
            Command::Stop { reason, response } => {
                let result = self.handle_stop(reason, now);
                let _ = response.send(result);
            }
            Command::Restart {
                policy,
                response,
                gate,
            } => {
                self.handle_restart(policy, response, gate, now);
            }
            Command::Snapshot { response } => {
                let _ = response.send(Ok(self.snapshot()));
            }
            Command::Shutdown { response } => {
                self.perform_shutdown_cleanup(now);
                if let Some(response) = response {
                    let _ = response.send(());
                }
            }
        }
    }

    fn shutdown_stop_from_pending(&mut self, pending: PendingExit, now: DateTime<Utc>) {
        let PendingExit { outcome, detail } = pending;
        let state = self.machine.state();
        self.process = None;
        self.pid = None;
        self.pending_exit = None;
        self.ready_deadline = None;
        self.stable_deadline = None;
        self.stop_deadline = None;
        self.stop_reason = None;
        self.backoff_deadline = None;
        self.next_restart_at = None;
        self.ready = None;
        if matches!(
            state,
            ServiceState::Starting
                | ServiceState::RunningNotReady
                | ServiceState::Ready
                | ServiceState::Stopping
        ) {
            if state != ServiceState::Stopping {
                let _ = self.machine.transition(ServiceState::Stopping);
            }
            let _ = self.machine.transition(ServiceState::Stopped);
            self.emit_stopped(
                Some(outcome.exit_code),
                outcome.stop_mode,
                detail.or_else(|| Some("service supervisor shut down".to_string())),
                now,
                false,
            );
        }
    }

    fn perform_shutdown_cleanup(&mut self, now: DateTime<Utc>) {
        if self.shutdown {
            return;
        }
        if let Some(pending) = self.pending_restart.take() {
            let _ = pending
                .response
                .send(Err("service supervisor is shutting down".to_string()));
        }
        if let Some(pending) = self.pending_exit.take() {
            // The process already exited (finish/force returned while shutdown
            // raced): consume its outcome exactly once through the shutdown
            // projection so Stopped/Activity and context cleanup still happen.
            self.shutdown_stop_from_pending(pending, now);
            self.shutdown = true;
            return;
        }
        let state = self.machine.state();
        if let Some(mut process) = self.process.take() {
            let (outcome, detail) = match process.force_terminate() {
                Ok(outcome) => (outcome, None),
                Err(error) => (
                    ServiceProcessOutcome {
                        exit_code: -1,
                        stop_mode: None,
                        logging_degraded: false,
                        log_truncated: false,
                    },
                    Some(error),
                ),
            };
            self.shutdown_stop_from_pending(PendingExit { outcome, detail }, now);
        } else if state == ServiceState::WaitingRestart {
            let _ = self.machine.transition(ServiceState::Stopped);
            self.backoff_deadline = None;
            self.next_restart_at = None;
            self.emit_stopped(
                self.last_exit_code,
                None,
                Some("service supervisor shut down".to_string()),
                now,
                true,
            );
        }
        self.shutdown = true;
    }

    fn handle_start(
        &mut self,
        policy: SupervisorPolicy,
        trigger: ServiceTrigger,
        now: DateTime<Utc>,
    ) -> Result<ServiceSnapshot, String> {
        let state = self.machine.state();
        if state.is_running_like() {
            return Err(format!("service is already running ({state:?})"));
        }
        if state == ServiceState::WaitingRestart {
            return Err("service is waiting to restart; stop or restart it".to_string());
        }
        self.apply_policy(policy);
        self.reset_to_stopped();
        self.machine
            .begin_session()
            .map_err(|error| error.to_string())?;
        self.chain_id = Some(Uuid::new_v4().to_string());
        self.spawn_new_session(trigger, true, now)?;
        Ok(self.snapshot())
    }

    fn apply_policy(&mut self, policy: SupervisorPolicy) {
        self.policy = policy;
    }

    fn abort_shutdown_start(
        &mut self,
        exit_code: Option<i64>,
        stop_mode: Option<StopMode>,
        detail: Option<String>,
        now: DateTime<Utc>,
    ) {
        if let (Some(session_id), Some(chain_id)) = (self.session_id.clone(), self.chain_id.clone())
        {
            self.host.on_event(ServiceSupervisorEvent::Stopped {
                session_id,
                recovery_chain_id: chain_id,
                exit_code,
                stop_mode,
                detail: Some(detail.unwrap_or_else(|| "service supervisor shut down".to_string())),
                at: now,
                recovery_cancelled: false,
            });
        }
        self.reset_to_stopped();
    }

    /// Caller has already entered `Starting` and set `chain_id`. Generates a
    /// fresh session id, persists the starting record, builds the launch
    /// context, then spawns the process outside any transaction.
    fn spawn_new_session(
        &mut self,
        trigger: ServiceTrigger,
        create_chain: bool,
        now: DateTime<Utc>,
    ) -> Result<(), String> {
        if self.shutdown_requested() {
            self.reset_to_stopped();
            return Err("service supervisor shut down".to_string());
        }
        let session_id = Uuid::new_v4().to_string();
        let chain_id = self
            .chain_id
            .clone()
            .ok_or_else(|| "recovery chain id is missing".to_string())?;
        self.session_id = Some(session_id.clone());
        self.pid = None;
        self.ready = None;
        self.process = None;
        self.ready_deadline = None;
        self.backoff_deadline = None;
        self.next_restart_at = None;
        self.stable_deadline = None;
        self.stop_deadline = None;
        self.stop_reason = None;
        let request = ServiceRunRequest {
            session_id: session_id.clone(),
            recovery_chain_id: chain_id,
            restart_attempt: self.recovery.restart_attempt,
            restart_budget_used: self.recovery.restart_budget_used,
            trigger,
            create_chain,
            started_at: now,
        };
        if let Err(error) = self.host.persist_session_start(&request) {
            if self.shutdown_requested() {
                self.reset_to_stopped();
                return Err("service supervisor shut down".to_string());
            }
            tracing::error!(%error, session_id = %session_id, "failed to persist service session start");
            if create_chain {
                self.reset_to_stopped();
                return Err(format!("failed to persist service session: {error}"));
            }
            self.classify_failure(
                Some(format!("failed to persist service session: {error}")),
                None,
                now,
            );
            return Ok(());
        }
        if self.shutdown_requested() {
            self.abort_shutdown_start(None, None, None, now);
            return Err("service supervisor shut down".to_string());
        }
        let spec = match self.host.build_launch(&request) {
            Ok(spec) => spec,
            Err(error) => {
                if self.shutdown_requested() {
                    self.abort_shutdown_start(None, None, None, now);
                    return Err("service supervisor shut down".to_string());
                }
                self.classify_failure(
                    Some(format!("failed to prepare service launch: {error}")),
                    None,
                    now,
                );
                return Ok(());
            }
        };
        if self.shutdown_requested() {
            self.abort_shutdown_start(None, None, None, now);
            return Err("service supervisor shut down".to_string());
        }
        let sender = self.tx.clone();
        let observer_session = session_id.clone();
        let observer: ServiceProcessObserver = Arc::new(move |event| {
            let _ = sender.send(Message::ProcessEvent {
                session_id: observer_session.clone(),
                event,
            });
        });
        match self.factory.launch(spec, observer) {
            Ok(mut handle) => {
                if self.shutdown_requested() {
                    let (exit_code, stop_mode, detail) = match handle.force_terminate() {
                        Ok(outcome) => (Some(outcome.exit_code), outcome.stop_mode, None),
                        Err(error) => (None, None, Some(error)),
                    };
                    self.abort_shutdown_start(exit_code, stop_mode, detail, now);
                    return Err("service supervisor shut down".to_string());
                }
                let pid = handle.pid();
                let started_at = self.clock.now();
                self.process = Some(handle);
                self.pid = Some(pid);
                self.ready_deadline = Some(
                    started_at
                        + Duration::seconds(
                            self.policy.ready_timeout_seconds.min(i64::MAX as u64) as i64
                        ),
                );
                self.host
                    .on_event(ServiceSupervisorEvent::ProcessStarted { session_id, pid });
                if self.shutdown_requested() {
                    return Err("service supervisor shut down".to_string());
                }
                Ok(())
            }
            Err(error) => {
                if self.shutdown_requested() {
                    self.abort_shutdown_start(None, None, None, now);
                    return Err("service supervisor shut down".to_string());
                }
                self.classify_failure(
                    Some(format!("failed to start service process: {error}")),
                    None,
                    now,
                );
                Ok(())
            }
        }
    }

    fn handle_process_event(&mut self, session_id: &str, event: EventKind, now: DateTime<Utc>) {
        if self.session_id.as_deref() != Some(session_id) {
            // Old-session or foreign-session events are isolated from the
            // current actor state.
            return;
        }
        let EventKind::ServiceReady(ready_event) = event else {
            return;
        };
        if self.machine.stop_requested() {
            // Stop/ready race rule: a ready arriving after stop acceptance is
            // diagnostic only and never changes state.
            return;
        }
        let chain_id = match self.chain_id.clone() {
            Some(chain_id) => chain_id,
            None => return,
        };
        let details: ServiceReadyDetails = (&ready_event).into();
        match self.machine.state() {
            ServiceState::Ready => {
                self.ready = Some(details.clone());
                self.host.on_event(ServiceSupervisorEvent::Ready {
                    session_id: session_id.to_string(),
                    recovery_chain_id: chain_id,
                    restart_attempt: self.recovery.restart_attempt,
                    ready: details,
                    first_time: false,
                    at: now,
                });
            }
            ServiceState::Starting | ServiceState::RunningNotReady => {
                if self.machine.on_ready().is_err() {
                    return;
                }
                self.ready_deadline = None;
                self.stable_deadline = Some(
                    now + Duration::seconds(
                        self.policy.stable_reset_seconds.min(i64::MAX as u64) as i64
                    ),
                );
                self.ready = Some(details.clone());
                self.host.on_event(ServiceSupervisorEvent::Ready {
                    session_id: session_id.to_string(),
                    recovery_chain_id: chain_id,
                    restart_attempt: self.recovery.restart_attempt,
                    ready: details,
                    first_time: true,
                    at: now,
                });
            }
            _ => {}
        }
    }

    fn handle_stop(
        &mut self,
        reason: CancelReason,
        now: DateTime<Utc>,
    ) -> Result<ServiceSnapshot, String> {
        if let Some(pending) = self.pending_restart.take() {
            let _ = pending
                .response
                .send(Err("manual restart cancelled by stop".to_string()));
        }
        match self.machine.state() {
            ServiceState::Stopped
            | ServiceState::StartFailed
            | ServiceState::Crashed
            | ServiceState::Stopping => Ok(self.snapshot()),
            ServiceState::RestartFailed => {
                self.machine
                    .transition(ServiceState::Stopped)
                    .map_err(|error| error.to_string())?;
                self.emit_stopped(None, None, None, now, false);
                Ok(self.snapshot())
            }
            ServiceState::WaitingRestart => {
                self.machine
                    .transition(ServiceState::Stopped)
                    .map_err(|error| error.to_string())?;
                self.backoff_deadline = None;
                self.next_restart_at = None;
                self.emit_stopped(self.last_exit_code, None, None, now, true);
                Ok(self.snapshot())
            }
            ServiceState::Starting | ServiceState::RunningNotReady | ServiceState::Ready => {
                self.machine
                    .transition(ServiceState::Stopping)
                    .map_err(|error| error.to_string())?;
                self.enter_stopping(reason, now);
                Ok(self.snapshot())
            }
        }
    }

    fn enter_stopping(&mut self, reason: CancelReason, now: DateTime<Utc>) {
        self.stop_reason = Some(reason);
        self.stop_deadline = Some(
            now + Duration::seconds(self.policy.stop_grace_seconds.min(i64::MAX as u64) as i64),
        );
        self.ready_deadline = None;
        self.stable_deadline = None;
        if let (Some(session_id), Some(chain_id)) = (self.session_id.clone(), self.chain_id.clone())
        {
            self.host.on_event(ServiceSupervisorEvent::Stopping {
                session_id,
                recovery_chain_id: chain_id,
                reason,
                at: now,
            });
        }
        if let Some(process) = self.process.as_mut() {
            if let Err(error) = process.request_cancel(reason) {
                tracing::error!(%error, "failed to request cooperative service cancel");
            }
        }
    }

    fn claim_restart_gate(&self, gate: &RestartGate) -> Result<(), String> {
        if self.shutdown_requested() {
            return Err("service supervisor is shutting down".to_string());
        }
        if !gate.try_claim() {
            return Err("manual restart abandoned".to_string());
        }
        Ok(())
    }

    fn handle_restart(
        &mut self,
        policy: SupervisorPolicy,
        response: Sender<Result<ServiceSnapshot, String>>,
        gate: Arc<RestartGate>,
        now: DateTime<Utc>,
    ) {
        if self.shutdown_requested() {
            let _ = response.send(Err("service supervisor is shutting down".to_string()));
            return;
        }
        if gate.is_abandoned() {
            let _ = response.send(Err("manual restart abandoned".to_string()));
            return;
        }
        match self.machine.state() {
            ServiceState::Starting | ServiceState::RunningNotReady | ServiceState::Ready => {
                if self.machine.transition(ServiceState::Stopping).is_err() {
                    let _ = response.send(Err("service cannot enter stopping".to_string()));
                    return;
                }
                if let Some(previous) = self.pending_restart.take() {
                    let _ = previous
                        .response
                        .send(Err("manual restart superseded".to_string()));
                }
                self.enter_stopping(CancelReason::Restart, now);
                self.pending_restart = Some(PendingRestart {
                    policy,
                    trigger: ServiceTrigger::Restart,
                    response,
                    gate,
                });
            }
            ServiceState::Stopping => {
                if self.pending_restart.is_some() {
                    let _ = response.send(Err("service restart already pending".to_string()));
                    return;
                }
                self.pending_restart = Some(PendingRestart {
                    policy,
                    trigger: ServiceTrigger::Restart,
                    response,
                    gate,
                });
            }
            ServiceState::WaitingRestart => {
                if self.machine.transition(ServiceState::Stopped).is_err() {
                    let _ = response.send(Err("service cannot cancel waiting restart".to_string()));
                    return;
                }
                self.backoff_deadline = None;
                self.next_restart_at = None;
                self.emit_stopped(self.last_exit_code, None, None, now, true);
                if let Err(error) = self.claim_restart_gate(&gate) {
                    let _ = response.send(Err(error));
                    return;
                }
                let result = self
                    .start_new_chain(policy, ServiceTrigger::Restart, now)
                    .map(|_| self.snapshot());
                let _ = response.send(result);
            }
            ServiceState::Stopped
            | ServiceState::StartFailed
            | ServiceState::Crashed
            | ServiceState::RestartFailed => {
                if let Err(error) = self.claim_restart_gate(&gate) {
                    let _ = response.send(Err(error));
                    return;
                }
                let result = self
                    .start_new_chain(policy, ServiceTrigger::Restart, now)
                    .map(|_| self.snapshot());
                let _ = response.send(result);
            }
        }
    }

    fn start_new_chain(
        &mut self,
        policy: SupervisorPolicy,
        trigger: ServiceTrigger,
        now: DateTime<Utc>,
    ) -> Result<(), String> {
        self.apply_policy(policy);
        self.reset_to_stopped();
        self.machine
            .begin_session()
            .map_err(|error| error.to_string())?;
        self.chain_id = Some(Uuid::new_v4().to_string());
        self.spawn_new_session(trigger, true, now)
    }

    fn emit_stopped(
        &mut self,
        exit_code: Option<i64>,
        stop_mode: Option<StopMode>,
        detail: Option<String>,
        now: DateTime<Utc>,
        recovery_cancelled: bool,
    ) {
        if let (Some(session_id), Some(chain_id)) = (self.session_id.clone(), self.chain_id.clone())
        {
            self.host.on_event(ServiceSupervisorEvent::Stopped {
                session_id,
                recovery_chain_id: chain_id,
                exit_code,
                stop_mode,
                detail,
                at: now,
                recovery_cancelled,
            });
        }
    }

    fn classify_failure(
        &mut self,
        detail: Option<String>,
        exit_code: Option<i64>,
        now: DateTime<Utc>,
    ) {
        let state = self.machine.state();
        let failure_state = match state {
            ServiceState::Starting | ServiceState::RunningNotReady => ServiceState::StartFailed,
            ServiceState::Ready => ServiceState::Crashed,
            _ => return,
        };
        self.process = None;
        self.pid = None;
        self.ready_deadline = None;
        self.stable_deadline = None;
        self.stop_deadline = None;
        self.stop_reason = None;
        self.ready = None;
        self.last_exit_code = exit_code;
        let session_id = match self.session_id.clone() {
            Some(session_id) => session_id,
            None => return,
        };
        let chain_id = match self.chain_id.clone() {
            Some(chain_id) => chain_id,
            None => return,
        };
        let attempt = self.recovery.restart_attempt;
        let was_notified = self.recovery.notified_cycle_start;
        let outcome = match self.machine.on_process_exit(&mut self.recovery) {
            Ok(outcome) => outcome,
            Err(error) => {
                tracing::error!(%error, "failed to classify service process exit");
                return;
            }
        };
        let final_state = self.machine.state();
        let disposition = match outcome {
            FailureOutcome::Retained { .. } => FailureDisposition::Retained,
            FailureOutcome::RestartScheduled {
                backoff_secs,
                next_restart_attempt,
            } => {
                let next_at = now + Duration::seconds(backoff_secs.min(i64::MAX as u64) as i64);
                self.backoff_deadline = Some(next_at);
                self.next_restart_at = Some(next_at);
                FailureDisposition::RestartScheduled {
                    backoff_seconds: backoff_secs,
                    next_restart_attempt,
                    restart_budget_used: self.recovery.restart_budget_used,
                    next_restart_at: next_at,
                }
            }
            FailureOutcome::Exhausted => {
                self.backoff_deadline = None;
                self.next_restart_at = None;
                FailureDisposition::Exhausted {
                    restart_budget_used: self.recovery.restart_budget_used,
                }
            }
        };
        self.host.on_event(ServiceSupervisorEvent::ProcessFailed {
            session_id: session_id.clone(),
            recovery_chain_id: chain_id.clone(),
            restart_attempt: attempt,
            failure_state,
            final_state,
            disposition: disposition.clone(),
            exit_code,
            detail,
            at: now,
        });
        let notification_kind = match &disposition {
            FailureDisposition::Retained => Some(RecoveryNotificationKind::FailureRetained),
            FailureDisposition::RestartScheduled { .. } => {
                if was_notified {
                    None
                } else {
                    Some(RecoveryNotificationKind::RecoveryCycleStarted)
                }
            }
            FailureDisposition::Exhausted { .. } => Some(if was_notified {
                RecoveryNotificationKind::RecoveryExhausted
            } else {
                RecoveryNotificationKind::MergedFirstAndFinal
            }),
        };
        if let Some(kind) = notification_kind {
            let backoff_seconds = match &disposition {
                FailureDisposition::RestartScheduled {
                    backoff_seconds, ..
                } => Some(*backoff_seconds),
                _ => None,
            };
            self.host
                .on_event(ServiceSupervisorEvent::Notification(RecoveryNotification {
                    kind,
                    session_id,
                    recovery_chain_id: chain_id,
                    restart_attempt: attempt,
                    restart_budget_used: self.recovery.restart_budget_used,
                    max_restarts: self.recovery.max_restarts,
                    failure_state,
                    exit_code,
                    backoff_seconds,
                    at: now,
                }));
        }
    }

    fn tick(&mut self, now: DateTime<Utc>) {
        if self.machine.state() == ServiceState::Starting
            && self.ready_deadline.is_some_and(|deadline| now >= deadline)
        {
            self.ready_deadline = None;
            if self
                .machine
                .transition(ServiceState::RunningNotReady)
                .is_ok()
            {
                if let (Some(session_id), Some(chain_id)) =
                    (self.session_id.clone(), self.chain_id.clone())
                {
                    self.host.on_event(ServiceSupervisorEvent::ReadyTimeout {
                        session_id,
                        recovery_chain_id: chain_id,
                        at: now,
                    });
                }
            }
        }
        if self.machine.state() == ServiceState::Ready
            && self.stable_deadline.is_some_and(|deadline| now >= deadline)
        {
            self.stable_deadline = None;
            let previous = self.recovery.restart_budget_used;
            let was_notified = self.recovery.notified_cycle_start;
            if previous > 0 || was_notified {
                self.recovery.mark_stable_window_elapsed();
                if let Some(chain_id) = self.chain_id.clone() {
                    self.host.on_event(ServiceSupervisorEvent::StableReset {
                        session_id: self.session_id.clone(),
                        recovery_chain_id: chain_id,
                        previous_budget_used: previous,
                        restart_budget_used: self.recovery.restart_budget_used,
                        at: now,
                    });
                }
            }
        }
        if self.machine.state() == ServiceState::WaitingRestart
            && self
                .backoff_deadline
                .is_some_and(|deadline| now >= deadline)
        {
            self.backoff_deadline = None;
            self.next_restart_at = None;
            if self.machine.begin_session().is_ok() {
                if let Err(error) = self.spawn_new_session(ServiceTrigger::Restart, false, now) {
                    tracing::error!(%error, "failed to start auto restart session");
                }
            }
        }
        if self.machine.state() == ServiceState::Stopping
            && self.stop_deadline.is_some_and(|deadline| now >= deadline)
            && self.process.is_some()
        {
            self.force_finish_process();
        }
    }

    fn force_finish_process(&mut self) {
        let Some(mut process) = self.process.take() else {
            return;
        };
        let (outcome, detail) = match process.force_terminate() {
            Ok(outcome) => (outcome, None),
            Err(error) => (
                ServiceProcessOutcome {
                    exit_code: -1,
                    stop_mode: None,
                    logging_degraded: false,
                    log_truncated: false,
                },
                Some(error),
            ),
        };
        self.pending_exit = Some(PendingExit { outcome, detail });
    }

    fn poll_process(&mut self) {
        if self.pending_exit.is_some() {
            return;
        }
        let Some(process) = self.process.as_mut() else {
            return;
        };
        match process.wait_for_exit(StdDuration::from_millis(0)) {
            Ok(Some(_)) => {
                let result = process.finish();
                self.process = None;
                let (outcome, detail) = match result {
                    Ok(outcome) => (outcome, None),
                    Err(error) => (
                        ServiceProcessOutcome {
                            exit_code: -1,
                            stop_mode: None,
                            logging_degraded: false,
                            log_truncated: false,
                        },
                        Some(error),
                    ),
                };
                self.pending_exit = Some(PendingExit { outcome, detail });
            }
            Ok(None) => {}
            Err(error) => {
                self.process = None;
                self.pending_exit = Some(PendingExit {
                    outcome: ServiceProcessOutcome {
                        exit_code: -1,
                        stop_mode: None,
                        logging_degraded: false,
                        log_truncated: false,
                    },
                    detail: Some(error),
                });
            }
        }
    }

    fn drain_and_finalize(&mut self, receiver: &Receiver<Message>) {
        loop {
            match receiver.try_recv() {
                Ok(message) => {
                    if self.shutdown {
                        break;
                    }
                    self.handle_message(message);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
        if self.shutdown_requested() {
            let now = self.clock.now();
            self.perform_shutdown_cleanup(now);
            return;
        }
        if let Some(pending) = self.pending_exit.take() {
            let now = self.clock.now();
            self.finalize_process_exit(pending, now);
        }
    }

    fn finalize_process_exit(&mut self, pending: PendingExit, now: DateTime<Utc>) {
        if self.shutdown_requested() {
            if let Some(pending_restart) = self.pending_restart.take() {
                let _ = pending_restart
                    .response
                    .send(Err("service supervisor is shutting down".to_string()));
            }
            self.shutdown_stop_from_pending(pending, now);
            self.shutdown = true;
            return;
        }
        let PendingExit { outcome, detail } = pending;
        let state = self.machine.state();
        self.process = None;
        self.pid = None;
        if state == ServiceState::Stopping {
            let _ = self.machine.transition(ServiceState::Stopped);
            self.ready_deadline = None;
            self.stable_deadline = None;
            self.stop_deadline = None;
            self.stop_reason = None;
            self.backoff_deadline = None;
            self.next_restart_at = None;
            self.ready = None;
            self.emit_stopped(
                Some(outcome.exit_code),
                outcome.stop_mode,
                detail,
                now,
                false,
            );
            if let Some(pending_restart) = self.pending_restart.take() {
                if self.shutdown_requested() {
                    let _ = pending_restart
                        .response
                        .send(Err("service supervisor is shutting down".to_string()));
                } else if !pending_restart.gate.try_claim() {
                    let _ = pending_restart.response.send(Err(
                        "manual restart abandoned after caller timeout".to_string(),
                    ));
                } else {
                    let result = self
                        .start_new_chain(pending_restart.policy, pending_restart.trigger, now)
                        .map(|_| self.snapshot());
                    let _ = pending_restart.response.send(result);
                }
            }
        } else {
            self.classify_failure(detail, Some(outcome.exit_code), now);
        }
    }
}

impl Drop for Actor {
    fn drop(&mut self) {
        self.signal_done();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::event_parser::{EventContext, EventKind, ProtocolVersion, ScriptKind};
    use crate::protocol::path_resolver::{resolve_executable, WindowsPathEnv};
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use std::sync::Arc;
    use std::time::{Duration as StdDuration, Instant};
    use uuid::Uuid;

    fn canon_plain(path: &Path) -> PathBuf {
        let text = fs::canonicalize(path)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let stripped = text.strip_prefix(r"\\?\").unwrap_or(&text);
        PathBuf::from(stripped)
    }

    fn fixture_args() -> Vec<String> {
        vec![
            "--exact".into(),
            "runtime::service_supervisor::tests::fixture_entry".into(),
            "--ignored".into(),
            "--nocapture".into(),
            "--test-threads=1".into(),
        ]
    }

    fn fixture_mode() -> String {
        if let Ok(mode) = std::env::var("PM_SERVICE_FIXTURE") {
            if !mode.is_empty() && mode != "1" {
                return mode;
            }
        }
        if let Ok(package_dir) = std::env::var("PM_PACKAGE_DIR") {
            if let Ok(text) = fs::read_to_string(Path::new(&package_dir).join("fixture_mode.txt")) {
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
        }
        "ready".to_string()
    }

    fn fixture_linger_ms(default_ms: u64) -> u64 {
        std::env::var("PM_SERVICE_FIXTURE_LINGER_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(default_ms)
    }

    #[test]
    #[ignore = "service fixture helper; spawned by the real process adapter tests"]
    fn fixture_entry() {
        if std::env::var("PM_SERVICE_FIXTURE").is_err() && std::env::var("PM_PACKAGE_DIR").is_err()
        {
            return;
        }
        let mode = fixture_mode();
        if mode == "inert" {
            std::thread::sleep(StdDuration::from_millis(fixture_linger_ms(4_000)));
            return;
        }
        use std::io::Write;
        let cancel_file = std::env::var("PM_CANCEL_FILE").expect("PM_CANCEL_FILE");
        let url = std::env::var("PM_SERVICE_FIXTURE_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:18080".to_string());
        println!(
            "\n@@PM_EVENT {}",
            json!({"type": "service.ready", "url": url, "message": "fixture ready"})
        );
        let _ = std::io::stdout().flush();
        if mode == "ignore_cancel" {
            // Self-exit cap so a buggy supervisor can never hang the suite.
            std::thread::sleep(StdDuration::from_millis(fixture_linger_ms(7_000)));
            return;
        }
        let deadline = Instant::now() + StdDuration::from_secs(10);
        while Instant::now() < deadline {
            if Path::new(&cancel_file).exists() {
                return;
            }
            std::thread::sleep(StdDuration::from_millis(20));
        }
    }

    fn real_fixture_spec(
        root: &Path,
        mode: &str,
        grace_secs: u64,
    ) -> (ServiceLaunchSpec, PathBuf, PathBuf) {
        let package_dir = root.join("pkg");
        let run_dir = root.join("run");
        let log_dir = root.join("logs");
        fs::create_dir_all(&package_dir).unwrap();
        fs::create_dir_all(&run_dir).unwrap();
        fs::create_dir_all(&log_dir).unwrap();
        let package_dir = canon_plain(&package_dir);
        let run_dir = canon_plain(&run_dir);
        let log_dir = canon_plain(&log_dir);
        let context_file = run_dir.join("context.json");
        fs::write(&context_file, b"{}").unwrap();
        let cancel_file = run_dir.join("cancel.requested");
        let log_file = log_dir.join("run.log");
        let exe = canon_plain(&std::env::current_exe().unwrap());
        let resolved = resolve_executable(
            &package_dir,
            &exe.to_string_lossy(),
            &WindowsPathEnv::from_vars(None, None),
        )
        .expect("resolve fixture executable");
        let mut environment = BTreeMap::new();
        environment.insert("PM_PROTOCOL_VERSION".into(), "1.0".into());
        environment.insert(
            "PM_CONTEXT_FILE".into(),
            context_file.to_string_lossy().into_owned(),
        );
        environment.insert(
            "PM_PACKAGE_DIR".into(),
            package_dir.to_string_lossy().into_owned(),
        );
        environment.insert("PM_RUN_DIR".into(), run_dir.to_string_lossy().into_owned());
        environment.insert(
            "PM_CANCEL_FILE".into(),
            cancel_file.to_string_lossy().into_owned(),
        );
        environment.insert("PM_RUN_ID".into(), Uuid::new_v4().to_string());
        environment.insert("PM_SERVICE_FIXTURE".into(), mode.to_string());
        environment.insert(
            "PM_SERVICE_FIXTURE_URL".into(),
            "http://127.0.0.1:18991".into(),
        );
        let spec = ServiceLaunchSpec {
            session_id: Uuid::new_v4().to_string(),
            executable: resolved,
            args: fixture_args(),
            working_dir: package_dir,
            environment,
            stop_grace_seconds: grace_secs,
            log_file: log_file.clone(),
            parser_context: EventContext::new(ProtocolVersion::new(1, 0), ScriptKind::Service),
        };
        (spec, log_file, cancel_file)
    }

    #[test]
    fn restart_gate_cas_has_a_single_winner() {
        let claimed_first = RestartGate::new();
        assert!(claimed_first.try_claim());
        assert!(
            !claimed_first.try_abandon(),
            "timeout must lose once the actor claimed"
        );
        assert!(!claimed_first.try_claim());
        assert!(!claimed_first.is_abandoned());

        let abandoned_first = RestartGate::new();
        assert!(abandoned_first.try_abandon());
        assert!(
            !abandoned_first.try_claim(),
            "actor must not start once the timeout won"
        );
        assert!(abandoned_first.is_abandoned());
        assert!(!abandoned_first.try_abandon());
    }

    #[test]
    fn response_wait_budget_covers_max_legal_service_grace_and_drain_margin() {
        assert_eq!(MAX_SERVICE_STOP_GRACE_SECONDS, 300);
        let budget = response_wait_budget();
        assert!(
            budget >= StdDuration::from_secs(300 + 10),
            "response budget {budget:?} must cover the longest legal grace plus drain margin"
        );
        assert!(
            budget < StdDuration::from_secs(3600),
            "response budget must remain bounded"
        );
    }

    #[test]
    fn real_force_termination_is_bounded_when_cancel_marker_cannot_be_written() {
        use crate::runtime::process_supervisor::test_support::{lock_process_tests, process_alive};
        use crate::runtime::process_supervisor::JOB_TERMINATED_EXIT_CODE;
        let _lock = lock_process_tests();
        let root = std::env::temp_dir().join(format!("pm-service-force-marker-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let (spec, log_file, cancel_file) = real_fixture_spec(&root, "ignore_cancel", 1);
        let (tx, rx) = mpsc::channel::<EventKind>();
        let observer: ServiceProcessObserver = Arc::new(move |kind| {
            let _ = tx.send(kind);
        });
        let mut process = ProcessServiceFactory
            .launch(spec, observer)
            .expect("spawn real fixture process");
        let ready = rx
            .recv_timeout(StdDuration::from_secs(15))
            .expect("fixture should emit service.ready");
        assert!(matches!(ready, EventKind::ServiceReady(_)));
        let pid = process.pid();
        fs::write(&cancel_file, b"external-marker-blocker").unwrap();
        assert!(
            process.request_cancel(CancelReason::User).is_err(),
            "cancel marker creation must fail when the marker path is occupied"
        );
        let started = Instant::now();
        let outcome = process
            .force_terminate()
            .expect("forced termination must not depend on the cancel marker");
        assert!(
            started.elapsed() < StdDuration::from_secs(3),
            "forced termination must be bounded; took {:?}",
            started.elapsed()
        );
        assert_eq!(outcome.exit_code, JOB_TERMINATED_EXIT_CODE as i64);
        assert_eq!(outcome.stop_mode, Some(StopMode::Terminated));
        let deadline = Instant::now() + StdDuration::from_secs(2);
        while process_alive(pid) {
            assert!(
                Instant::now() < deadline,
                "fixture process must be terminated"
            );
            std::thread::sleep(StdDuration::from_millis(10));
        }
        let log_text = fs::read_to_string(&log_file).unwrap_or_default();
        assert!(
            log_text.contains("service.ready"),
            "drained log should keep the ready line"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn real_force_termination_is_bounded_when_process_ignores_cancel() {
        use crate::runtime::process_supervisor::test_support::lock_process_tests;
        use crate::runtime::process_supervisor::JOB_TERMINATED_EXIT_CODE;
        let _lock = lock_process_tests();
        let root = std::env::temp_dir().join(format!("pm-service-force-ignore-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let (spec, _log_file, _cancel_file) = real_fixture_spec(&root, "ignore_cancel", 1);
        let (tx, rx) = mpsc::channel::<EventKind>();
        let observer: ServiceProcessObserver = Arc::new(move |kind| {
            let _ = tx.send(kind);
        });
        let mut process = ProcessServiceFactory
            .launch(spec, observer)
            .expect("spawn real fixture process");
        let _ = rx
            .recv_timeout(StdDuration::from_secs(15))
            .expect("fixture should emit service.ready");
        process
            .request_cancel(CancelReason::User)
            .expect("write cancel marker");
        let started = Instant::now();
        let outcome = process
            .force_terminate()
            .expect("force terminate uncooperative fixture");
        assert!(
            started.elapsed() < StdDuration::from_secs(3),
            "forced termination must be bounded; took {:?}",
            started.elapsed()
        );
        assert_eq!(outcome.exit_code, JOB_TERMINATED_EXIT_CODE as i64);
        assert_eq!(outcome.stop_mode, Some(StopMode::Terminated));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn real_process_adapter_forwards_ready_and_honours_cooperative_cancel() {
        use crate::runtime::process_supervisor::test_support::lock_process_tests;
        let _lock = lock_process_tests();
        let root =
            std::env::temp_dir().join(format!("pm-service-runtime-adapter-{}", Uuid::new_v4()));
        let package_dir = root.join("pkg");
        let run_dir = root.join("run");
        let log_dir = root.join("logs");
        fs::create_dir_all(&package_dir).unwrap();
        fs::create_dir_all(&run_dir).unwrap();
        fs::create_dir_all(&log_dir).unwrap();
        let package_dir = canon_plain(&package_dir);
        let run_dir = canon_plain(&run_dir);
        let log_dir = canon_plain(&log_dir);
        let context_file = run_dir.join("context.json");
        fs::write(&context_file, b"{}").unwrap();
        let cancel_file = run_dir.join("cancel.requested");
        let log_file = log_dir.join("run.log");

        let exe = canon_plain(&std::env::current_exe().unwrap());
        let resolved = resolve_executable(
            &package_dir,
            &exe.to_string_lossy(),
            &WindowsPathEnv::from_vars(None, None),
        )
        .expect("resolve fixture executable");
        let mut environment = BTreeMap::new();
        environment.insert("PM_PROTOCOL_VERSION".into(), "1.0".into());
        environment.insert(
            "PM_CONTEXT_FILE".into(),
            context_file.to_string_lossy().into_owned(),
        );
        environment.insert(
            "PM_PACKAGE_DIR".into(),
            package_dir.to_string_lossy().into_owned(),
        );
        environment.insert("PM_RUN_DIR".into(), run_dir.to_string_lossy().into_owned());
        environment.insert(
            "PM_CANCEL_FILE".into(),
            cancel_file.to_string_lossy().into_owned(),
        );
        environment.insert("PM_RUN_ID".into(), Uuid::new_v4().to_string());
        environment.insert("PM_SERVICE_FIXTURE".into(), "ready".into());
        environment.insert(
            "PM_SERVICE_FIXTURE_URL".into(),
            "http://127.0.0.1:18991".into(),
        );

        let spec = ServiceLaunchSpec {
            session_id: Uuid::new_v4().to_string(),
            executable: resolved,
            args: fixture_args(),
            working_dir: package_dir.clone(),
            environment,
            stop_grace_seconds: 5,
            log_file: log_file.clone(),
            parser_context: EventContext::new(ProtocolVersion::new(1, 0), ScriptKind::Service),
        };

        let (tx, rx) = mpsc::channel::<EventKind>();
        let observer: ServiceProcessObserver = Arc::new(move |kind| {
            let _ = tx.send(kind);
        });
        let factory = ProcessServiceFactory;
        let mut process = factory
            .launch(spec, observer)
            .expect("spawn real fixture process");

        let ready = rx
            .recv_timeout(StdDuration::from_secs(15))
            .expect("fixture should emit service.ready");
        match ready {
            EventKind::ServiceReady(event) => {
                assert_eq!(event.url, "http://127.0.0.1:18991");
                assert_eq!(event.message.as_deref(), Some("fixture ready"));
            }
            other => panic!("expected service.ready, got {other:?}"),
        }

        process
            .request_cancel(CancelReason::User)
            .expect("write cancel marker");
        let deadline = Instant::now() + StdDuration::from_secs(10);
        loop {
            if let Some(code) = process.wait_for_exit(StdDuration::from_millis(50)).unwrap() {
                assert_eq!(code, 0, "fixture exits 0 after cooperative cancel");
                break;
            }
            assert!(
                Instant::now() < deadline,
                "fixture did not observe cancel file"
            );
        }
        let outcome = process.finish().expect("drain fixture output");
        assert_eq!(outcome.exit_code, 0);
        assert_eq!(outcome.stop_mode, Some(StopMode::Graceful));
        let log_text = fs::read_to_string(&log_file).unwrap();
        assert!(
            log_text.contains("service.ready"),
            "log should record ready line"
        );
        let _ = fs::remove_dir_all(&root);
    }
}
