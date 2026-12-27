//! Windows desktop notification adapter, activation payloads and navigation
//! targets (doc/01 §6.6, doc/02 §15, doc/03 §16).
//!
//! The desktop channel is pure presentation + activation routing; delivery
//! policy (Activity persistence, source rate limiting, non-blocking queue)
//! lives in `bootstrap::lifecycle`. Tests inject a recording sink and never
//! send real OS toasts.
#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationLevel {
    Info,
    Warning,
    Error,
}

impl NotificationLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

impl From<crate::protocol::event_parser::NotifyLevel> for NotificationLevel {
    fn from(level: crate::protocol::event_parser::NotifyLevel) -> Self {
        match level {
            crate::protocol::event_parser::NotifyLevel::Info => Self::Info,
            crate::protocol::event_parser::NotifyLevel::Warning => Self::Warning,
            crate::protocol::event_parser::NotifyLevel::Error => Self::Error,
        }
    }
}

impl fmt::Display for NotificationLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationEntityType {
    Task,
    Service,
    Gateway,
    Activity,
    System,
}

impl NotificationEntityType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Service => "service",
            Self::Gateway => "gateway",
            Self::Activity => "activity",
            Self::System => "system",
        }
    }
}

/// Notification click payload carried across single-instance activation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationActivation {
    pub entity_type: NotificationEntityType,
    pub entity_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
}

impl NotificationActivation {
    pub fn new(
        entity_type: NotificationEntityType,
        entity_id: impl Into<String>,
        run_id: Option<String>,
    ) -> Self {
        Self {
            entity_type,
            entity_id: entity_id.into(),
            run_id,
        }
    }

    pub fn task(entity_id: impl Into<String>, run_id: Option<String>) -> Self {
        Self::new(NotificationEntityType::Task, entity_id, run_id)
    }

    pub fn service(entity_id: impl Into<String>, run_id: Option<String>) -> Self {
        Self::new(NotificationEntityType::Service, entity_id, run_id)
    }

    pub fn gateway() -> Self {
        Self::new(NotificationEntityType::Gateway, "gateway", None)
    }

    pub fn route(&self) -> String {
        match self.entity_type {
            NotificationEntityType::Task => format!("/tasks/{}", self.entity_id),
            NotificationEntityType::Service => format!("/services/{}", self.entity_id),
            NotificationEntityType::Gateway => "/gateway".to_string(),
            NotificationEntityType::Activity | NotificationEntityType::System => {
                "/activity".to_string()
            }
        }
    }

    pub fn to_argument(&self) -> String {
        format!(
            "--pm-activate={}",
            serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
        )
    }

    pub fn from_argument(arg: &str) -> Option<Self> {
        if let Some(json) = arg.strip_prefix("--pm-activate=") {
            return serde_json::from_str(json).ok();
        }
        if let Some(json) = arg.strip_prefix("pm-activate:") {
            return serde_json::from_str(json).ok();
        }
        None
    }

