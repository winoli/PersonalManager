use super::*;
use crate::protocol::event_parser::{
    ArtifactKind, EventContext, EventKind, EventParser, LineOutcome, ScriptKind,
};
use crate::protocol::framer::FramedLine;
use crate::runtime::log_writer::{LogQuota, LogWriter};
use crate::runtime::process_supervisor::{self, CancelReason, LaunchSpec};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub trait PluginActionExecutor: Send + Sync {
    fn execute(
        &self,
        job: PluginActionJob,
        control: Arc<PluginActionControl>,
    ) -> Result<PluginActionOutcome, PluginActionExecError>;
}

const CANCEL_NONE: u8 = 0;
const CANCEL_USER: u8 = 1;
const CANCEL_TIMEOUT: u8 = 2;
const CANCEL_SHUTDOWN: u8 = 3;
const CANCEL_RESTART: u8 = 4;

fn cancel_code(reason: CancelReason) -> u8 {
    match reason {
        CancelReason::User => CANCEL_USER,
        CancelReason::Timeout => CANCEL_TIMEOUT,
        CancelReason::Shutdown => CANCEL_SHUTDOWN,
        CancelReason::Restart => CANCEL_RESTART,
    }
}

fn code_cancel_reason(code: u8) -> Option<CancelReason> {
    match code {
        CANCEL_USER => Some(CancelReason::User),
        CANCEL_TIMEOUT => Some(CancelReason::Timeout),
        CANCEL_SHUTDOWN => Some(CancelReason::Shutdown),
        CANCEL_RESTART => Some(CancelReason::Restart),
        _ => None,
    }
}

#[derive(Debug)]
pub struct PluginActionControl {
    reason: AtomicU8,
    force_terminate: AtomicBool,
}

impl PluginActionControl {
    pub fn new() -> Self {
        Self {
            reason: AtomicU8::new(CANCEL_NONE),
            force_terminate: AtomicBool::new(false),
        }
    }

