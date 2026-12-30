//! Task execution, scheduling and task policy commands.

use crate::application::management_service::{
    ManagementService, TaskPolicySnapshot, TaskScheduleDeleteResult, TaskSchedulePreview,
    TaskScheduleSnapshot,
};
use crate::application::read_models::{ExecutionCard, ExecutionDetail, TaskDetail};
use crate::application::registration_service::TaskPolicy;
use crate::application::request_repository::{Principal, RequestReceipt, RequestView};
use crate::application::task_service::{ExecutionSnapshot, SubmitRequest};
use crate::domain::schedule::ScheduleSpec;
use serde_json::{Map, Value};

use super::error::IpcError;
use super::state::{deny_allowed_action, run_blocking, AppState};

impl AppState {
    pub fn get_task_detail(&self, registration_id: &str) -> Result<TaskDetail, IpcError> {
        let mut detail = self.read_models.task_detail(registration_id)?;
        let tasks = self.lifecycle.task_service();
        for card in &mut detail.active_executions {
            if let Some(snapshot) = tasks.get_execution(&card.execution_id)? {
                apply_execution_snapshot(card, &snapshot);
            }
        }
        detail.next_retry_at = detail
            .active_executions
            .iter()
            .filter_map(|card| card.next_retry_at.clone())
            .min();
        if self.lifecycle.is_shutting_down() {
            deny_allowed_action(
                &mut detail.allowed_actions,
                "run",
                "application is shutting down",
            );
        }
        Ok(detail)
    }

    pub fn get_execution_detail(&self, execution_id: &str) -> Result<ExecutionDetail, IpcError> {
        let mut detail = self.read_models.execution_detail(execution_id)?;
        if let Some(snapshot) = self.lifecycle.task_service().get_execution(execution_id)? {
            apply_execution_snapshot(&mut detail.execution, &snapshot);
        }
        Ok(detail)
    }

    // -- Schedule / policy management --------------------------------------

    pub fn preview_task_schedule(
        &self,
        spec: &ScheduleSpec,
        count: Option<u32>,
    ) -> Result<TaskSchedulePreview, IpcError> {
        let db = self.lifecycle.database();
        let scheduler = self.lifecycle.scheduler();
        ManagementService::new(db.as_ref(), &scheduler, self.lifecycle.is_shutting_down())
            .preview_schedule(spec, count)
            .map_err(Into::into)
    }

    pub fn get_task_schedule(
        &self,
        registration_id: &str,
    ) -> Result<Option<TaskScheduleSnapshot>, IpcError> {
        let db = self.lifecycle.database();
        let scheduler = self.lifecycle.scheduler();
        ManagementService::new(db.as_ref(), &scheduler, self.lifecycle.is_shutting_down())
            .get_schedule(registration_id)
            .map_err(Into::into)
    }

    pub fn save_task_schedule(
        &self,
        registration_id: &str,
        spec: &ScheduleSpec,
        enabled: Option<bool>,
        scheduled_inputs: Option<serde_json::Value>,
    ) -> Result<TaskScheduleSnapshot, IpcError> {
        let db = self.lifecycle.database();
        let scheduler = self.lifecycle.scheduler();
        ManagementService::new(db.as_ref(), &scheduler, self.lifecycle.is_shutting_down())
            .save_schedule_with_inputs(registration_id, spec, enabled, scheduled_inputs)
            .map_err(Into::into)
    }

    pub fn set_task_schedule_enabled(
        &self,
        registration_id: &str,
        enabled: bool,
    ) -> Result<TaskScheduleSnapshot, IpcError> {
        let db = self.lifecycle.database();
        let scheduler = self.lifecycle.scheduler();
        ManagementService::new(db.as_ref(), &scheduler, self.lifecycle.is_shutting_down())
            .set_schedule_enabled(registration_id, enabled)
            .map_err(Into::into)
    }

    pub fn delete_task_schedule(
        &self,
        registration_id: &str,
    ) -> Result<TaskScheduleDeleteResult, IpcError> {
        let db = self.lifecycle.database();
        let scheduler = self.lifecycle.scheduler();
        ManagementService::new(db.as_ref(), &scheduler, self.lifecycle.is_shutting_down())
            .delete_schedule(registration_id)
            .map_err(Into::into)
    }

    pub fn update_task_policy(
        &self,
        registration_id: &str,
        policy: &TaskPolicy,
    ) -> Result<TaskPolicySnapshot, IpcError> {
        let db = self.lifecycle.database();
        let scheduler = self.lifecycle.scheduler();
        ManagementService::new(db.as_ref(), &scheduler, self.lifecycle.is_shutting_down())
            .update_task_policy(registration_id, policy)
            .map_err(Into::into)
    }

