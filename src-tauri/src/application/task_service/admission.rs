//! Task request admission, idempotency, target conflict resolution and
//! queued-request cancellation.

use std::sync::Arc;

use chrono::Duration;
use hmac::{Hmac, Mac};
use serde_json::{json, Map, Value};
use sha2::Sha256;
use uuid::Uuid;

use crate::application::request_repository::{
    self as repo, RequestReason, RequestReceipt, RequestView, TriggerType,
};
use crate::domain::request_state::{RequestOutcome, RequestStatus};
use crate::domain::types::{resolve_trigger, ExecutionState, TriggerAction};
use crate::infrastructure::db::DbError;
use crate::protocol::context_builder::resolve_task_inputs;
use crate::protocol::event_parser::ScriptKind;
use crate::protocol::manifest_loader::parse_manifest_bytes;

use super::repo as task_repo;
use super::types::{
    db_error_to_task, format_ts, task_error_to_db, FrozenInput, PendingLaunch, QueuedSnapshot,
    ScheduleAcceptance, SubmitRequest, TaskError, TaskErrorCode, TaskServiceInner,
};

enum SubmitTxnResult {
    Started {
        receipt: RequestReceipt,
        frozen: FrozenInput,
        pending: PendingLaunch,
    },
    Enqueued {
        receipt: RequestReceipt,
        frozen: FrozenInput,
        snapshot: QueuedSnapshot,
        replaced_request: Option<String>,
    },
    Skipped {
        receipt: RequestReceipt,
    },
    Replay {
        receipt: RequestReceipt,
    },
}

fn accept_schedule_tx(
    tx: &rusqlite::Transaction<'_>,
    schedule: Option<&ScheduleAcceptance>,
    updated_at: &str,
) -> Result<(), DbError> {
    let Some(schedule) = schedule else {
        return Ok(());
    };
    let accepted = repo::accept_schedule_occurrence_tx(
        tx,
        &schedule.schedule_id,
        &schedule.expected_spec_json,
        &schedule.scheduled_at,
        &schedule.next_occurrence_utc,
        updated_at,
    )?;
    if !accepted {
        return Err(task_error_to_db(TaskError::conflict(
            "scheduled occurrence was already handled or the plan changed",
        )));
    }
    Ok(())
}

fn validate_idempotency_key(key: &str) -> Result<(), TaskError> {
    let valid = !key.is_empty()
        && key.len() <= 64
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
    if !valid {
        return Err(TaskError::invalid_argument(
            "idempotencyKey must match ^[A-Za-z0-9_-]{1,64}$",
        ));
    }
    Ok(())
}

fn canonical_inputs(inputs: &Map<String, Value>) -> Result<String, TaskError> {
    serde_jcs::to_string(&Value::Object(inputs.clone())).map_err(|error| {
        TaskError::invalid_argument(format!("inputs are not canonical JSON: {error}"))
    })
}

