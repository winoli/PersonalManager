//! Retry scheduling, backoff/eligibility prechecks and invalid-retry
//! finalization.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::json;

use crate::application::request_repository::{self as repo, Principal, RequestReason};
use crate::domain::request_state::RequestStatus;
use crate::domain::task_state::ExecutionStateMachine;
use crate::domain::types::{ExecutionState, FailureReason};
use crate::infrastructure::db::DbError;
use crate::protocol::context_builder::resolve_task_inputs;
use crate::protocol::event_parser::ScriptKind;
use crate::protocol::manifest_loader::parse_manifest_bytes;
use crate::protocol::path_resolver::{
    resolve_executable, resolve_working_directory, WindowsPathEnv,
};

use super::types::{format_ts, FrozenInput, PendingLaunch, TaskError, TaskServiceInner};

impl TaskServiceInner {
    pub(super) fn process_due_retries(self: &Arc<Self>) -> Result<usize, TaskError> {
        let now_ts = format_ts(self.clock.now());
        let due = repo::due_retry_ids(&self.db, &now_ts).map_err(TaskError::from)?;
        let mut started = 0;
        for (execution_id, request_id, task_id, registration_id) in due {
            let pending = PendingLaunch {
                execution_id,
                request_id,
                task_id,
                registration_id,
            };
            if self.launch_attempt(pending) {
                started += 1;
            }
        }
        Ok(started)
    }

    /// Re-verify manifest, frozen inputs, executable/working paths and
    /// required capabilities outside the database lock. Used for both
    /// dequeue and retry (doc/02 §9.2 step 4, §13.1 v1.3).
    pub(super) fn validate_manifest_inputs_and_paths(
        &self,
        target: &repo::TaskTarget,
        frozen: &FrozenInput,
    ) -> Result<(), RequestReason> {
        let manifest_json = target
            .manifest_json
            .as_deref()
            .ok_or(RequestReason::ValidationFailed)?;
        let manifest = match parse_manifest_bytes(manifest_json.as_bytes()) {
            Ok(manifest) if manifest.kind == ScriptKind::Task => manifest,
            _ => return Err(RequestReason::ValidationFailed),
        };
        if manifest.negotiate(&self.host).is_err() {
            return Err(RequestReason::ValidationFailed);
        }
        let resolved = frozen
            .resolved()
            .map_err(|_| RequestReason::ValidationFailed)?;
        resolve_task_inputs(&manifest, &resolved).map_err(|_| RequestReason::ValidationFailed)?;
        let entry = manifest
            .entry
            .as_ref()
            .ok_or(RequestReason::ValidationFailed)?;
        let package_dir = PathBuf::from(&target.package_path);
        if !package_dir.is_dir() {
            return Err(RequestReason::ValidationFailed);
        }
        resolve_executable(
            &package_dir,
            &entry.executable,
            &WindowsPathEnv::from_current_process(),
        )
        .map_err(|_| RequestReason::ValidationFailed)?;
        resolve_working_directory(&package_dir, &entry.working_directory)
            .map_err(|_| RequestReason::ValidationFailed)?;
        Ok(())
    }

    /// Retry precheck that runs without holding the database mutex, so the
    /// authorizer may itself query the database (doc/03 §28.1: retries must
    /// re-verify the original principal, frozen package generation,
    /// authorization revision, availability/trust, paths and modules).
    pub(super) fn retry_invalid_precheck(
        &self,
        pending: &PendingLaunch,
        frozen: Option<&FrozenInput>,
    ) -> Result<Option<RequestReason>, DbError> {
        let Some(request) = repo::load_request(&self.db, &pending.request_id)? else {
            return Ok(Some(RequestReason::ValidationFailed));
        };
        if request.status != RequestStatus::Started
            || request.execution_id.as_deref() != Some(pending.execution_id.as_str())
        {
            return Ok(Some(RequestReason::ValidationFailed));
        }
        let Some(target) = repo::load_target(&self.db, &pending.registration_id)? else {
            return Ok(Some(RequestReason::PackageChanged));
        };
        if target.removed_at.is_some() || !target.available {
            return Ok(Some(RequestReason::PackageChanged));
        }
        if !target.trusted {
            return Ok(Some(RequestReason::AuthorizationChanged));
        }
        let Some(frozen) = frozen else {
            return Ok(Some(RequestReason::ValidationFailed));
        };
        if target.package_generation != request.package_generation
            || target.package_generation != frozen.package_generation
        {
            return Ok(Some(RequestReason::PackageChanged));
        }
        if target.authorization_revision != frozen.authorization_revision {
            return Ok(Some(RequestReason::AuthorizationChanged));
        }
        let principal = Principal::new(request.principal_type, request.principal_id.clone());
        if self
            .authorizer
            .authorize(&principal, &pending.registration_id)
            .is_err()
        {
            return Ok(Some(RequestReason::AuthorizationChanged));
        }
        if let Err(reason) = self.validate_manifest_inputs_and_paths(&target, frozen) {
            return Ok(Some(reason));
        }
        Ok(None)
    }

