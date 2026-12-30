//! Queued-request dequeue and execution stop/shutdown coordination.

use std::sync::Arc;

use serde_json::json;
use uuid::Uuid;

use crate::application::request_repository::{self as repo, Principal, RequestReason};
use crate::domain::request_state::RequestStatus;
use crate::domain::task_state::ExecutionStateMachine;
use crate::domain::types::{ExecutionState, FailureReason};
use crate::infrastructure::db::DbError;
use crate::runtime::process_supervisor::CancelReason as ProcessCancelReason;

use super::repo as task_repo;
use super::types::{
    db_error_to_task, format_ts, task_error_to_db, ExecutionSnapshot, FrozenInput, PendingLaunch,
    TaskError, TaskErrorCode, TaskServiceInner,
};

enum StopTxn {
    Final {
        registration_id: String,
    },
    Stopping {
        #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
        registration_id: String,
        changed: bool,
    },
}

enum DequeueTxn {
    None,
    Cancelled {
        request_id: String,
    },
    Launch {
        pending: PendingLaunch,
        frozen: FrozenInput,
    },
}

impl TaskServiceInner {
    pub(super) fn stop_execution(
        self: &Arc<Self>,
        execution_id: &str,
    ) -> Result<ExecutionSnapshot, TaskError> {
        self.stop_execution_inner(execution_id)
    }

    pub(super) fn stop_execution_inner(
        self: &Arc<Self>,
        execution_id: &str,
    ) -> Result<ExecutionSnapshot, TaskError> {
        self.stop_execution_inner_with(execution_id, ProcessCancelReason::User, RequestReason::User)
    }

    pub(super) fn stop_execution_inner_with(
        self: &Arc<Self>,
        execution_id: &str,
        cancel_reason: ProcessCancelReason,
        request_reason: RequestReason,
    ) -> Result<ExecutionSnapshot, TaskError> {
        let lock = self.exec_lock(execution_id);
        let guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let now_ts = format_ts(self.clock.now());
        let outcome = self
            .db
            .with_write_txn(|tx| {
                let Some(mut execution) = repo::load_execution_tx(tx, execution_id)? else {
                    return Err(task_error_to_db(TaskError::not_found(format!(
                        "execution `{execution_id}` was not found"
                    ))));
                };
                if execution.state.is_terminal() {
                    return Err(task_error_to_db(TaskError::conflict(format!(
                        "execution `{execution_id}` already finished"
                    ))));
                }
                let registration_id =
                    task_repo::registration_id_for_execution_tx(tx, execution_id)?;
                let control = self
                    .runtimes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .get(execution_id)
                    .cloned();
                let immediate_final = execution.state == ExecutionState::WaitingRetry
                    || (execution.state == ExecutionState::Starting
                        && execution.attempt_count == 0
                        && control.is_none());
                if immediate_final {
                    let mut machine = ExecutionStateMachine::from_state(execution.state);
                    machine
                        .transition(ExecutionState::Cancelled)
                        .map_err(|error| DbError::Msg(error.to_string()))?;
                    execution.state = ExecutionState::Cancelled;
                    execution.finished_at = Some(now_ts.clone());
                    execution.next_retry_at = None;
                    execution.failure_reason = Some(FailureReason::UserCancelled);
                    execution.updated_at = now_ts.clone();
                    repo::update_execution_tx(tx, execution_id, &execution)?;
                    repo::insert_activity_tx(
                        tx,
                        "execution",
                        execution_id,
                        "execution_cancelled",
                        "Execution cancelled",
                        Some(&json!({
                            "requestId": execution.request_id,
                            "reason": request_reason.as_str()
                        })),
                        &now_ts,
                    )?;
                    return Ok(StopTxn::Final { registration_id });
                }
                if let Some(control) = &control {
                    control.request_cancel(cancel_reason);
                }
                let mut changed = false;
                if execution.state != ExecutionState::Stopping {
                    let mut machine = ExecutionStateMachine::from_state(execution.state);
                    machine
                        .transition(ExecutionState::Stopping)
                        .map_err(|error| DbError::Msg(error.to_string()))?;
                    execution.state = ExecutionState::Stopping;
                    execution.updated_at = now_ts.clone();
                    repo::update_execution_tx(tx, execution_id, &execution)?;
                    repo::insert_activity_tx(
                        tx,
                        "execution",
                        execution_id,
                        "execution_stopping",
                        "Execution stopping",
                        Some(&json!({ "requestId": execution.request_id })),
                        &now_ts,
                    )?;
                    changed = true;
                }
                Ok(StopTxn::Stopping {
                    registration_id,
                    changed,
                })
            })
            .map_err(db_error_to_task)?;

        match outcome {
            StopTxn::Final { registration_id } => {
                self.bump_execution_revision(execution_id);
                self.runtimes
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(execution_id);
                self.clear_frozen(execution_id);
                drop(guard);
                let snapshot = self.get_execution(execution_id)?.ok_or_else(|| {
                    TaskError::not_found(format!("execution `{execution_id}` was not found"))
                })?;
                if let Err(error) = self.try_dequeue_for_registration(&registration_id) {
                    tracing::error!(%error, "dequeue after stop failed");
                }
                Ok(snapshot)
            }
            StopTxn::Stopping {
                registration_id: _,
                changed,
            } => {
                if changed {
                    self.bump_execution_revision(execution_id);
                }
                let snapshot = self.get_execution(execution_id)?.ok_or_else(|| {
                    TaskError::not_found(format!("execution `{execution_id}` was not found"))
                })?;
                drop(guard);
                Ok(snapshot)
            }
        }
    }