fn hmac_input_hmac(key: &[u8; 32], canonical: &str) -> String {
    type HmacSha256 = Hmac<Sha256>;
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC-SHA256 accepts any key length");
    mac.update(canonical.as_bytes());
    let bytes = mac.finalize().into_bytes();
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let a = a.as_bytes();
    let b = b.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn redacted_inputs_digest(resolved: &Map<String, Value>) -> String {
    json!({ "keys": resolved.keys().collect::<Vec<_>>() }).to_string()
}

impl TaskServiceInner {
    pub(super) fn submit(
        self: &Arc<Self>,
        request: SubmitRequest,
        schedule: Option<ScheduleAcceptance>,
    ) -> Result<RequestReceipt, TaskError> {
        if let Some(key) = &request.idempotency_key {
            validate_idempotency_key(key)?;
        }
        let now = self.clock.now();
        let now_ts = format_ts(now);
        let expires_at = format_ts(now + Duration::hours(24));

        let lock = self.target_lock(&request.registration_id);
        let guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());

        // 1. Identity, permission and target checks precede replay lookup
        //    (doc/03 §28.1-§28.2).
        let target_read = repo::load_target(&self.db, &request.registration_id)
            .map_err(TaskError::from)?
            .ok_or_else(|| {
                TaskError::new(
                    TaskErrorCode::TargetNotFound,
                    format!("task target `{}` was not found", request.registration_id),
                )
            })?;
        if !target_read.is_runnable() {
            return Err(TaskError::new(
                TaskErrorCode::TargetUnavailable,
                format!("task target `{}` is not runnable", request.registration_id),
            ));
        }
        self.authorizer
            .authorize(&request.principal, &request.registration_id)
            .map_err(|error| {
                if error.code == TaskErrorCode::Forbidden {
                    error
                } else {
                    TaskError::forbidden(error.message)
                }
            })?;

        // 2. Protected key material + RFC 8785 canonical input fingerprint.
        let key_material = match &request.idempotency_key {
            Some(_) => {
                let canonical = canonical_inputs(&request.inputs)?;
                let raw_key = self.key_store.load_or_create().map_err(|error| {
                    TaskError::idempotency_unavailable(format!(
                        "request idempotency key is unavailable: {error}"
                    ))
                })?;
                Some(hmac_input_hmac(&raw_key, &canonical))
            }
            None => None,
        };

        // 3. Read-only replay lookup before default merging / overlap decision.
        if let Some(key) = &request.idempotency_key {
            let hmac = key_material.as_ref().expect("key material");
            if let Some(dedup) =
                repo::find_dedup(&self.db, &request.principal, &request.registration_id, key)
                    .map_err(TaskError::from)?
            {
                if now_ts < dedup.expires_at {
                    if !constant_time_eq(&dedup.input_hmac, hmac) {
                        return Err(TaskError::conflict(
                            "idempotency key was already used with different inputs",
                        ));
                    }
                    return serde_json::from_str::<RequestReceipt>(&dedup.receipt_json).map_err(
                        |error| {
                            TaskError::new(
                                TaskErrorCode::Storage,
                                format!("stored idempotency receipt is invalid: {error}"),
                            )
                        },
                    );
                }
            }
        }

        // 4. One transaction for dedup recheck, validation, overlap decision,
        //    request row, queue replacement or Execution association,
        //    Activity rows and read-model revision.
        let txn_result = self
            .db
            .with_write_txn(|tx| {
                let target =
                    repo::load_target_tx(tx, &request.registration_id)?.ok_or_else(|| {
                        task_error_to_db(TaskError::new(
                            TaskErrorCode::TargetNotFound,
                            "task target no longer exists",
                        ))
                    })?;
                if !target.is_runnable() {
                    return Err(task_error_to_db(TaskError::new(
                        TaskErrorCode::TargetUnavailable,
                        "task target is not runnable",
                    )));
                }

                if let Some(key) = &request.idempotency_key {
                    let hmac = key_material.as_ref().expect("key material");
                    if let Some(existing) =
                        repo::find_dedup_tx(tx, &request.principal, &request.registration_id, key)?
                    {
                        if now_ts < existing.expires_at {
                            if !constant_time_eq(&existing.input_hmac, hmac) {
                                return Err(task_error_to_db(TaskError::conflict(
                                    "idempotency key was already used with different inputs",
                                )));
                            }
                            let receipt =
                                serde_json::from_str::<RequestReceipt>(&existing.receipt_json)
                                    .map_err(|error| {
                                        DbError::Msg(format!(
                                            "stored idempotency receipt is invalid: {error}"
                                        ))
                                    })?;
                            return Ok(SubmitTxnResult::Replay { receipt });
                        }
                        repo::delete_dedup_tx(tx, &existing.id)?;
                    }
                }

                let manifest_json = target.manifest_json.as_deref().ok_or_else(|| {
                    task_error_to_db(TaskError::new(
                        TaskErrorCode::TargetUnavailable,
                        "task manifest snapshot is missing",
                    ))
                })?;
                let manifest = parse_manifest_bytes(manifest_json.as_bytes()).map_err(|error| {
                    task_error_to_db(TaskError::new(
                        TaskErrorCode::TargetUnavailable,
                        format!("task manifest is invalid: {}", error.message),
                    ))
                })?;
                if manifest.kind != ScriptKind::Task {
                    return Err(task_error_to_db(TaskError::new(
                        TaskErrorCode::TargetUnavailable,
                        "target is not a task package",
                    )));
                }
                manifest.negotiate(&self.host).map_err(|error| {
                    task_error_to_db(TaskError::new(
                        TaskErrorCode::TargetUnavailable,
                        format!("task manifest is incompatible: {}", error.message),
                    ))
                })?;
                let resolved =
                    resolve_task_inputs(&manifest, &request.inputs).map_err(|error| {
                        task_error_to_db(TaskError::invalid_input(format!(
                            "invalid task inputs: {}",
                            error.message
                        )))
                    })?;
                let inputs_digest = redacted_inputs_digest(&resolved);
                if request.trigger_type == TriggerType::Manual {
                    // One-click refill of the last manual run (doc/01 §6.2.2); secret
                    // inputs are dropped before anything is persisted.
                    let manual =
                        crate::application::inputs::redacted_manual_inputs(&manifest, &resolved);
                    let manual_json = serde_json::to_string(&manual).map_err(|error| {
                        task_error_to_db(TaskError::new(
                            TaskErrorCode::Storage,
                            format!("cannot serialize manual inputs: {error}"),
                        ))
                    })?;
                    task_repo::update_last_manual_inputs_tx(
                        tx,
                        &target.task_id,
                        &manual_json,
                        now_ts.as_str(),
                    )?;
                }

                let active = repo::active_execution_count_tx(tx, &target.task_id)?;
                let has_queued = repo::queued_request_tx(tx, &request.registration_id)?.is_some();
                let action = resolve_trigger(
                    target.overlap_policy,
                    active,
                    has_queued,
                    target.max_parallel_executions,
                );
                let created_at = now_ts.as_str();
                let updated_at = now_ts.as_str();

                match action {
                    TriggerAction::Run => {
                        let request_id = Uuid::new_v4().to_string();
                        let execution_id = Uuid::new_v4().to_string();
                        let receipt = RequestReceipt::started(&request_id, &execution_id);
                        repo::insert_request_tx(
                            tx,
                            &request_id,
                            &request.registration_id,
                            request.trigger_type,
                            &request.principal,
                            target.package_generation,
                            request.scheduled_at.as_deref(),
                            Some(&inputs_digest),
                            RequestOutcome::Started,
                            RequestStatus::Started,
                            None,
                            created_at,
                            updated_at,
                        )?;
                        repo::insert_execution_tx(
                            tx,
                            &execution_id,
                            &target.task_id,
                            &request_id,
                            ExecutionState::Starting,
                            0,
                            Some(created_at),
                            created_at,
                            updated_at,
                        )?;
                        repo::link_execution_to_request_tx(
                            tx,
                            &request_id,
                            &execution_id,
                            updated_at,
                        )?;
                        repo::insert_activity_tx(
                            tx,
                            "request",
                            &request_id,
                            "request_admitted",
                            "Task request admitted",
                            Some(&json!({
                                "registrationId": request.registration_id,
                                "outcome": "started",
                                "executionId": execution_id
                            })),
                            created_at,
                        )?;
                        repo::insert_activity_tx(
                            tx,
                            "execution",
                            &execution_id,
                            "execution_created",
                            "Execution created",
                            Some(&json!({
                                "requestId": request_id,
                                "registrationId": request.registration_id
                            })),
                            created_at,
                        )?;
                        if let Some(key) = &request.idempotency_key {
                            let receipt_json = serde_json::to_string(&receipt)
                                .map_err(|e| DbError::Msg(e.to_string()))?;
                            repo::insert_dedup_tx(
                                tx,
                                &request.principal,
                                &request.registration_id,
                                key,
                                key_material.as_ref().expect("key material"),
                                &receipt_json,
                                &request_id,
                                created_at,
                                &expires_at,
                            )?;
                        }
                        accept_schedule_tx(tx, schedule.as_ref(), updated_at)?;
                        Ok(SubmitTxnResult::Started {
                            receipt,
                            frozen: FrozenInput::from_resolved(
                                &resolved,
                                target.package_generation,
                                target.authorization_revision,
                            )
                            .map_err(task_error_to_db)?,
                            pending: PendingLaunch {
                                execution_id,
                                request_id,
                                task_id: target.task_id.clone(),
                                registration_id: request.registration_id.clone(),
                            },
                        })
                    }
                    TriggerAction::RecordSkipped { reason } => {
                        let request_id = Uuid::new_v4().to_string();
                        let receipt = RequestReceipt::skipped(&request_id);
                        let reason = RequestReason::from(reason);
                        repo::insert_request_tx(
                            tx,
                            &request_id,
                            &request.registration_id,
                            request.trigger_type,
                            &request.principal,
                            target.package_generation,
                            request.scheduled_at.as_deref(),
                            Some(&inputs_digest),
                            RequestOutcome::Skipped,
                            RequestStatus::Skipped,
                            Some(reason),
                            created_at,
                            updated_at,
                        )?;
                        repo::insert_activity_tx(
                            tx,
                            "request",
                            &request_id,
                            "request_skipped",
                            "Task request skipped",
                            Some(&json!({
                                "registrationId": request.registration_id,
                                "reason": reason.as_str()
                            })),
                            created_at,
                        )?;
                        if let Some(key) = &request.idempotency_key {
                            let receipt_json = serde_json::to_string(&receipt)
                                .map_err(|e| DbError::Msg(e.to_string()))?;
                            repo::insert_dedup_tx(
                                tx,
                                &request.principal,
                                &request.registration_id,
                                key,
                                key_material.as_ref().expect("key material"),
                                &receipt_json,
                                &request_id,
                                created_at,
                                &expires_at,
                            )?;
                        }
                        accept_schedule_tx(tx, schedule.as_ref(), updated_at)?;
                        Ok(SubmitTxnResult::Skipped { receipt })
                    }
                    TriggerAction::Enqueue { replaces } => {
                        let replaced_request = if replaces {
                            match repo::queued_request_tx(tx, &request.registration_id)? {
                                Some(old) => {
                                    if !repo::transition_request_status_tx(
                                        tx,
                                        &old.id,
                                        RequestStatus::Queued,
                                        RequestStatus::Replaced,
                                        None,
                                        updated_at,
                                    )? {
                                        return Err(DbError::Msg(
                                            "queued request changed during replacement".into(),
                                        ));
                                    }
                                    repo::insert_activity_tx(
                                        tx,
                                        "request",
                                        &old.id,
                                        "request_replaced",
                                        "Queued request replaced",
                                        Some(&json!({
                                            "registrationId": request.registration_id
                                        })),
                                        created_at,
                                    )?;
                                    Some(old.id)
                                }
                                None => None,
                            }
                        } else {
                            None
                        };
                        let request_id = Uuid::new_v4().to_string();
                        let receipt = RequestReceipt::queued(&request_id);
                        repo::insert_request_tx(
                            tx,
                            &request_id,
                            &request.registration_id,
                            request.trigger_type,
                            &request.principal,
                            target.package_generation,
                            request.scheduled_at.as_deref(),
                            Some(&inputs_digest),
                            RequestOutcome::Queued,
                            RequestStatus::Queued,
                            None,
                            created_at,
                            updated_at,
                        )?;
                        repo::insert_activity_tx(
                            tx,
                            "request",
                            &request_id,
                            "request_queued",
                            "Task request queued",
                            Some(&json!({
                                "registrationId": request.registration_id
                            })),
                            created_at,
                        )?;
                        if let Some(key) = &request.idempotency_key {
                            let receipt_json = serde_json::to_string(&receipt)
                                .map_err(|e| DbError::Msg(e.to_string()))?;
                            repo::insert_dedup_tx(
                                tx,
                                &request.principal,
                                &request.registration_id,
                                key,
                                key_material.as_ref().expect("key material"),
                                &receipt_json,
                                &request_id,
                                created_at,
                                &expires_at,
                            )?;
                        }
                        accept_schedule_tx(tx, schedule.as_ref(), updated_at)?;
                        Ok(SubmitTxnResult::Enqueued {
                            receipt,
                            frozen: FrozenInput::from_resolved(
                                &resolved,
                                target.package_generation,
                                target.authorization_revision,
                            )
                            .map_err(task_error_to_db)?,
                            snapshot: QueuedSnapshot {
                                registration_id: request.registration_id.clone(),
                                package_generation: target.package_generation,
                                authorization_revision: target.authorization_revision,
                            },
                            replaced_request,
                        })
                    }
                }
            })
            .map_err(db_error_to_task)?;

        // 5. Memory snapshots are published after a successful commit while
        //    still holding the target lock, so cancel/replace/all-stop can
        //    only clear them after publication (never before). Process launch
        //    happens after the target lock is released.
        self.run_submit_hook();
        let mut pending_launch: Option<PendingLaunch> = None;
        let result = match txn_result {
            SubmitTxnResult::Replay { receipt } | SubmitTxnResult::Skipped { receipt } => {
                Ok(receipt)
            }
            SubmitTxnResult::Enqueued {
                receipt,
                frozen,
                snapshot,
                replaced_request,
            } => {
                if let Some(old_request) = replaced_request {
                    self.clear_frozen(&old_request);
                    self.queued
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .remove(&old_request);
                }
                self.frozen
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(receipt.request_id.clone(), frozen);
                self.queued
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(receipt.request_id.clone(), snapshot);
                Ok(receipt)
            }
            SubmitTxnResult::Started {
                receipt,
                frozen,
                pending,
            } => {
                self.frozen
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(pending.execution_id.clone(), frozen);
                self.bump_execution_revision(&pending.execution_id);
                pending_launch = Some(pending);
                Ok(receipt)
            }
        };
        drop(guard);
        if let Some(pending) = pending_launch {
            self.launch_attempt(pending);
        }
        result
    }

    pub(super) fn get_request(&self, request_id: &str) -> Result<Option<RequestView>, TaskError> {
        Ok(repo::load_request(&self.db, request_id)
            .map_err(TaskError::from)?
            .map(|record| record.view()))
    }

    pub(super) fn cancel_request(
        self: &Arc<Self>,
        request_id: &str,
    ) -> Result<RequestView, TaskError> {
        let record = repo::load_request(&self.db, request_id)
            .map_err(TaskError::from)?
            .ok_or_else(|| TaskError::not_found(format!("request `{request_id}` was not found")))?;
        let lock = self.target_lock(&record.registration_id);
        let guard = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let record = repo::load_request(&self.db, request_id)
            .map_err(TaskError::from)?
            .ok_or_else(|| TaskError::not_found(format!("request `{request_id}` was not found")))?;
        match record.status {
            RequestStatus::Cancelled => {
                self.clear_frozen(request_id);
                self.queued
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(request_id);
                return Ok(record.view());
            }
            RequestStatus::Queued => {}
            other => {
                return Err(TaskError::conflict(format!(
                    "request `{request_id}` in status {other:?} cannot be cancelled"
                )))
            }
        }
        let now_ts = format_ts(self.clock.now());
        let updated = self
            .db
            .with_write_txn(|tx| {
                let Some(current) = repo::load_request_tx(tx, request_id)? else {
                    return Err(task_error_to_db(TaskError::not_found(format!(
                        "request `{request_id}` was not found"
                    ))));
                };
                if current.status == RequestStatus::Cancelled {
                    return Ok(current);
                }
                if current.status != RequestStatus::Queued {
                    return Err(task_error_to_db(TaskError::conflict(format!(
                        "request `{request_id}` is no longer queued"
                    ))));
                }
                if !repo::transition_request_status_tx(
                    tx,
                    request_id,
                    RequestStatus::Queued,
                    RequestStatus::Cancelled,
                    Some(RequestReason::User),
                    &now_ts,
                )? {
                    return Err(task_error_to_db(TaskError::conflict(
                        "request is no longer queued",
                    )));
                }
                repo::insert_activity_tx(
                    tx,
                    "request",
                    request_id,
                    "request_cancelled",
                    "Queued request cancelled",
                    Some(&json!({
                        "registrationId": current.registration_id,
                        "reason": "user"
                    })),
                    &now_ts,
                )?;
                let mut next = current;
                next.status = RequestStatus::Cancelled;
                next.reason = Some(RequestReason::User);
                next.updated_at = now_ts.clone();
                Ok(next)
            })
            .map_err(db_error_to_task)?;
        // Clear the memory snapshots under the same target lock that
        // serializes submit publication / replacement.
        self.clear_frozen(request_id);
        self.queued
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(request_id);
        drop(guard);
        Ok(updated.view())
    }
}
