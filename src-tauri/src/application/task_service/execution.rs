//! Execution and attempt orchestration: executor seam, process callback
//! bridge, attempt state transitions, job building and completion handling.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, Instant};

use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Map, Value};
use uuid::Uuid;

use crate::application::request_repository::{self as repo, TaskRequestRecord, TriggerType};
use crate::domain::task_state::{AttemptStateMachine, ExecutionStateMachine};
use crate::domain::types::{
    AttemptState, ExecutionState, FailureReason, RetryDecision, TaskRetryPolicy,
};
use crate::infrastructure::db::DbError;
use crate::protocol::context_builder::{
    build_environment, build_task_context, ContextBase, ContextPaths, ExecutionInput,
    ExternalCaller, TriggerInput,
};
use crate::protocol::event_parser::{
    EventContext, EventKind, EventParser, LineOutcome, ProtocolVersion, ScriptKind,
};
use crate::protocol::framer::FramedLine;
use crate::protocol::manifest_loader::{parse_manifest_bytes, Manifest, Negotiated};
use crate::protocol::path_resolver::{
    resolve_executable, resolve_working_directory, ResolvedExecutable, WindowsPathEnv,
};
use crate::runtime::log_writer::{LogQuota, LogWriter};
use crate::runtime::process_supervisor::{self, CancelReason as ProcessCancelReason, LaunchSpec};

use super::cleanup::{cleanup_attempt_run, cleanup_error, RunContextFile};
use super::state::RunControl;
use super::types::{
    format_ts, ExecutionUpdate, FrozenInput, PendingAttempt, PendingLaunch, TaskServiceInner,
};