    pub fn run_task(
        &self,
        registration_id: &str,
        inputs: Option<Value>,
        idempotency_key: Option<String>,
    ) -> Result<RequestReceipt, IpcError> {
        if self.lifecycle.is_shutting_down() {
            return Err(IpcError::shutting_down());
        }
        let inputs: Map<String, Value> = match inputs {
            Some(Value::Object(map)) => map,
            Some(_) => {
                return Err(IpcError::validation("inputs must be a JSON object")
                    .with_detail("invalid_inputs"))
            }
            None => Map::new(),
        };
        let mut request = SubmitRequest::new(registration_id, Principal::user("local-user"))
            .with_inputs(inputs);
        if let Some(key) = idempotency_key {
            request = request.with_idempotency_key(key);
        }
        self.lifecycle.submit_task(request).map_err(IpcError::from)
    }

    pub fn stop_execution(&self, execution_id: &str) -> Result<ExecutionSnapshot, IpcError> {
        self.lifecycle
            .task_service()
            .stop_execution(execution_id)
            .map_err(IpcError::from)
    }

    pub fn stop_task_executions(
        &self,
        registration_id: &str,
    ) -> Result<Vec<ExecutionSnapshot>, IpcError> {
        self.lifecycle
            .task_service()
            .stop_all_for_registration(registration_id)
            .map_err(IpcError::from)
    }

    pub fn cancel_queued_request(&self, request_id: &str) -> Result<RequestView, IpcError> {
        self.lifecycle
            .task_service()
            .cancel_request(request_id)
            .map_err(IpcError::from)
    }
}

fn apply_execution_snapshot(card: &mut ExecutionCard, snapshot: &ExecutionSnapshot) {
    card.status = snapshot.status;
    card.attempt = snapshot.attempt;
    card.run_id = snapshot.run_id.clone();
    card.started_at = snapshot.started_at.clone();
    card.finished_at = snapshot.finished_at.clone();
    card.next_retry_at = snapshot.next_retry_at.clone();
    card.exit_code = snapshot.exit_code;
    card.stage = snapshot.stage.clone();
    card.progress = snapshot.progress.clone();
    card.failure_reason = snapshot.failure_reason();
}
#[tauri::command]
#[specta::specta]
pub async fn get_task_detail(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<TaskDetail, IpcError> {
    run_blocking(state, move |app| {
        app.get_task_detail(&registration_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn get_execution_detail(
    state: tauri::State<'_, AppState>,
    execution_id: String,
) -> Result<ExecutionDetail, IpcError> {
    run_blocking(state, move |app| {
        app.get_execution_detail(&execution_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn preview_task_schedule(
    state: tauri::State<'_, AppState>,
    spec: ScheduleSpec,
    count: Option<u32>,
) -> Result<TaskSchedulePreview, IpcError> {
    run_blocking(state, move |app| app.preview_task_schedule(&spec, count)).await
}
#[tauri::command]
#[specta::specta]
pub async fn get_task_schedule(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<Option<TaskScheduleSnapshot>, IpcError> {
    run_blocking(state, move |app| app.get_task_schedule(&registration_id)).await
}
#[tauri::command]
#[specta::specta]
pub async fn save_task_schedule(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    spec: ScheduleSpec,
    enabled: Option<bool>,
    scheduled_inputs: Option<serde_json::Value>,
) -> Result<TaskScheduleSnapshot, IpcError> {
    run_blocking(state, move |app| {
        app.save_task_schedule(&registration_id, &spec, enabled, scheduled_inputs)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn set_task_schedule_enabled(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    enabled: bool,
) -> Result<TaskScheduleSnapshot, IpcError> {
    run_blocking(state, move |app| {
        app.set_task_schedule_enabled(&registration_id, enabled)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn delete_task_schedule(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<TaskScheduleDeleteResult, IpcError> {
    run_blocking(state, move |app| app.delete_task_schedule(&registration_id)).await
}
#[tauri::command]
#[specta::specta]
pub async fn update_task_policy(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    policy: TaskPolicy,
) -> Result<TaskPolicySnapshot, IpcError> {
    run_blocking(state, move |app| {
        app.update_task_policy(&registration_id, &policy)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn run_task(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    inputs: Option<Value>,
    idempotency_key: Option<String>,
) -> Result<RequestReceipt, IpcError> {
    run_blocking(state, move |app| {
        app.run_task(&registration_id, inputs, idempotency_key)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn stop_execution(
    state: tauri::State<'_, AppState>,
    execution_id: String,
) -> Result<ExecutionSnapshot, IpcError> {
    run_blocking(state, move |app| app.stop_execution(&execution_id)).await
}
#[tauri::command]
#[specta::specta]
pub async fn stop_task_executions(
    state: tauri::State<'_, AppState>,
    registration_id: String,
) -> Result<Vec<ExecutionSnapshot>, IpcError> {
    run_blocking(state, move |app| {
        app.stop_task_executions(&registration_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn cancel_queued_request(
    state: tauri::State<'_, AppState>,
    request_id: String,
) -> Result<RequestView, IpcError> {
    run_blocking(state, move |app| app.cancel_queued_request(&request_id)).await
}