    /// First accepted cancel reason is locked (doc/03 搂8.2).
    pub fn request_cancel(&self, reason: CancelReason) -> bool {
        self.reason
            .compare_exchange(
                CANCEL_NONE,
                cancel_code(reason),
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
    }

    pub fn cancel_reason(&self) -> Option<CancelReason> {
        code_cancel_reason(self.reason.load(Ordering::SeqCst))
    }

    pub fn is_cancelled(&self) -> bool {
        self.reason.load(Ordering::SeqCst) != CANCEL_NONE
    }

    pub fn request_force_terminate(&self) {
        self.force_terminate.store(true, Ordering::SeqCst);
    }

    pub fn force_terminate_requested(&self) -> bool {
        self.force_terminate.load(Ordering::SeqCst)
    }
}

impl Default for PluginActionControl {
    fn default() -> Self {
        Self::new()
    }
}

/// Production executor backed by the shared `ProcessSupervisor` and Job
/// Object. Output is parsed as PMSP 1.2 plugin events and summarized in the
/// bounded protocol result shape.
pub struct ProcessPluginActionExecutor;

impl PluginActionExecutor for ProcessPluginActionExecutor {
    fn execute(
        &self,
        job: PluginActionJob,
        control: Arc<PluginActionControl>,
    ) -> Result<PluginActionOutcome, PluginActionExecError> {
        let spec = match LaunchSpec::from_resolved(
            &job.resolved_executable,
            &job.args,
            &job.working_dir,
            &job.environment,
            Duration::from_secs(job.stop_grace_seconds),
        ) {
            Ok(spec) => spec,
            Err(error) => {
                return Ok(PluginActionOutcome::failed(format!(
                    "cannot prepare plugin action launch: {error}"
                )))
            }
        };
        let log = LogWriter::open(&job.log_file, LogQuota::default())
            .ok()
            .map(|writer| Arc::new(Mutex::new(writer)));
        let parser = EventParser::new(EventContext::new(job.negotiated.core, ScriptKind::Plugin));
        let collected = Arc::new(Mutex::new(CollectedActionEvents::default()));
        let collected_observer = collected.clone();
        let observer: process_supervisor::LineObserver = Arc::new(move |line: FramedLine| {
            let parsed = parser.parse_line(&line);
            let mut target = collected_observer
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for warning in &parsed.warnings {
                target.push_warning(format!("{:?}: {}", warning.code, warning.message));
            }
            match parsed.outcome {
                LineOutcome::Event(event) => match event.kind {
                    EventKind::Result(result) => {
                        target.push_result(json!({
                            "type": "result",
                            "title": result.title,
                            "items": result.items.iter().map(|item| json!({
                                "label": item.label,
                                "value": scalar_to_json(&item.value),
                            })).collect::<Vec<_>>(),
                            "message": result.message,
                        }));
                    }
                    EventKind::Link(link) => {
                        target.push_link(json!({
                            "type": "link",
                            "label": link.label,
                            "url": link.url,
                            "description": link.description,
                            "message": link.message,
                        }));
                    }
                    EventKind::Artifact(artifact) => {
                        target.push_artifact(json!({
                            "type": "artifact",
                            "kind": match artifact.kind {
                                ArtifactKind::File => "file",
                                ArtifactKind::Directory => "directory",
                            },
                            "label": artifact.label,
                            "path": artifact.path,
                            "description": artifact.description,
                            "message": artifact.message,
                        }));
                    }
                    EventKind::UiBlocks(blocks) => {
                        target.push_ui_blocks(json!({
                            "type": "ui.blocks",
                            "sectionId": blocks.section_id,
                            "mode": match blocks.mode {
                                crate::protocol::event_parser::UiBlocksMode::Append => "append",
                                crate::protocol::event_parser::UiBlocksMode::Replace => "replace",
                            },
                            "blocks": blocks.blocks.iter().map(|slot| match slot {
                                crate::protocol::event_parser::UiBlockSlot::Valid(value) => value.clone(),
                                crate::protocol::event_parser::UiBlockSlot::Placeholder(placeholder) => json!({
                                    "kind": placeholder.claimed_kind,
                                    "invalid": true,
                                    "code": format!("{:?}", placeholder.code),
                                    "detail": placeholder.detail,
                                }),
                            }).collect::<Vec<_>>(),
                        }));
                    }
                    EventKind::Notify(notify) => {
                        target.push_warning(format!(
                            "notify event ignored by host bridge: {}",
                            notify.title
                        ));
                    }
                    _ => {}
                },
                LineOutcome::InvalidEvent(diagnostic) => {
                    target.push_warning(format!(
                        "invalid protocol event: {:?} {}",
                        diagnostic.code, diagnostic.detail
                    ));
                }
                LineOutcome::Log(_) => {}
            }
        });
        let mut process = match process_supervisor::spawn(spec, log, Some(observer)) {
            Ok(process) => process,
            Err(error) => {
                return Ok(PluginActionOutcome::failed(format!(
                    "cannot spawn plugin action process: {error}"
                )))
            }
        };
        let deadline = Instant::now() + Duration::from_secs(job.timeout_seconds);
        loop {
            if control.force_terminate_requested() {
                drop(process);
                return Ok(PluginActionOutcome {
                    exit_code: None,
                    timed_out: false,
                    cancelled: true,
                    failure_message: Some("forced shutdown deadline elapsed".to_string()),
                    ..PluginActionOutcome::exited(0)
                });
            }
            if let Some(reason) = control.cancel_reason() {
                let mut outcome = finalize_action_outcome(&collected);
                if reason == CancelReason::Timeout {
                    outcome.timed_out = true;
                } else {
                    outcome.cancelled = true;
                }
                if let Err(error) = process.request_cancel(reason) {
                    drop(process);
                    outcome.failure_message = Some(format!(
                        "cannot request cooperative cancel ({reason}): {error}"
                    ));
                    return Ok(outcome);
                }
                match process.wait() {
                    Ok(process_outcome) => {
                        outcome.exit_code = Some(process_outcome.exit_code as i64);
                    }
                    Err(error) => {
                        outcome.failure_message = Some(error.to_string());
                    }
                }
                return Ok(outcome);
            }
            if Instant::now() >= deadline {
                let mut outcome = finalize_action_outcome(&collected);
                outcome.timed_out = true;
                control.request_cancel(CancelReason::Timeout);
                if let Err(error) = process.request_cancel(CancelReason::Timeout) {
                    drop(process);
                    outcome.failure_message = Some(format!(
                        "cannot request cooperative timeout cancel: {error}"
                    ));
                    return Ok(outcome);
                }
                match process.wait() {
                    Ok(process_outcome) => {
                        outcome.exit_code = Some(process_outcome.exit_code as i64);
                    }
                    Err(error) => {
                        outcome.failure_message = Some(error.to_string());
                    }
                }
                return Ok(outcome);
            }
            match process.wait_for_exit(Duration::from_millis(25)) {
                Ok(Some(_)) => {
                    let mut outcome = finalize_action_outcome(&collected);
                    match process.wait() {
                        Ok(process_outcome) => {
                            outcome.exit_code = Some(process_outcome.exit_code as i64);
                        }
                        Err(error) => {
                            outcome.failure_message = Some(error.to_string());
                        }
                    }
                    return Ok(outcome);
                }
                Ok(None) => {}
                Err(error) => {
                    let mut outcome = finalize_action_outcome(&collected);
                    outcome.failure_message = Some(error.to_string());
                    return Ok(outcome);
                }
            }
        }
    }
}

fn scalar_to_json(value: &crate::protocol::event_parser::ScalarValue) -> Value {
    match value {
        crate::protocol::event_parser::ScalarValue::String(text) => Value::String(text.clone()),
        crate::protocol::event_parser::ScalarValue::Number(number) => Value::Number(number.clone()),
        crate::protocol::event_parser::ScalarValue::Bool(flag) => Value::Bool(*flag),
        crate::protocol::event_parser::ScalarValue::Null => Value::Null,
    }
}

#[derive(Default)]
struct CollectedActionEvents {
    results: Vec<Value>,
    ui_blocks: Vec<Value>,
    artifacts: Vec<Value>,
    links: Vec<Value>,
    warnings: Vec<String>,
}

impl CollectedActionEvents {
    fn push_result(&mut self, value: Value) {
        if self.results.len() < MAX_ACTION_RESULTS {
            self.results.push(value);
        } else {
            self.push_warning("result event persistence quota exceeded".to_string());
        }
    }