/// Frozen launch input for one attempt; built by the service after the
/// attempt row is committed.
#[derive(Debug, Clone)]
pub struct AttemptJob {
    pub execution_id: String,
    pub request_id: String,
    pub registration_id: String,
    pub task_id: String,
    pub attempt_no: u32,
    pub run_id: String,
    pub manifest: Manifest,
    pub negotiated: Negotiated,
    pub resolved_executable: ResolvedExecutable,
    pub args: Vec<String>,
    pub working_dir: PathBuf,
    pub package_dir: PathBuf,
    pub run_dir: PathBuf,
    pub context_file: PathBuf,
    pub cancel_file: PathBuf,
    pub log_file: PathBuf,
    pub environment: BTreeMap<String, String>,
    pub context_json: String,
    pub frozen_inputs: Map<String, Value>,
    pub trigger_type: TriggerType,
    pub timeout_seconds: Option<u64>,
    pub stop_grace_seconds: u64,
    /// Retained handle to the `context.json` created for this attempt; the
    /// cleanup phase overwrites through this handle instead of following a
    /// replaced path.
    pub context: Arc<RunContextFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutorOutcome {
    Exited { exit_code: i64 },
    SpawnFailed { message: String },
    TimedOut,
    Failed { message: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutorError {
    pub message: String,
}

impl ExecutorError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for ExecutorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ExecutorError {}

/// Process execution seam. The production implementation is
/// [`ProcessExecutor`] over `ProcessSupervisor`; tests inject deterministic
/// scripts. `on_started` is called once after the OS process was created.
pub trait ScriptExecutor: Send + Sync {
    fn execute(
        &self,
        job: AttemptJob,
        control: Arc<RunControl>,
        on_started: &(dyn Fn() + Send + Sync),
    ) -> Result<ExecutorOutcome, ExecutorError>;
}

/// Production executor: builds a `LaunchSpec` from the frozen context,
/// spawns the process through the existing supervisor and enforces timeout
/// and external cancellation without holding any database transaction.
pub struct ProcessExecutor;

impl ScriptExecutor for ProcessExecutor {
    fn execute(
        &self,
        job: AttemptJob,
        control: Arc<RunControl>,
        on_started: &(dyn Fn() + Send + Sync),
    ) -> Result<ExecutorOutcome, ExecutorError> {
        let spec = match LaunchSpec::from_resolved(
            &job.resolved_executable,
            &job.args,
            &job.working_dir,
            &job.environment,
            StdDuration::from_secs(job.stop_grace_seconds),
        ) {
            Ok(spec) => spec,
            Err(error) => {
                return Ok(ExecutorOutcome::SpawnFailed {
                    message: error.to_string(),
                })
            }
        };
        let log = LogWriter::open(&job.log_file, LogQuota::default())
            .ok()
            .map(|writer| Arc::new(Mutex::new(writer)));
        let parser = EventParser::new(EventContext::new(job.negotiated.core, ScriptKind::Task));
        let control_events = control.clone();
        let observer: process_supervisor::LineObserver = Arc::new(move |line: FramedLine| {
            let parsed = parser.parse_line(&line);
            if let LineOutcome::Event(event) = parsed.outcome {
                control_events.emit_event(event.kind);
            }
        });
        let mut process = match process_supervisor::spawn(spec, log, Some(observer)) {
            Ok(process) => process,
            Err(error) => {
                return Ok(ExecutorOutcome::SpawnFailed {
                    message: error.to_string(),
                })
            }
        };
        on_started();
        let deadline = job
            .timeout_seconds
            .map(|seconds| Instant::now() + StdDuration::from_secs(seconds));
        loop {
            if control.force_terminate_requested() {
                // Dropping the ManagedProcess closes its Job Object
                // (KILL_ON_JOB_CLOSE), terminating only the owned tree.
                drop(process);
                return Ok(ExecutorOutcome::Failed {
                    message: "forced shutdown deadline elapsed".to_string(),
                });
            }
            if let Some(reason) = control.cancel_reason() {
                if let Err(error) = process.request_cancel(reason) {
                    // Without a cancel marker the supervisor's `wait()` would
                    // block until the script exits naturally. Drop the
                    // ManagedProcess instead: its existing Job Object
                    // (`KILL_ON_JOB_CLOSE`) terminates and releases the tree.
                    drop(process);
                    return Ok(ExecutorOutcome::Failed {
                        message: format!("cannot request cancel ({reason}): {error}"),
                    });
                }
                return match process.wait() {
                    Ok(outcome) => {
                        if reason == ProcessCancelReason::Timeout {
                            Ok(ExecutorOutcome::TimedOut)
                        } else {
                            Ok(ExecutorOutcome::Exited {
                                exit_code: outcome.exit_code as i64,
                            })
                        }
                    }
                    Err(error) => Ok(ExecutorOutcome::Failed {
                        message: error.to_string(),
                    }),
                };
            }
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                control.request_cancel(ProcessCancelReason::Timeout);
                if let Err(error) = process.request_cancel(ProcessCancelReason::Timeout) {
                    drop(process);
                    return Ok(ExecutorOutcome::Failed {
                        message: format!("cannot request cancel (timeout): {error}"),
                    });
                }
                return match process.wait() {
                    Ok(_) => Ok(ExecutorOutcome::TimedOut),
                    Err(error) => Ok(ExecutorOutcome::Failed {
                        message: error.to_string(),
                    }),
                };
            }
            match process.wait_for_exit(StdDuration::from_millis(25)) {
                Ok(Some(_)) => {
                    return match process.wait() {
                        Ok(outcome) => Ok(ExecutorOutcome::Exited {
                            exit_code: outcome.exit_code as i64,
                        }),
                        Err(error) => Ok(ExecutorOutcome::Failed {
                            message: error.to_string(),
                        }),
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    return Ok(ExecutorOutcome::Failed {
                        message: error.to_string(),
                    })
                }
            }
        }
    }
}

enum FinishTxn {
    Gone,
    WaitingRetry,
    Terminal { registration_id: String },
}

enum BeginAttemptOutcome {
    Start(PendingAttempt),
    Noop { terminal: bool },
    InvalidRetry { registration_id: String },
}

fn trigger_input(request: &TaskRequestRecord) -> Result<TriggerInput, String> {
    let caller = ExternalCaller::new(request.principal_id.clone(), request.principal_id.clone());
    match request.trigger_type {
        TriggerType::Manual => Ok(TriggerInput::Manual),
        TriggerType::Schedule => {
            let raw = request
                .scheduled_at
                .as_deref()
                .ok_or_else(|| "scheduled request has no scheduledAt".to_string())?;
            let scheduled_at = DateTime::parse_from_rfc3339(raw)
                .map_err(|error| format!("invalid scheduledAt: {error}"))?
                .with_timezone(&Utc);
            Ok(TriggerInput::Schedule { scheduled_at })
        }
        TriggerType::Api => Ok(TriggerInput::Api { caller }),
        TriggerType::Mcp => Ok(TriggerInput::Mcp { caller }),
        TriggerType::Plugin => Ok(TriggerInput::Plugin {
            plugin_id: request.principal_id.clone(),
            plugin_name: request.principal_id.clone(),
        }),
    }
}

impl TaskServiceInner {
    pub(super) fn launch_attempt(self: &Arc<Self>, pending: PendingLaunch) -> bool {
        let lock = self.exec_lock(&pending.execution_id);
        let guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());

        let current = match repo::load_execution(&self.db, &pending.execution_id) {
            Ok(Some(execution)) => execution,
            Ok(None) => {
                // Execution row is gone: no retry/attempt can still own it.
                self.clear_frozen(&pending.execution_id);
                return false;
            }
            Err(error) => {
                tracing::error!(%error, execution_id = %pending.execution_id, "failed to inspect execution before attempt");
                return false;
            }
        };
        if current.state.is_terminal() {
            self.clear_frozen(&pending.execution_id);
            return false;
        }
        let first_attempt = match (current.state, current.attempt_count) {
            (ExecutionState::Starting, 0) => true,
            (ExecutionState::WaitingRetry, _) => false,
            // Active attempt/retry (Running, Stopping, Starting with an
            // existing attempt): keep its frozen snapshot untouched.
            _ => return false,
        };
        let mut retry_frozen: Option<FrozenInput> = None;
        if !first_attempt {
            let frozen = self
                .frozen
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&pending.execution_id)
                .cloned();
            let precheck = match self.retry_invalid_precheck(&pending, frozen.as_ref()) {
                Ok(result) => result,
                Err(error) => {
                    tracing::error!(%error, execution_id = %pending.execution_id, "failed to re-verify retry");
                    return false;
                }
            };
            if let Some(reason) = precheck {
                let finalized = self.finalize_invalid_retry_locked(&pending, reason);
                if finalized {
                    self.bump_execution_revision(&pending.execution_id);
                    self.runtimes
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .remove(&pending.execution_id);
                    self.clear_frozen(&pending.execution_id);
                } else {
                    // If another tick already started this retry, its state is
                    // active and its snapshot must stay; if terminal
                    // cancellation won, drop any residual snapshot.
                    self.clear_frozen_if_execution_terminal(&pending.execution_id);
                }
                drop(guard);
                if finalized {
                    if let Err(error) = self.try_dequeue_for_registration(&pending.registration_id)
                    {
                        tracing::error!(%error, "dequeue after invalid retry failed");
                    }
                }
                return false;
            }
            retry_frozen = frozen;
        }

        let now = self.clock.now();
        let now_ts = format_ts(now);
        let retry_frozen_for_txn = retry_frozen.clone();
        let begin = self.db.with_write_txn(|tx| {
            let Some(mut execution) = repo::load_execution_tx(tx, &pending.execution_id)? else {
                return Ok(BeginAttemptOutcome::Noop { terminal: true });
            };
            let attempt_no = match execution.state {
                ExecutionState::Starting if execution.attempt_count == 0 => {
                    let mut machine = ExecutionStateMachine::from_state(execution.state);
                    machine
                        .transition(ExecutionState::Running)
                        .map_err(|error| DbError::Msg(error.to_string()))?;
                    execution.attempt_count + 1
                }
                ExecutionState::WaitingRetry => {
                    if let Some(reason) = Self::retry_db_invalid_reason_tx(
                        tx,
                        &pending,
                        retry_frozen_for_txn.as_ref(),
                    )? {
                        Self::cancel_execution_before_retry_tx(
                            tx,
                            &mut execution,
                            &pending,
                            reason,
                            &now_ts,
                        )?;
                        return Ok(BeginAttemptOutcome::InvalidRetry {
                            registration_id: pending.registration_id.clone(),
                        });
                    }
                    let mut machine = ExecutionStateMachine::from_state(execution.state);
                    machine
                        .transition(ExecutionState::Running)
                        .map_err(|error| DbError::Msg(error.to_string()))?;
                    execution.attempt_count + 1
                }
                _ => {
                    return Ok(BeginAttemptOutcome::Noop {
                        terminal: execution.state.is_terminal(),
                    })
                }
            };
            let run_id = Uuid::new_v4().to_string();
            let log_file = self
                .data_dir
                .join("logs")
                .join("tasks")
                .join(&pending.execution_id)
                .join(&run_id)
                .join("run.log");
            let log_path = log_file.to_string_lossy().into_owned();
            let mut attempt_machine = AttemptStateMachine::new();
            attempt_machine
                .transition(AttemptState::Starting)
                .map_err(|error| DbError::Msg(error.to_string()))?;
            let started_at = execution
                .started_at
                .clone()
                .unwrap_or_else(|| now_ts.clone());
            execution.state = ExecutionState::Running;
            execution.attempt_count = attempt_no;
            execution.started_at = Some(started_at);
            execution.finished_at = None;
            execution.next_retry_at = None;
            execution.exit_code = None;
            execution.failure_reason = None;
            execution.summary = None;
            execution.updated_at = now_ts.clone();
            repo::insert_attempt_tx(
                tx,
                &run_id,
                &pending.execution_id,
                attempt_no,
                attempt_machine.state(),
                Some(&now_ts),
                Some(&log_path),
                &now_ts,
                &now_ts,
            )?;
            repo::update_execution_tx(tx, &pending.execution_id, &execution)?;
            repo::insert_activity_tx(
                tx,
                "execution",
                &pending.execution_id,
                "attempt_started",
                "Attempt started",
                Some(&json!({
                    "requestId": pending.request_id,
                    "attempt": attempt_no,
                    "runId": run_id
                })),
                &now_ts,
            )?;
            Ok(BeginAttemptOutcome::Start(PendingAttempt {
                execution_id: pending.execution_id.clone(),
                request_id: pending.request_id.clone(),
                task_id: pending.task_id.clone(),
                registration_id: pending.registration_id.clone(),
                attempt_no,
                run_id,
                started_at: now,
            }))
        });
        let pending_attempt = match begin {
            Ok(BeginAttemptOutcome::Start(attempt)) => attempt,
            Ok(BeginAttemptOutcome::Noop { terminal }) => {
                if terminal {
                    self.clear_frozen(&pending.execution_id);
                }
                return false;
            }
            Ok(BeginAttemptOutcome::InvalidRetry { registration_id }) => {
                self.bump_execution_revision(&pending.execution_id);
                self.runtimes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&pending.execution_id);
                self.clear_frozen(&pending.execution_id);
                drop(guard);
                if let Err(error) = self.try_dequeue_for_registration(&registration_id) {
                    tracing::error!(%error, "dequeue after invalid retry failed");
                }
                return false;
            }
            Err(error) => {
                tracing::error!(%error, execution_id = %pending.execution_id, "failed to begin attempt");
                return false;
            }
        };
        self.begin_attempt_update(&pending_attempt.execution_id, pending_attempt.attempt_no);
        self.bump_execution_revision(&pending_attempt.execution_id);
        let control = Arc::new(RunControl::default());
        {
            let weak = Arc::downgrade(self);
            let sink_execution = pending_attempt.execution_id.clone();
            let sink_attempt = pending_attempt.attempt_no;
            control.set_event_sink(Arc::new(move |kind: EventKind| {
                if let Some(inner) = weak.upgrade() {
                    if let Some(update) = ExecutionUpdate::from_event(&kind) {
                        if let Err(error) =
                            inner.apply_execution_update(&sink_execution, sink_attempt, update)
                        {
                            tracing::error!(%error, "failed to apply execution event");
                        }
                    }
                }
            }));
        }
        self.runtimes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(pending_attempt.execution_id.clone(), control.clone());
        drop(guard);
        let inner = self.clone();
        let thread_pending = pending_attempt.clone();
        let thread_control = control.clone();
        match std::thread::Builder::new()
            .name(format!("pm-task-attempt-{}", pending_attempt.attempt_no))
            .spawn(move || inner.run_attempt_worker(thread_pending, thread_control))
        {
            Ok(_) => true,
            Err(error) => {
                self.runtimes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&pending_attempt.execution_id);
                self.finish_attempt(
                    &pending_attempt,
                    &control,
                    ExecutorOutcome::SpawnFailed {
                        message: format!("cannot start task worker thread: {error}"),
                    },
                );
                true
            }
        }
    }

    pub(super) fn run_attempt_worker(
        self: Arc<Self>,
        pending: PendingAttempt,
        control: Arc<RunControl>,
    ) {
        let job = match self.build_attempt_job(&pending) {
            Ok(job) => job,
            Err(message) => {
                self.finish_attempt(&pending, &control, ExecutorOutcome::SpawnFailed { message });
                return;
            }
        };
        if control.is_cancelled() {
            if let Err(error) = cleanup_attempt_run(&job.context, &job.run_dir) {
                tracing::error!(%error, execution_id = %pending.execution_id, "failed to scrub task run context");
            }
            self.finish_attempt(&pending, &control, ExecutorOutcome::Exited { exit_code: 0 });
            return;
        }
        let inner_started = self.clone();
        let pending_started = pending.clone();
        let on_started = move || {
            inner_started.mark_attempt_running(&pending_started);
        };
        let outcome = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.executor
                .execute(job.clone(), control.clone(), &on_started)
        })) {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(error)) => ExecutorOutcome::Failed {
                message: error.message,
            },
            Err(_) => ExecutorOutcome::SpawnFailed {
                message: "script executor panicked".to_string(),
            },
        };
        if let Err(error) = cleanup_attempt_run(&job.context, &job.run_dir) {
            tracing::error!(%error, execution_id = %pending.execution_id, "failed to scrub task run context");
        }
        self.finish_attempt(&pending, &control, outcome);
    }

    pub(super) fn mark_attempt_running(&self, pending: &PendingAttempt) {
        let lock = self.exec_lock(&pending.execution_id);
        let guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let now_ts = format_ts(self.clock.now());
        let changed = self.db.with_write_txn(|tx| {
            let Some(attempt) =
                repo::load_attempt_tx(tx, &pending.execution_id, pending.attempt_no)?
            else {
                return Ok(false);
            };
            if attempt.state.is_terminal() {
                return Ok(false);
            }
            let mut machine = AttemptStateMachine::from_state(attempt.state);
            if attempt.state == AttemptState::Starting {
                machine
                    .transition(AttemptState::Running)
                    .map_err(|error| DbError::Msg(error.to_string()))?;
            } else if attempt.state != AttemptState::Running {
                return Ok(false);
            }
            repo::update_attempt_state_tx(tx, &attempt.id, machine.state(), &now_ts)?;
            repo::insert_activity_tx(
                tx,
                "execution",
                &pending.execution_id,
                "attempt_running",
                "Attempt running",
                Some(&json!({
                    "attempt": pending.attempt_no,
                    "runId": attempt.id
                })),
                &now_ts,
            )?;
            Ok(true)
        });
        drop(guard);
        match changed {
            Ok(true) => {
                self.bump_execution_revision(&pending.execution_id);
            }
            Ok(false) => {}
            Err(error) => {
                tracing::error!(%error, execution_id = %pending.execution_id, "failed to mark attempt running");
            }
        }
    }

    pub(super) fn build_attempt_job(&self, pending: &PendingAttempt) -> Result<AttemptJob, String> {
        let frozen = self
            .frozen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&pending.execution_id)
            .cloned()
            .ok_or_else(|| "frozen input snapshot is missing".to_string())?;
        let inputs = frozen.resolved().map_err(|error| error.message)?;
        let request = repo::load_request(&self.db, &pending.request_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "request record is missing".to_string())?;
        let target = repo::load_target(&self.db, &pending.registration_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "task target is missing".to_string())?;
        if !target.is_runnable() {
            return Err("task target is no longer runnable".to_string());
        }
        let manifest_json = target
            .manifest_json
            .as_deref()
            .ok_or_else(|| "manifest snapshot is missing".to_string())?;
        let manifest = parse_manifest_bytes(manifest_json.as_bytes()).map_err(|e| e.message)?;
        let negotiated = manifest.negotiate(&self.host).map_err(|e| e.message)?;
        let entry = manifest
            .entry
            .as_ref()
            .ok_or_else(|| "manifest has no task entry".to_string())?;
        let package_dir = PathBuf::from(&target.package_path);
        let resolved_executable = resolve_executable(
            &package_dir,
            &entry.executable,
            &WindowsPathEnv::from_current_process(),
        )
        .map_err(|e| e.message)?;
        let working_dir = resolve_working_directory(&package_dir, &entry.working_directory)
            .map_err(|e| e.message)?;
        let run_id = pending.run_id.clone();
        let run_dir = self.data_dir.join("runs").join(&run_id);
        fs::create_dir_all(&run_dir)
            .map_err(|error| format!("cannot create run directory: {error}"))?;
        let log_dir = self
            .data_dir
            .join("logs")
            .join("tasks")
            .join(&pending.execution_id)
            .join(&run_id);
        let log_file = log_dir.join("run.log");
        let context_file = run_dir.join("context.json");
        let cancel_file = run_dir.join("cancel.requested");
        let registration_uuid = Uuid::parse_str(&pending.registration_id)
            .map_err(|error| format!("invalid registration id: {error}"))?;
        let run_uuid =
            Uuid::parse_str(&run_id).map_err(|error| format!("invalid run id: {error}"))?;
        let execution_uuid = Uuid::parse_str(&pending.execution_id)
            .map_err(|error| format!("invalid execution id: {error}"))?;
        let mut base = ContextBase::new(
            env!("CARGO_PKG_VERSION"),
            registration_uuid,
            run_uuid,
            pending.started_at,
            "zh-CN",
            "UTC",
            ContextPaths::new(
                package_dir.to_string_lossy().into_owned(),
                run_dir.to_string_lossy().into_owned(),
                log_dir.to_string_lossy().into_owned(),
                cancel_file.to_string_lossy().into_owned(),
            ),
            u32::try_from(target.stop_grace_seconds).unwrap_or(10),
        );
        if let Some(gateway) = &self.ai_gateway {
            let manifest_allows = manifest.kind != ScriptKind::Plugin
                || (manifest.has_permission("ai.gateway")
                    && negotiated.core.at_least(ProtocolVersion::new(1, 2)));
            if let Some(prepared) =
                gateway.prepare_run_gateway(&pending.registration_id, &run_id, manifest_allows)
            {
                base = base.with_ai_gateway(prepared.context);
            }
        }
        let trigger = trigger_input(&request)?;
        let context = build_task_context(
            &manifest,
            &negotiated,
            &base,
            &ExecutionInput::new(execution_uuid, pending.attempt_no)
                .with_request_id(pending.request_id.clone()),
            &trigger,
            &inputs,
        )
        .map_err(|error| error.message)?;
        let context_json =
            serde_json::to_string_pretty(&context).map_err(|error| error.to_string())?;
        let context_handle = match RunContextFile::create(&context_file, context_json.as_bytes()) {
            Ok(handle) => handle,
            Err(error) => {
                let mut message = error.to_string();
                match fs::remove_dir(&run_dir) {
                    Ok(()) => {}
                    Err(remove_error) if remove_error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(remove_error) => {
                        message.push_str(&format!(
                            "; {}",
                            cleanup_error("remove run directory", &run_dir, remove_error)
                        ));
                    }
                }
                return Err(message);
            }
        };
        let environment = build_environment(
            &manifest,
            &negotiated,
            &base,
            &context_file.to_string_lossy(),
        );
        let args = entry.args.clone();
        Ok(AttemptJob {
            execution_id: pending.execution_id.clone(),
            request_id: pending.request_id.clone(),
            registration_id: pending.registration_id.clone(),
            task_id: pending.task_id.clone(),
            attempt_no: pending.attempt_no,
            run_id,
            manifest,
            negotiated,
            resolved_executable,
            args,
            working_dir,
            package_dir,
            run_dir,
            context_file,
            cancel_file,
            log_file,
            environment,
            context_json,
            frozen_inputs: inputs,
            trigger_type: request.trigger_type,
            timeout_seconds: target.timeout_seconds,
            stop_grace_seconds: target.stop_grace_seconds,
            context: context_handle,
        })
    }

    pub(super) fn finish_attempt(
        self: &Arc<Self>,
        pending: &PendingAttempt,
        control: &Arc<RunControl>,
        outcome: ExecutorOutcome,
    ) {
        control.clear_event_sink();
        if let Some(gateway) = &self.ai_gateway {
            gateway.revoke_run(&pending.run_id);
        }
        let lock = self.exec_lock(&pending.execution_id);
        let guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = self.clock.now();
        let now_ts = format_ts(now);
        let execution_id = pending.execution_id.clone();
        let result = self.db.with_write_txn(|tx| {
            let Some(mut execution) = repo::load_execution_tx(tx, &execution_id)? else {
                return Ok(FinishTxn::Gone);
            };
            if execution.state.is_terminal() {
                return Ok(FinishTxn::Gone);
            }
            let Some(mut attempt) = repo::load_attempt_tx(tx, &execution_id, pending.attempt_no)?
            else {
                return Ok(FinishTxn::Gone);
            };
            let registration_id = pending.registration_id.clone();

            let exit_code = match &outcome {
                ExecutorOutcome::Exited { exit_code } => Some(*exit_code),
                _ => None,
            };
            let summary = match &outcome {
                ExecutorOutcome::SpawnFailed { message } | ExecutorOutcome::Failed { message } => {
                    Some(message.clone())
                }
                _ => None,
            };
            let (terminal_state, failure_reason) = match control.cancel_reason() {
                Some(ProcessCancelReason::Timeout) => {
                    (AttemptState::TimedOut, FailureReason::TimedOut)
                }
                Some(
                    ProcessCancelReason::User
                    | ProcessCancelReason::Shutdown
                    | ProcessCancelReason::Restart,
                ) => (AttemptState::Cancelled, FailureReason::UserCancelled),
                None => match &outcome {
                    ExecutorOutcome::Exited { exit_code } if *exit_code == 0 => {
                        (AttemptState::Succeeded, FailureReason::NonZeroExit)
                    }
                    ExecutorOutcome::Exited { .. } => {
                        (AttemptState::Failed, FailureReason::NonZeroExit)
                    }
                    ExecutorOutcome::SpawnFailed { .. } => {
                        (AttemptState::Failed, FailureReason::SpawnFailed)
                    }
                    ExecutorOutcome::TimedOut => (AttemptState::TimedOut, FailureReason::TimedOut),
                    ExecutorOutcome::Failed { .. } => {
                        (AttemptState::Failed, FailureReason::NonZeroExit)
                    }
                },
            };
            let succeeded = terminal_state == AttemptState::Succeeded;

            let mut attempt_machine = AttemptStateMachine::from_state(attempt.state);
            if attempt.state == AttemptState::Starting
                && matches!(
                    terminal_state,
                    AttemptState::Succeeded | AttemptState::TimedOut
                )
            {
                attempt_machine
                    .transition(AttemptState::Running)
                    .map_err(|error| DbError::Msg(error.to_string()))?;
            }
            attempt_machine
                .transition(terminal_state)
                .map_err(|error| DbError::Msg(error.to_string()))?;
            repo::finish_attempt_tx(
                tx,
                &attempt.id,
                &repo::AttemptFinish {
                    state: attempt_machine.state(),
                    exit_code,
                    failure_reason: if succeeded {
                        None
                    } else {
                        Some(failure_reason)
                    },
                    summary: summary.as_deref(),
                    finished_at: &now_ts,
                    updated_at: &now_ts,
                },
            )?;
            attempt.state = attempt_machine.state();

            if succeeded {
                let mut machine = ExecutionStateMachine::from_state(execution.state);
                machine
                    .transition(ExecutionState::Succeeded)
                    .map_err(|error| DbError::Msg(error.to_string()))?;
                execution.state = ExecutionState::Succeeded;
                execution.finished_at = Some(now_ts.clone());
                execution.next_retry_at = None;
                execution.exit_code = exit_code;
                execution.failure_reason = None;
                execution.summary = summary;
                execution.updated_at = now_ts.clone();
                repo::update_execution_tx(tx, &execution_id, &execution)?;
                repo::insert_activity_tx(
                    tx,
                    "execution",
                    &execution_id,
                    "execution_succeeded",
                    "Execution succeeded",
                    Some(&json!({
                        "requestId": pending.request_id,
                        "attempt": pending.attempt_no
                    })),
                    &now_ts,
                )?;
                return Ok(FinishTxn::Terminal { registration_id });
            }

            // A stop that landed between classification and completion always
            // wins as a user cancellation (never retried).
            let failure_reason = if execution.state == ExecutionState::Stopping {
                FailureReason::UserCancelled
            } else {
                failure_reason
            };
            let policy = match repo::load_target_tx(tx, &registration_id)? {
                Some(target) => TaskRetryPolicy {
                    timeout_seconds: target.timeout_seconds,
                    max_retries: target.max_retries,
                    retry_interval_seconds: target.retry_interval_seconds,
                    stop_grace_seconds: target.stop_grace_seconds,
                    max_parallel_executions: target.max_parallel_executions,
                },
                None => TaskRetryPolicy {
                    timeout_seconds: None,
                    max_retries: 0,
                    retry_interval_seconds: 30,
                    stop_grace_seconds: 10,
                    max_parallel_executions: 4,
                },
            };
            let decision = policy.decide(pending.attempt_no, failure_reason);
            match decision {
                RetryDecision::Schedule { delay_secs }
                    if execution.state != ExecutionState::Stopping =>
                {
                    let mut machine = ExecutionStateMachine::from_state(execution.state);
                    machine
                        .transition(ExecutionState::WaitingRetry)
                        .map_err(|error| DbError::Msg(error.to_string()))?;
                    let next_retry_at =
                        format_ts(now + Duration::seconds(delay_secs.min(i64::MAX as u64) as i64));
                    execution.state = ExecutionState::WaitingRetry;
                    execution.finished_at = None;
                    execution.next_retry_at = Some(next_retry_at.clone());
                    execution.exit_code = exit_code;
                    execution.failure_reason = Some(failure_reason);
                    execution.summary = summary;
                    execution.updated_at = now_ts.clone();
                    repo::update_execution_tx(tx, &execution_id, &execution)?;
                    repo::insert_activity_tx(
                        tx,
                        "execution",
                        &execution_id,
                        "execution_waiting_retry",
                        "Execution waiting for retry",
                        Some(&json!({
                            "requestId": pending.request_id,
                            "attempt": pending.attempt_no,
                            "failureReason": repo::failure_reason_str(failure_reason),
                            "nextRetryAt": next_retry_at
                        })),
                        &now_ts,
                    )?;
                    Ok(FinishTxn::WaitingRetry)
                }
                decision => {
                    let final_state = match decision {
                        RetryDecision::Finalize { state } => state,
                        RetryDecision::Schedule { .. } => ExecutionState::Cancelled,
                    };
                    let mut machine = ExecutionStateMachine::from_state(execution.state);
                    machine
                        .transition(final_state)
                        .map_err(|error| DbError::Msg(error.to_string()))?;
                    execution.state = final_state;
                    execution.finished_at = Some(now_ts.clone());
                    execution.next_retry_at = None;
                    execution.exit_code = exit_code;
                    execution.failure_reason = Some(failure_reason);
                    execution.summary = summary;
                    execution.updated_at = now_ts.clone();
                    repo::update_execution_tx(tx, &execution_id, &execution)?;
                    let (kind, message) = match final_state {
                        ExecutionState::Failed => ("execution_failed", "Execution failed"),
                        ExecutionState::TimedOut => ("execution_timed_out", "Execution timed out"),
                        ExecutionState::Cancelled => ("execution_cancelled", "Execution cancelled"),
                        ExecutionState::Interrupted => {
                            ("execution_interrupted", "Execution interrupted")
                        }
                        _ => ("execution_finished", "Execution finished"),
                    };
                    repo::insert_activity_tx(
                        tx,
                        "execution",
                        &execution_id,
                        kind,
                        message,
                        Some(&json!({
                            "requestId": pending.request_id,
                            "attempt": pending.attempt_no,
                            "failureReason": repo::failure_reason_str(failure_reason)
                        })),
                        &now_ts,
                    )?;
                    Ok(FinishTxn::Terminal { registration_id })
                }
            }
        });
        // Publish terminal/waiting memory state under the execution lock so a
        // concurrent launch cannot observe terminal while the snapshot is
        // still present, and a running retry keeps its snapshot.
        let mut dequeue_registration: Option<String> = None;
        match result {
            Ok(FinishTxn::Gone) => {}
            Ok(FinishTxn::WaitingRetry) => {
                self.close_attempt_update(&execution_id, pending.attempt_no);
                self.bump_execution_revision(&execution_id);
                self.runtimes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&execution_id);
            }
            Ok(FinishTxn::Terminal { registration_id }) => {
                self.close_attempt_update(&execution_id, pending.attempt_no);
                self.bump_execution_revision(&execution_id);
                self.runtimes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&execution_id);
                self.clear_frozen(&execution_id);
                dequeue_registration = Some(registration_id);
            }
            Err(error) => {
                tracing::error!(%error, execution_id = %execution_id, "failed to finish attempt");
            }
        }
        drop(guard);
        if let Some(registration_id) = dequeue_registration {
            if let Err(error) = self.try_dequeue_for_registration(&registration_id) {
                tracing::error!(%error, "dequeue after execution finish failed");
            }
        }
    }
}