    pub fn from_args<I, S>(args: I) -> Option<Self>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        args.into_iter()
            .find_map(|arg| Self::from_argument(arg.as_ref()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigationTarget {
    pub activation: NotificationActivation,
    pub route: String,
}

impl From<NotificationActivation> for NavigationTarget {
    fn from(activation: NotificationActivation) -> Self {
        let route = activation.route();
        Self { activation, route }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NotificationSource {
    Registration(String),
    Caller(String),
    System,
}

impl NotificationSource {
    pub fn bucket_key(&self) -> String {
        match self {
            Self::Registration(id) => format!("registration:{id}"),
            Self::Caller(id) => format!("caller:{id}"),
            Self::System => "system".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationEvent {
    pub source: NotificationSource,
    pub level: NotificationLevel,
    pub title: String,
    pub message: String,
    pub activation: NotificationActivation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopNotification {
    pub level: NotificationLevel,
    pub title: String,
    pub message: String,
    pub activation: NotificationActivation,
}

impl DesktopNotification {
    pub fn from_event(event: &NotificationEvent) -> Self {
        Self {
            level: event.level,
            title: event.title.clone(),
            message: event.message.clone(),
            activation: event.activation.clone(),
        }
    }

    pub fn activation_argument(&self) -> String {
        self.activation.to_argument()
    }
}

/// Presentation seam for the system desktop channel. Tests inject a recording
/// sink; production uses [`WindowsNotificationAdapter::system`].
pub trait DesktopNotificationSink: Send + Sync {
    fn show(&self, notification: &DesktopNotification) -> Result<(), String>;
}

/// Windows desktop notification adapter. It validates plain-text payloads and
/// forwards activation metadata to the configured sink.
pub struct WindowsNotificationAdapter {
    sink: Arc<dyn DesktopNotificationSink>,
}

impl WindowsNotificationAdapter {
    pub fn new(sink: Arc<dyn DesktopNotificationSink>) -> Self {
        Self { sink }
    }

    pub fn system() -> Self {
        Self::new(Arc::new(SystemToastSink))
    }

    pub fn show(&self, notification: &DesktopNotification) -> Result<(), String> {
        if notification.title.trim().is_empty() || notification.title.chars().count() > 120 {
            return Err("notification title must contain 1..=120 characters".to_string());
        }
        if notification.message.trim().is_empty() || notification.message.chars().count() > 1000 {
            return Err("notification message must contain 1..=1000 characters".to_string());
        }
        self.sink.show(notification)
    }
}

impl DesktopNotificationSink for WindowsNotificationAdapter {
    fn show(&self, notification: &DesktopNotification) -> Result<(), String> {
        WindowsNotificationAdapter::show(self, notification)
    }
}

fn escape_xml_attribute(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn escape_xml_text(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Build the Toast XML with the activation payload in the launch argument so
/// clicking the notification carries the entity/run identity to the app.
pub fn render_toast_xml(notification: &DesktopNotification) -> String {
    let launch = escape_xml_attribute(&notification.activation_argument());
    let title = escape_xml_text(&notification.title);
    let message = escape_xml_text(&notification.message);
    format!(
        "<toast launch=\"{launch}\"><visual><binding template=\"ToastGeneric\"><text>{title}</text><text>{message}</text></binding></visual></toast>"
    )
}

#[cfg(windows)]
struct SystemToastSink;

#[cfg(windows)]
impl DesktopNotificationSink for SystemToastSink {
    fn show(&self, notification: &DesktopNotification) -> Result<(), String> {
        use windows::core::HSTRING;
        use windows::Data::Xml::Dom::XmlDocument;
        use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
        let document = XmlDocument::new().map_err(|error| error.to_string())?;
        document
            .LoadXml(&HSTRING::from(render_toast_xml(notification)))
            .map_err(|error| error.to_string())?;
        let toast = ToastNotification::CreateToastNotification(&document)
            .map_err(|error| error.to_string())?;
        let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(
            "PersonalManager.Desktop",
        ))
        .map_err(|error| error.to_string())?;
        notifier.Show(&toast).map_err(|error| error.to_string())
    }
}

#[cfg(not(windows))]
struct SystemToastSink;

#[cfg(not(windows))]
impl DesktopNotificationSink for SystemToastSink {
    fn show(&self, _notification: &DesktopNotification) -> Result<(), String> {
        Err("Windows notifications are only available on Windows".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn activation_argument_round_trips_and_maps_routes() {
        let task = NotificationActivation::task("exec-123", Some("run-9".to_string()));
        let argument = task.to_argument();
        let parsed = NotificationActivation::from_argument(&argument).expect("parse argument");
        assert_eq!(parsed, task);
        assert_eq!(parsed.route(), "/tasks/exec-123");
        let from_args =
            NotificationActivation::from_args(["--flag".to_string(), argument]).unwrap();
        assert_eq!(from_args, task);

        let service = NotificationActivation::service("svc-7", None);
        assert_eq!(service.route(), "/services/svc-7");
        assert_eq!(
            NotificationActivation::from_args([
                "pm-activate:".to_string() + &serde_json::to_string(&service).unwrap()
            ])
            .unwrap(),
            service
        );
        assert_eq!(NotificationActivation::gateway().route(), "/gateway");
        assert!(NotificationActivation::from_argument("not-an-activation").is_none());
    }

    #[test]
    fn adapter_validates_payload_and_delegates_to_injected_sink() {
        let recorded: Arc<Mutex<Vec<DesktopNotification>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_recorded = recorded.clone();
        struct RecordingSink(Arc<Mutex<Vec<DesktopNotification>>>);
        impl DesktopNotificationSink for RecordingSink {
            fn show(&self, notification: &DesktopNotification) -> Result<(), String> {
                self.0.lock().unwrap().push(notification.clone());
                Ok(())
            }
        }
        let adapter = WindowsNotificationAdapter::new(Arc::new(RecordingSink(sink_recorded)));
        let notification = DesktopNotification {
            level: NotificationLevel::Warning,
            title: "备份失败".to_string(),
            message: "磁盘空间不足".to_string(),
            activation: NotificationActivation::task("exec-1", None),
        };
        adapter.show(&notification).unwrap();
        assert_eq!(recorded.lock().unwrap().as_slice(), &[notification]);
        let empty = DesktopNotification {
            level: NotificationLevel::Info,
            title: " ".to_string(),
            message: "x".to_string(),
            activation: NotificationActivation::gateway(),
        };
        assert!(adapter.show(&empty).is_err());
    }
}
