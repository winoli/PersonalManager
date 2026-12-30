//! Notification, notification channel/route, and quiet-hours commands.

use crate::application::notification_router::{
    DeliveryQuery, NotificationDeliveryRecord, NotificationRoute, NotificationRouteInput,
    QuietHours, TestNotificationResult,
};
use crate::application::plugins::PluginHostService;
use crate::application::read_models::{
    NotificationPage, NotificationQuery, NotificationReadState,
};
use crate::infrastructure::channels::{NotificationChannelInput, NotificationChannelView};
use crate::platform::windows::notifications::{
    NotificationActivation, NotificationEntityType, NotificationEvent, NotificationLevel,
    NotificationSource,
};
use serde::{Deserialize, Serialize};

use super::error::{plugin_bridge_invalid_argument, IpcError, IpcErrorCode};
use super::state::{run_blocking, AppState};

/// `window.pm.notify.send` payload (PMSP §6.2 / doc/03 §27.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct PluginNotificationPayload {
    pub level: String,
    pub title: String,
    pub message: String,
}

fn validate_notification_title(title: &str) -> Result<(), IpcError> {
    let count = title.chars().count();
    if title.trim().is_empty() || count > 120 {
        return Err(plugin_bridge_invalid_argument(
            "notification title must contain 1..=120 characters",
        ));
    }
    Ok(())
}

fn validate_notification_message(message: &str) -> Result<(), IpcError> {
    let count = message.chars().count();
    if message.trim().is_empty() || count > 1000 {
        return Err(plugin_bridge_invalid_argument(
            "notification message must contain 1..=1000 characters",
        ));
    }
    Ok(())
}

impl AppState {
    pub fn get_notifications(
        &self,
        query: NotificationQuery,
    ) -> Result<NotificationPage, IpcError> {
        self.read_models
            .notification_page(&query)
            .map_err(Into::into)
    }

    // -- Notification channels / routes / quiet hours ---------------------

    pub fn list_notification_channels(
        &self,
    ) -> Result<Vec<NotificationChannelView>, IpcError> {
        self.lifecycle
            .notification_router()
            .list_channels()
            .map_err(Into::into)
    }

    pub fn create_notification_channel(
        &self,
        input: NotificationChannelInput,
    ) -> Result<NotificationChannelView, IpcError> {
        self.lifecycle
            .notification_router()
            .create_channel(input)
            .map_err(Into::into)
    }

    pub fn update_notification_channel(
        &self,
        channel_id: &str,
        input: NotificationChannelInput,
    ) -> Result<NotificationChannelView, IpcError> {
        self.lifecycle
            .notification_router()
            .update_channel(channel_id, input)
            .map_err(Into::into)
    }

    pub fn delete_notification_channel(&self, channel_id: &str) -> Result<(), IpcError> {
        self.lifecycle
            .notification_router()
            .delete_channel(channel_id)
            .map_err(Into::into)
    }

    pub fn test_notification_channel(
        &self,
        channel_id: &str,
    ) -> Result<TestNotificationResult, IpcError> {
        self.lifecycle
            .notification_router()
            .test_send(channel_id)
            .map_err(Into::into)
    }

    pub fn list_notification_routes(&self) -> Result<Vec<NotificationRoute>, IpcError> {
        self.lifecycle
            .notification_router()
            .list_routes()
            .map_err(Into::into)
    }

    pub fn create_notification_route(
        &self,
        input: NotificationRouteInput,
    ) -> Result<NotificationRoute, IpcError> {
        self.lifecycle
            .notification_router()
            .create_route(input)
            .map_err(Into::into)
    }

    pub fn update_notification_route(
        &self,
        route_id: &str,
        input: NotificationRouteInput,
    ) -> Result<NotificationRoute, IpcError> {
        self.lifecycle
            .notification_router()
            .update_route(route_id, input)
            .map_err(Into::into)
    }

    pub fn delete_notification_route(&self, route_id: &str) -> Result<(), IpcError> {
        self.lifecycle
            .notification_router()
            .delete_route(route_id)
            .map_err(Into::into)
    }

    pub fn get_notification_deliveries(
        &self,
        query: DeliveryQuery,
    ) -> Result<Vec<NotificationDeliveryRecord>, IpcError> {
        self.lifecycle
            .notification_router()
            .list_deliveries(query)
            .map_err(Into::into)
    }

    pub fn get_quiet_hours(&self) -> Result<QuietHours, IpcError> {
        self.lifecycle
            .notification_router()
            .get_quiet_hours()
            .map_err(Into::into)
    }

    pub fn update_quiet_hours(&self, quiet_hours: QuietHours) -> Result<QuietHours, IpcError> {
        self.lifecycle
            .notification_router()
            .set_quiet_hours(quiet_hours)
            .map_err(Into::into)
    }

    pub fn mark_notifications_read(
        &self,
        through_activity_id: Option<i64>,
    ) -> Result<NotificationReadState, IpcError> {
        self.read_models
            .mark_notifications_read(through_activity_id)
            .map_err(Into::into)
    }

    pub fn mark_notification_ids_read(
        &self,
        ids: &[i64],
    ) -> Result<NotificationReadState, IpcError> {
        self.read_models
            .mark_notification_ids_read(ids)
            .map_err(Into::into)
    }