    fn push_ui_blocks(&mut self, value: Value) {
        if self.ui_blocks.len() < MAX_ACTION_UI_BLOCKS {
            self.ui_blocks.push(value);
        } else {
            self.push_warning("ui.blocks event persistence quota exceeded".to_string());
        }
    }

    fn push_artifact(&mut self, value: Value) {
        if self.artifacts.len() < MAX_ACTION_RESULTS {
            self.artifacts.push(value);
        } else {
            self.push_warning("artifact event persistence quota exceeded".to_string());
        }
    }

    fn push_link(&mut self, value: Value) {
        if self.links.len() < MAX_ACTION_RESULTS {
            self.links.push(value);
        } else {
            self.push_warning("link event persistence quota exceeded".to_string());
        }
    }

    fn push_warning(&mut self, warning: String) {
        if self.warnings.len() < MAX_ACTION_WARNINGS {
            self.warnings.push(warning);
        }
    }
}

fn finalize_action_outcome(collected: &Arc<Mutex<CollectedActionEvents>>) -> PluginActionOutcome {
    let mut guard = collected
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let events = std::mem::take(&mut *guard);
    PluginActionOutcome {
        exit_code: None,
        timed_out: false,
        cancelled: false,
        results: events.results,
        ui_blocks: events.ui_blocks,
        artifacts: events.artifacts,
        links: events.links,
        warnings: events.warnings,
        failure_message: None,
    }
}