    /// Database-only retry recheck executed inside the Attempt-creation
    /// transaction; never calls the authorizer or the filesystem.
    pub(super) fn retry_db_invalid_reason_tx(
        tx: &rusqlite::Transaction<'_>,
        pending: &PendingLaunch,
        frozen: Option<&FrozenInput>,
    ) -> Result<Option<RequestReason>, DbError> {
        let Some(request) = repo::load_request_tx(tx, &pending.request_id)? else {
            return Ok(Some(RequestReason::ValidationFailed));
        };
        if request.status != RequestStatus::Started
            || request.execution_id.as_deref() != Some(pending.execution_id.as_str())
        {
            return Ok(Some(RequestReason::ValidationFailed));
        }
        let Some(target) = repo::load_target_tx(tx, &pending.registration_id)? else {
            return Ok(Some(RequestReason::PackageChanged));
        };
        if target.removed_at.is_some() || !target.available {
            return Ok(Some(RequestReason::PackageChanged));
        }
        if !target.trusted {
            return Ok(Some(RequestReason::AuthorizationChanged));
        }
        let Some(frozen) = frozen else {
            return Ok(Some(RequestReason::ValidationFailed));
        };
        if target.package_generation != request.package_generation
            || target.package_generation != frozen.package_generation
        {
            return Ok(Some(RequestReason::PackageChanged));
        }
        if target.authorization_revision != frozen.authorization_revision {
            return Ok(Some(RequestReason::AuthorizationChanged));
        }
        Ok(None)
    }

    pub(super) fn cancel_execution_before_retry_tx(
        tx: &rusqlite::Transaction<'_>,
        execution: &mut repo::ExecutionRecord,
        pending: &PendingLaunch,
        reason: RequestReason,
        now_ts: &str,
    ) -> Result<(), DbError> {
        let mut machine = ExecutionStateMachine::from_state(execution.state);
        machine
            .transition(ExecutionState::Cancelled)
            .map_err(|error| DbError::Msg(error.to_string()))?;
        execution.state = ExecutionState::Cancelled;
        execution.finished_at = Some(now_ts.to_string());
        execution.next_retry_at = None;
        execution.failure_reason = Some(FailureReason::UserCancelled);
        execution.updated_at = now_ts.to_string();
        repo::update_execution_tx(tx, &pending.execution_id, execution)?;
        repo::insert_activity_tx(
            tx,
            "execution",
            &pending.execution_id,
            "execution_cancelled",
            "Execution cancelled before retry",
            Some(&json!({
                "requestId": pending.request_id,
                "reason": reason.as_str(),
                "failureReason": repo::failure_reason_str(FailureReason::UserCancelled),
                "attempt": execution.attempt_count
            })),
            now_ts,
        )?;
        Ok(())
    }

    /// Atomically finalize a waiting_retry execution whose retry precheck
    /// failed. Returns false when the execution is no longer waiting_retry
    /// (terminal cancellation won or another tick already started it).
    pub(super) fn finalize_invalid_retry_locked(
        &self,
        pending: &PendingLaunch,
        reason: RequestReason,
    ) -> bool {
        let now_ts = format_ts(self.clock.now());
        match self.db.with_write_txn(|tx| {
            let Some(mut execution) = repo::load_execution_tx(tx, &pending.execution_id)? else {
                return Ok(false);
            };
            if execution.state != ExecutionState::WaitingRetry {
                return Ok(false);
            }
            Self::cancel_execution_before_retry_tx(tx, &mut execution, pending, reason, &now_ts)?;
            Ok(true)
        }) {
            Ok(finalized) => finalized,
            Err(error) => {
                tracing::error!(%error, execution_id = %pending.execution_id, "failed to cancel invalid retry");
                false
            }
        }
    }

    /// Clear a stale execution snapshot only when the DB says the execution is
    /// terminal (or gone). Never called for a live Running/Stopping/Starting
    /// retry, whose snapshot must survive concurrent ticks.
    pub(super) fn clear_frozen_if_execution_terminal(&self, execution_id: &str) {
        match repo::load_execution(&self.db, execution_id) {
            Ok(Some(execution)) if execution.state.is_terminal() => {
                self.clear_frozen(execution_id);
            }
            Ok(None) => self.clear_frozen(execution_id),
            _ => {}
        }
    }
}
