//! Capability watch subscriptions and connection-scoped stream tracking.

use super::{caller_principal, row_text, CapabilitiesService, CapabilityCaller, CapabilityError};
use crate::application::ai_gateway::{GatewayEntryType, PrincipalType};
use crate::application::request_watch::{WatchCallback, WatchCaller, WatchHandle};
use std::collections::HashSet;

impl CapabilitiesService {
    // -- RequestWatch subscriptions / connection cleanup -------------------

    pub fn watch_execution(
        &self,
        caller_id: &str,
        mount_id: &str,
        execution_id: &str,
        callback: WatchCallback,
    ) -> Result<WatchHandle, CapabilityError> {
        let active = self.db.read_json(
            "SELECT name FROM external_callers WHERE id = ?1 AND enabled = 1",
            &[&caller_id],
        )?;
        let Some(row) = active.first() else {
            return Err(CapabilityError::unauthorized(
                "external caller is unavailable",
            ));
        };
        let caller = CapabilityCaller {
            caller_id: caller_id.to_string(),
            name: row_text(row, "name"),
            entry_type: GatewayEntryType::HttpApi,
            principal_type: PrincipalType::ExternalCaller,
        };
        self.watch_execution_for(&caller, mount_id, execution_id, callback)
    }

    /// Plugin bridge `watchExecution` subscription entry (PMSP §28.3).
    pub fn watch_execution_for(
        &self,
        caller: &CapabilityCaller,
        mount_id: &str,
        execution_id: &str,
        callback: WatchCallback,
    ) -> Result<WatchHandle, CapabilityError> {
        if mount_id.trim().is_empty() {
            return Err(CapabilityError::invalid_argument(
                "mountId must be a non-empty string",
            ));
        }
        if execution_id.trim().is_empty() {
            return Err(CapabilityError::invalid_argument(
                "executionId must be a non-empty string",
            ));
        }
        self.ensure_caller_active(caller)?;
        let watch_caller = WatchCaller::new(mount_id, caller_principal(caller));
        self.mounts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(mount_id.to_string());
        let handle = match self.watch.subscribe(watch_caller, execution_id, callback) {
            Ok(handle) => handle,
            Err(error) => {
                self.release_if_empty(mount_id);
                return Err(error.into());
            }
        };
        match self.watch.activate(&handle) {
            Ok(true) => Ok(handle),
            Ok(false) => {
                self.watch.release_mount(mount_id);
                self.mounts
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(mount_id);
                Err(CapabilityError::not_found("execution was not found"))
            }
            Err(error) => {
                self.watch.release_mount(mount_id);
                self.mounts
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(mount_id);
                Err(error.into())
            }
        }
    }

    fn release_if_empty(&self, mount_id: &str) {
        if self.watch.active_subscriptions_for_mount(mount_id) == 0 {
            self.mounts
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(mount_id);
        }
    }

    pub fn unsubscribe(&self, handle: &WatchHandle) -> bool {
        let removed = self.watch.unsubscribe(handle);
        self.release_if_empty(handle.mount_id());
        removed
    }

    pub fn release_mount(&self, mount_id: &str) -> usize {
        self.mounts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(mount_id);
        self.watch.release_mount(mount_id)
    }

    pub fn cancel_mount(&self, mount_id: &str, message: &str) -> usize {
        let count = self.watch.cancel_mount(mount_id, message);
        self.release_if_empty(mount_id);
        count
    }

    pub fn release_all_mounts(&self) {
        let mounts: Vec<String> = self
            .mounts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain()
            .collect();
        for mount in mounts {
            self.watch.release_mount(&mount);
        }
        let streams: Vec<String> = self
            .streams
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .drain()
            .map(|(mount, _)| mount)
            .collect();
        let _ = streams;
    }

    pub fn active_watch_subscriptions(&self) -> usize {
        self.watch.active_subscription_count()
    }

    pub fn active_watch_subscriptions_for_mount(&self, mount_id: &str) -> usize {
        self.watch.active_subscriptions_for_mount(mount_id)
    }

    pub fn begin_stream(&self, mount_id: &str) -> String {
        let stream_id = uuid::Uuid::new_v4().to_string();
        self.streams
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(mount_id.to_string())
            .or_default()
            .insert(stream_id.clone());
        stream_id
    }

    pub fn end_stream(&self, mount_id: &str, stream_id: &str) {
        let mut streams = self
            .streams
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(set) = streams.get_mut(mount_id) {
            set.remove(stream_id);
            if set.is_empty() {
                streams.remove(mount_id);
            }
        }
    }

    pub fn abort_mount_streams(&self, mount_id: &str) -> usize {
        self.streams
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(mount_id)
            .map(|set| set.len())
            .unwrap_or(0)
    }

    pub fn active_streams(&self) -> usize {
        self.streams
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .map(HashSet::len)
            .sum()
    }

    /// Cleanup performed by the HTTP listener when one client connection ends:
    /// releases every watch subscription and aborts streams bound to the
    /// connection-scoped mount id.
    pub fn connection_closed(&self, mount_id: &str) -> (usize, usize) {
        let streams = self.abort_mount_streams(mount_id);
        let watches = self.release_mount(mount_id);
        (watches, streams)
    }
}