    pub fn send_plugin_notification(
        &self,
        registration_id: &str,
        payload: PluginNotificationPayload,
    ) -> Result<(), IpcError> {
        let db = self.lifecycle.database();
        let detail = PluginHostService::new(&db)
            .package_detail(registration_id)
            .map_err(IpcError::from)?;
        if detail.kind != "plugin" || !detail.trusted || !detail.available {
            return Err(IpcError::new(
                IpcErrorCode::Forbidden,
                "registration is not an available plugin",
            )
            .with_detail("forbidden"));
        }
        if !detail
            .permissions
            .iter()
            .any(|permission| permission == "notify")
        {
            return Err(IpcError::new(
                IpcErrorCode::Forbidden,
                "notify permission is required",
            )
            .with_detail("forbidden"));
        }
        let level = match payload.level.as_str() {
            "info" => NotificationLevel::Info,
            "warning" => NotificationLevel::Warning,
            "error" => NotificationLevel::Error,
            _ => {
                return Err(plugin_bridge_invalid_argument(
                    "notification level must be one of info, warning, error",
                ))
            }
        };
        validate_notification_title(&payload.title)?;
        validate_notification_message(&payload.message)?;
        let event = NotificationEvent {
            source: NotificationSource::Registration(registration_id.to_string()),
            level,
            title: payload.title,
            message: payload.message,
            activation: NotificationActivation::new(
                NotificationEntityType::Activity,
                registration_id,
                None,
            ),
        };
        self.lifecycle
            .publish_notification(event)
            .map_err(|error| {
                IpcError::new(IpcErrorCode::Storage, error.to_string())
                    .with_detail("notification_publish_failed")
            })?;
        Ok(())
    }
}
#[tauri::command]
#[specta::specta]
pub async fn get_notifications(
    state: tauri::State<'_, AppState>,
    query: Option<NotificationQuery>,
) -> Result<NotificationPage, IpcError> {
    run_blocking(state, move |app| app.get_notifications(query.unwrap_or_default())).await
}

// -- Notification channels / routes / quiet hours -------------------------
#[tauri::command]
#[specta::specta]
pub async fn list_notification_channels(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<NotificationChannelView>, IpcError> {
    run_blocking(state, |app| app.list_notification_channels()).await
}
#[tauri::command]
#[specta::specta]
pub async fn create_notification_channel(
    state: tauri::State<'_, AppState>,
    input: NotificationChannelInput,
) -> Result<NotificationChannelView, IpcError> {
    run_blocking(state, move |app| app.create_notification_channel(input)).await
}
#[tauri::command]
#[specta::specta]
pub async fn update_notification_channel(
    state: tauri::State<'_, AppState>,
    channel_id: String,
    input: NotificationChannelInput,
) -> Result<NotificationChannelView, IpcError> {
    run_blocking(state, move |app| {
        app.update_notification_channel(&channel_id, input)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn delete_notification_channel(
    state: tauri::State<'_, AppState>,
    channel_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| {
        app.delete_notification_channel(&channel_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn test_notification_channel(
    state: tauri::State<'_, AppState>,
    channel_id: String,
) -> Result<TestNotificationResult, IpcError> {
    run_blocking(state, move |app| {
        app.test_notification_channel(&channel_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn list_notification_routes(
    state: tauri::State<'_, AppState>,
) -> Result<Vec<NotificationRoute>, IpcError> {
    run_blocking(state, |app| app.list_notification_routes()).await
}
#[tauri::command]
#[specta::specta]
pub async fn create_notification_route(
    state: tauri::State<'_, AppState>,
    input: NotificationRouteInput,
) -> Result<NotificationRoute, IpcError> {
    run_blocking(state, move |app| app.create_notification_route(input)).await
}
#[tauri::command]
#[specta::specta]
pub async fn update_notification_route(
    state: tauri::State<'_, AppState>,
    route_id: String,
    input: NotificationRouteInput,
) -> Result<NotificationRoute, IpcError> {
    run_blocking(state, move |app| {
        app.update_notification_route(&route_id, input)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn delete_notification_route(
    state: tauri::State<'_, AppState>,
    route_id: String,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| app.delete_notification_route(&route_id)).await
}
#[tauri::command]
#[specta::specta]
pub async fn get_notification_deliveries(
    state: tauri::State<'_, AppState>,
    query: Option<DeliveryQuery>,
) -> Result<Vec<NotificationDeliveryRecord>, IpcError> {
    run_blocking(state, move |app| {
        app.get_notification_deliveries(query.unwrap_or_default())
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn get_quiet_hours(
    state: tauri::State<'_, AppState>,
) -> Result<QuietHours, IpcError> {
    run_blocking(state, |app| app.get_quiet_hours()).await
}
#[tauri::command]
#[specta::specta]
pub async fn update_quiet_hours(
    state: tauri::State<'_, AppState>,
    quiet_hours: QuietHours,
) -> Result<QuietHours, IpcError> {
    run_blocking(state, move |app| app.update_quiet_hours(quiet_hours)).await
}
#[tauri::command]
#[specta::specta]
pub async fn mark_notifications_read(
    state: tauri::State<'_, AppState>,
    through_activity_id: Option<i64>,
) -> Result<NotificationReadState, IpcError> {
    run_blocking(state, move |app| {
        app.mark_notifications_read(through_activity_id)
    })
    .await
}
#[tauri::command]
#[specta::specta]
pub async fn mark_notification_ids_read(
    state: tauri::State<'_, AppState>,
    ids: Vec<i64>,
) -> Result<NotificationReadState, IpcError> {
    run_blocking(state, move |app| app.mark_notification_ids_read(&ids)).await
}
#[tauri::command]
#[specta::specta]
pub async fn send_plugin_notification(
    state: tauri::State<'_, AppState>,
    registration_id: String,
    payload: PluginNotificationPayload,
) -> Result<(), IpcError> {
    run_blocking(state, move |app| {
        app.send_plugin_notification(&registration_id, payload)
    })
    .await
}
