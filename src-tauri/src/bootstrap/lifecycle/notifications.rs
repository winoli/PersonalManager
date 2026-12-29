//! Notification runtime: activity persistence, routing and bounded delivery queue.

use crate::application::notification_router::NotificationRouter;
use crate::application::request_repository::insert_activity_tx;
use crate::infrastructure::db::Database;
use crate::platform::windows::notifications::{
    DesktopNotification, DesktopNotificationSink, NotificationEvent, WindowsNotificationAdapter,
};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration as StdDuration;

use super::types::LifecycleError;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationDisposition {
    Delivered,
    SuppressedRateLimit,
    QueueFull,
}

// ---------------------------------------------------------------------------
// Notification runtime
// ---------------------------------------------------------------------------

struct NotificationRuntimeInner {
    db: Arc<Database>,
    clock: Arc<dyn crate::application::task_service::Clock>,
    router: NotificationRouter,
    sender: Mutex<Option<SyncSender<DesktopNotification>>>,
    stop: Arc<AtomicBool>,
    done: Mutex<Option<mpsc::Receiver<()>>>,
    join: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Clone)]
pub struct NotificationRuntime {
    inner: Arc<NotificationRuntimeInner>,
}

impl NotificationRuntime {
    pub(super) fn new(
        db: Arc<Database>,
        clock: Arc<dyn crate::application::task_service::Clock>,
        sink: Arc<dyn DesktopNotificationSink>,
        router: NotificationRouter,
        queue_capacity: usize,
    ) -> Self {
        let adapter = WindowsNotificationAdapter::new(sink);
        let (sender, receiver) = mpsc::sync_channel::<DesktopNotification>(queue_capacity.max(1));
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let join = thread::Builder::new()
            .name("pm-notification".to_string())
            .spawn(move || {
                loop {
                    if worker_stop.load(Ordering::SeqCst) {
                        break;
                    }
                    match receiver.recv_timeout(StdDuration::from_millis(20)) {
                        Ok(notification) => {
                            if worker_stop.load(Ordering::SeqCst) {
                                break;
                            }
                            if let Err(error) = adapter.show(&notification) {
                                tracing::warn!(%error, "desktop notification delivery failed");
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => continue,
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
                let _ = done_tx.send(());
            })
            .expect("failed to start notification worker");
        Self {
            inner: Arc::new(NotificationRuntimeInner {
                db,
                clock,
                router,
                sender: Mutex::new(Some(sender)),
                stop,
                done: Mutex::new(Some(done_rx)),
                join: Mutex::new(Some(join)),
            }),
        }
    }

    fn format_ts(at: DateTime<Utc>) -> String {
        at.to_rfc3339_opts(SecondsFormat::Millis, true)
    }

    pub fn publish(
        &self,
        event: NotificationEvent,
    ) -> Result<NotificationDisposition, LifecycleError> {
        let now = self.inner.clock.now();
        let ts = Self::format_ts(now);
        let source_key = event.source.bucket_key();
        let route = event.activation.route();
        {
            let event = &event;
            let source_key = &source_key;
            let route = &route;
            self.inner.db.with_write_txn(|tx| {
                insert_activity_tx(
                    tx,
                    "notify",
                    &event.activation.entity_id,
                    "notification",
                    &event.title,
                    Some(&json!({
                        "level": event.level.as_str(),
                        "title": event.title,
                        "message": event.message,
                        "source": source_key,
                        "entityType": event.activation.entity_type.as_str(),
                        "entityId": event.activation.entity_id,
                        "runId": event.activation.run_id,
                        "route": route,
                        "activation": event.activation,
                    })),
                    &ts,
                )?;
                Ok(())
            })?;
        }
        // Dual-layer rate limiting, route matching, quiet hours and external
        // channel enqueueing live in NotificationRouter; source-level
        // suppression keeps the existing disposition contract.
        let outcome = self
            .inner
            .router
            .dispatch(&event, now)
            .map_err(|error| LifecycleError::new(error.to_string()))?;
        if outcome.source_suppressed {
            return Ok(NotificationDisposition::SuppressedRateLimit);
        }
        if !outcome.desktop {
            return Ok(NotificationDisposition::Delivered);
        }
        let sender = self
            .inner
            .sender
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let Some(sender) = sender else {
            return Ok(NotificationDisposition::QueueFull);
        };
        let notification = DesktopNotification::from_event(&event);
        match sender.try_send(notification) {
            Ok(()) => Ok(NotificationDisposition::Delivered),
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                Ok(NotificationDisposition::QueueFull)
            }
        }
    }

    pub(super) fn shutdown(&self, timeout: StdDuration) -> bool {
        self.inner.stop.store(true, Ordering::SeqCst);
        let sender = self
            .inner
            .sender
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        drop(sender);
        let completed = match self
            .inner
            .done
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            Some(done) => !matches!(done.recv_timeout(timeout), Err(RecvTimeoutError::Timeout)),
            None => true,
        };
        if completed {
            if let Some(join) = self
                .inner
                .join
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
            {
                let _ = join.join();
            }
        } else {
            let _ = self
                .inner
                .join
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
        }
        let router_stopped = self.inner.router.shutdown(timeout);
        completed && router_stopped
    }
}