    pub(super) fn stop_all(self: &Arc<Self>) -> Result<Vec<ExecutionSnapshot>, TaskError> {
        self.stop_all_with(ProcessCancelReason::User, RequestReason::User)
    }

    pub(super) fn stop_all_for_shutdown(
        self: &Arc<Self>,
    ) -> Result<Vec<ExecutionSnapshot>, TaskError> {
        self.stop_all_with(ProcessCancelReason::Shutdown, RequestReason::Shutdown)
    }

    pub(super) fn stop_all_with(
        self: &Arc<Self>,
        cancel_reason: ProcessCancelReason,
        request_reason: RequestReason,
    ) -> Result<Vec<ExecutionSnapshot>, TaskError> {
        let registrations = task_repo::stop_target_registrations(&self.db)?;
        let mut snapshots = Vec::new();
        for registration_id in registrations {
            snapshots.extend(self.stop_all_for_registration_with(
                &registration_id,
                cancel_reason,
                request_reason,
            )?);
        }
        Ok(snapshots)
    }

    pub(super) fn stop_all_for_registration(
        self: &Arc<Self>,
        registration_id: &str,
    ) -> Result<Vec<ExecutionSnapshot>, TaskError> {
        self.stop_all_for_registration_with(
            registration_id,
            ProcessCancelReason::User,
            RequestReason::User,
        )
    }

