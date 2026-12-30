//! Activity, archived registration, history and managed log commands.

use crate::application::history_service::{
    ExecutionHistoryPage, ExecutionHistoryQuery, LogPage, LogPageQuery, LogTailQuery,
    RequestHistoryItem, RequestHistoryPage, RequestHistoryQuery, ServiceSessionDetail,
    ServiceSessionHistoryPage, ServiceSessionHistoryQuery,
};
use crate::application::read_models::{
    ActivityPage, ActivityQuery, ArchivedRegistrationDetail,
};

use super::error::IpcError;
use super::state::{run_blocking, AppState};

impl AppState {
    pub fn get_activity_page(&self, query: ActivityQuery) -> Result<ActivityPage, IpcError> {
        self.read_models
            .activity_page(&query)
            .map_err(Into::into)
    }

    pub fn get_archived_registration_detail(
        &self,
        registration_id: &str,
        activity_cursor: Option<i64>,
        activity_limit: Option<u32>,
    ) -> Result<ArchivedRegistrationDetail, IpcError> {
        self.read_models
            .archived_registration_detail(registration_id, activity_cursor, activity_limit)
            .map_err(Into::into)
    }

    // -- History & managed logs ---------------------------------------------

    pub fn get_task_request_history(
        &self,
        registration_id: &str,
        query: RequestHistoryQuery,
    ) -> Result<RequestHistoryPage, IpcError> {
        self.history
            .request_history(registration_id, &query)
            .map_err(Into::into)
    }

    pub fn get_request_detail(&self, request_id: &str) -> Result<RequestHistoryItem, IpcError> {
        self.history.request_detail(request_id).map_err(Into::into)
    }

    pub fn get_execution_history(
        &self,
        registration_id: &str,
        query: ExecutionHistoryQuery,
    ) -> Result<ExecutionHistoryPage, IpcError> {
        self.history
            .execution_history(registration_id, &query)
            .map_err(Into::into)
    }

    pub fn get_service_session_history(
        &self,
        registration_id: &str,
        query: ServiceSessionHistoryQuery,
    ) -> Result<ServiceSessionHistoryPage, IpcError> {
        self.history
            .service_session_history(registration_id, &query)
            .map_err(Into::into)
    }

    pub fn get_service_session_detail(
        &self,
        session_id: &str,
    ) -> Result<ServiceSessionDetail, IpcError> {
        self.history
            .service_session_detail(session_id)
            .map_err(Into::into)
    }

    pub fn get_run_log_page(
        &self,
        run_id: &str,
        query: LogPageQuery,
    ) -> Result<LogPage, IpcError> {
        self.history
            .run_log_page(run_id, &query)
            .map_err(Into::into)
    }

    pub fn tail_run_log(&self, run_id: &str, query: LogTailQuery) -> Result<LogPage, IpcError> {
        self.history
            .tail_run_log(run_id, &query)
            .map_err(Into::into)
    }

    pub fn get_service_log_page(
        &self,
        session_id: &str,
        query: LogPageQuery,
    ) -> Result<LogPage, IpcError> {
        self.history
            .service_log_page(session_id, &query)
            .map_err(Into::into)
    }

    pub fn tail_service_log(
        &self,
        session_id: &str,
        query: LogTailQuery,
    ) -> Result<LogPage, IpcError> {
        self.history
            .tail_service_log(session_id, &query)
            .map_err(Into::into)
    }
}
#[tauri::command]
#[specta::specta]
pub async fn get_activity_page(
    state: tauri::State<'_, AppState>,
    query: ActivityQuery,
) -> Result<ActivityPage, IpcError> {
    run_blocking(state, move |app| app.get_activity_page(query)).await
}
#[tauri::command]
#[specta::specta]
pub async fn get_archived_registration_detail(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    activity_cursor: Option<i64>,
    activity_limit: Option<u32>,
) -> Result<ArchivedRegistrationDetail, IpcError> {
    run_blocking(state, move |app| {
        app.get_archived_registration_detail(&registration_id, activity_cursor, activity_limit)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn get_task_request_history(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    query: Option<RequestHistoryQuery>,
) -> Result<RequestHistoryPage, IpcError> {
    let query = query.unwrap_or_default();
    run_blocking(state, move |app| {
        app.get_task_request_history(&registration_id, query)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn get_request_detail(
    state: tauri::State<'_, AppState>,
    request_id: String,
) -> Result<RequestHistoryItem, IpcError> {
    run_blocking(state, move |app| app.get_request_detail(&request_id)).await
}
#[tauri::command]
#[specta::specta]
pub async fn get_execution_history(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    query: Option<ExecutionHistoryQuery>,
) -> Result<ExecutionHistoryPage, IpcError> {
    let query = query.unwrap_or_default();
    run_blocking(state, move |app| {
        app.get_execution_history(&registration_id, query)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn get_service_session_history(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    query: Option<ServiceSessionHistoryQuery>,
) -> Result<ServiceSessionHistoryPage, IpcError> {
    let query = query.unwrap_or_default();
    run_blocking(state, move |app| {
        app.get_service_session_history(&registration_id, query)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn get_service_session_detail(
    state: tauri::State<'_, AppState>,
    session_id: String,
) -> Result<ServiceSessionDetail, IpcError> {
    run_blocking(state, move |app| app.get_service_session_detail(&session_id)).await
}
#[tauri::command]
#[specta::specta]
pub async fn get_run_log_page(
    state: tauri::State<'_, AppState>,
    run_id: String,
    query: Option<LogPageQuery>,
) -> Result<LogPage, IpcError> {
    let query = query.unwrap_or_default();
    run_blocking(state, move |app| app.get_run_log_page(&run_id, query)).await
}
#[tauri::command]
#[specta::specta]
pub async fn tail_run_log(
    state: tauri::State<'_, AppState>,
    run_id: String,
    query: Option<LogTailQuery>,
) -> Result<LogPage, IpcError> {
    let query = query.unwrap_or_default();
    run_blocking(state, move |app| app.tail_run_log(&run_id, query)).await
}
#[tauri::command]
#[specta::specta]
pub async fn get_service_log_page(
    state: tauri::State<'_, AppState>,
    session_id: String,
    query: Option<LogPageQuery>,
) -> Result<LogPage, IpcError> {
    let query = query.unwrap_or_default();
    run_blocking(state, move |app| {
        app.get_service_log_page(&session_id, query)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn tail_service_log(
    state: tauri::State<'_, AppState>,
    session_id: String,
    query: Option<LogTailQuery>,
) -> Result<LogPage, IpcError> {
    let query = query.unwrap_or_default();
    run_blocking(state, move |app| app.tail_service_log(&session_id, query)).await
}