    pub(super) fn stop_all_for_registration_with(
        self: &Arc<Self>,
        registration_id: &str,
        cancel_reason: ProcessCancelReason,
        request_reason: RequestReason,
    ) -> Result<Vec<ExecutionSnapshot>, TaskError> {
        let now_ts = format_ts(self.clock.now());
        let active_ids = {
            let lock = self.target_lock(registration_id);
            let guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let (queued_cancelled, active_ids) = self
                .db
                .with_write_txn(|tx| {
                    let mut cancelled = None;
                    if let Some(queued) = repo::queued_request_tx(tx, registration_id)? {
                        if repo::transition_request_status_tx(
                            tx,
                            &queued.id,
                            RequestStatus::Queued,
                            RequestStatus::Cancelled,
                            Some(request_reason),
                            &now_ts,
                        )? {
                            repo::insert_activity_tx(
                                tx,
                                "request",
                                &queued.id,
                                "request_cancelled",
                                "Queued request cancelled",
                                Some(&json!({
                                    "registrationId": registration_id,
                                    "reason": request_reason.as_str()
                                })),
                                &now_ts,
                            )?;
                            cancelled = Some(queued.id);
                        }
                    }
                    let active = repo::active_execution_ids_tx(tx, registration_id)?;
                    Ok((cancelled, active))
                })
                .map_err(TaskError::from)?;
            // Clear the cancelled queue snapshot while still holding the
            // target lock so a concurrent submit cannot publish after it.
            if let Some(request_id) = queued_cancelled {
                self.clear_frozen(&request_id);
                self.queued
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&request_id);
            }
            drop(guard);
            active_ids
        };
        let mut snapshots = Vec::new();
        for execution_id in active_ids {
            match self.stop_execution_inner_with(&execution_id, cancel_reason, request_reason) {
                Ok(snapshot) => snapshots.push(snapshot),
                Err(error) if error.code == TaskErrorCode::Conflict => {}
                Err(error) => return Err(error),
            }
        }
        Ok(snapshots)
    }

    pub(super) fn try_dequeue_for_registration(
        self: &Arc<Self>,
        registration_id: &str,
    ) -> Result<(), TaskError> {
        let lock = self.target_lock(registration_id);
        let launch = {
            let guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let outcome = self.dequeue_under_lock(registration_id)?;
            drop(guard);
            outcome
        };
        if let Some(pending) = launch {
            self.launch_attempt(pending);
        }
        Ok(())
    }

    pub(super) fn dequeue_under_lock(
        &self,
        registration_id: &str,
    ) -> Result<Option<PendingLaunch>, TaskError> {
        let now_ts = format_ts(self.clock.now());

        // Precheck outside the database transaction/lock: the authorizer may
        // itself query the database, and path/module revalidation does file
        // system I/O (doc/02 §9.2 step 4).
        let Some(queued_pre) =
            repo::queued_request(&self.db, registration_id).map_err(TaskError::from)?
        else {
            return Ok(None);
        };
        let target_pre = repo::load_target(&self.db, registration_id).map_err(TaskError::from)?;
        let snapshot = self
            .queued
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&queued_pre.id)
            .cloned();
        let frozen = self
            .frozen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&queued_pre.id)
            .cloned();
        let precheck_reason = match target_pre.as_ref() {
            None => Some(RequestReason::PackageChanged),
            Some(target) => {
                if target.package_generation != queued_pre.package_generation
                    || target.removed_at.is_some()
                    || !target.available
                {
                    Some(RequestReason::PackageChanged)
                } else if !target.trusted {
                    Some(RequestReason::AuthorizationChanged)
                } else {
                    let principal =
                        Principal::new(queued_pre.principal_type, queued_pre.principal_id.clone());
                    if self
                        .authorizer
                        .authorize(&principal, registration_id)
                        .is_err()
                    {
                        Some(RequestReason::AuthorizationChanged)
                    } else {
                        match snapshot.as_ref() {
                            None => Some(RequestReason::ValidationFailed),
                            Some(snapshot)
                                if snapshot.registration_id != registration_id
                                    || snapshot.package_generation != target.package_generation
                                    || snapshot.authorization_revision
                                        != target.authorization_revision =>
                            {
                                Some(RequestReason::AuthorizationChanged)
                            }
                            Some(_) => match frozen.as_ref() {
                                None => Some(RequestReason::ValidationFailed),
                                Some(frozen)
                                    if frozen.package_generation != target.package_generation
                                        || frozen.authorization_revision
                                            != target.authorization_revision =>
                                {
                                    Some(RequestReason::AuthorizationChanged)
                                }
                                Some(frozen) => self
                                    .validate_manifest_inputs_and_paths(target, frozen)
                                    .err(),
                            },
                        }
                    }
                }
            }
        };

        let queued_id_pre = queued_pre.id.clone();
        let snapshot_for_txn = snapshot;
        let frozen_for_txn = frozen;
        let outcome = self
            .db
            .with_write_txn(|tx| {
                let Some(queued) = repo::queued_request_tx(tx, registration_id)? else {
                    return Ok(DequeueTxn::None);
                };
                if queued.id != queued_id_pre {
                    return Ok(DequeueTxn::None);
                }
                let cancel = |tx: &rusqlite::Transaction<'_>,
                              reason: RequestReason|
                 -> Result<DequeueTxn, DbError> {
                    repo::transition_request_status_tx(
                        tx,
                        &queued.id,
                        RequestStatus::Queued,
                        RequestStatus::Cancelled,
                        Some(reason),
                        &now_ts,
                    )?;
                    repo::insert_activity_tx(
                        tx,
                        "request",
                        &queued.id,
                        "request_cancelled",
                        "Queued request cancelled on dequeue",
                        Some(&json!({
                            "registrationId": registration_id,
                            "reason": reason.as_str()
                        })),
                        &now_ts,
                    )?;
                    Ok(DequeueTxn::Cancelled {
                        request_id: queued.id.clone(),
                    })
                };

                // Database-only recheck under the transaction (no authorizer,
                // no memory locks, no filesystem I/O).
                let db_reason = (|| -> Result<Option<RequestReason>, DbError> {
                    let Some(target) = repo::load_target_tx(tx, registration_id)? else {
                        return Ok(Some(RequestReason::PackageChanged));
                    };
                    if target.package_generation != queued.package_generation
                        || target.removed_at.is_some()
                        || !target.available
                    {
                        return Ok(Some(RequestReason::PackageChanged));
                    }
                    if !target.trusted {
                        return Ok(Some(RequestReason::AuthorizationChanged));
                    }
                    let Some(snapshot) = snapshot_for_txn.as_ref() else {
                        return Ok(Some(RequestReason::ValidationFailed));
                    };
                    if snapshot.registration_id != registration_id
                        || snapshot.package_generation != target.package_generation
                        || snapshot.authorization_revision != target.authorization_revision
                    {
                        return Ok(Some(RequestReason::AuthorizationChanged));
                    }
                    let Some(frozen) = frozen_for_txn.as_ref() else {
                        return Ok(Some(RequestReason::ValidationFailed));
                    };
                    if frozen.package_generation != target.package_generation
                        || frozen.authorization_revision != target.authorization_revision
                    {
                        return Ok(Some(RequestReason::AuthorizationChanged));
                    }
                    Ok(None)
                })()?;
                if let Some(reason) = precheck_reason.or(db_reason) {
                    return cancel(tx, reason);
                }
                let Some(target) = repo::load_target_tx(tx, registration_id)? else {
                    return cancel(tx, RequestReason::PackageChanged);
                };
                let Some(frozen) = frozen_for_txn.clone() else {
                    return cancel(tx, RequestReason::ValidationFailed);
                };
                let execution_id = Uuid::new_v4().to_string();
                if !repo::transition_request_status_tx(
                    tx,
                    &queued.id,
                    RequestStatus::Queued,
                    RequestStatus::Started,
                    None,
                    &now_ts,
                )? {
                    return Err(DbError::Msg(
                        "queued request changed during dequeue".to_string(),
                    ));
                }
                repo::insert_execution_tx(
                    tx,
                    &execution_id,
                    &target.task_id,
                    &queued.id,
                    ExecutionState::Starting,
                    0,
                    Some(&now_ts),
                    &now_ts,
                    &now_ts,
                )?;
                repo::link_execution_to_request_tx(tx, &queued.id, &execution_id, &now_ts)?;
                repo::insert_activity_tx(
                    tx,
                    "request",
                    &queued.id,
                    "request_dequeued",
                    "Queued request assigned an execution",
                    Some(&json!({
                        "registrationId": registration_id,
                        "executionId": execution_id
                    })),
                    &now_ts,
                )?;
                repo::insert_activity_tx(
                    tx,
                    "execution",
                    &execution_id,
                    "execution_created",
                    "Execution created",
                    Some(&json!({
                        "requestId": queued.id,
                        "registrationId": registration_id
                    })),
                    &now_ts,
                )?;
                Ok(DequeueTxn::Launch {
                    pending: PendingLaunch {
                        execution_id,
                        request_id: queued.id.clone(),
                        task_id: target.task_id.clone(),
                        registration_id: registration_id.to_string(),
                    },
                    frozen,
                })
            })
            .map_err(db_error_to_task)?;

        self.run_dequeue_hook();
        match outcome {
            DequeueTxn::None => Ok(None),
            DequeueTxn::Cancelled { request_id } => {
                self.clear_frozen(&request_id);
                self.queued
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&request_id);
                Ok(None)
            }
            DequeueTxn::Launch { pending, frozen } => {
                self.queued
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&pending.request_id);
                self.frozen
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&pending.request_id);
                self.frozen
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(pending.execution_id.clone(), frozen);
                self.bump_execution_revision(&pending.execution_id);
                Ok(Some(pending))
            }
        }
    }
}
