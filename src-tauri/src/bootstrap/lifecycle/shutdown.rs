//! Bounded global shutdown pipeline.

use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration as StdDuration, Instant};

use super::recovery::{scalar_i64, scrub_all_run_directories};
use super::types::{LifecycleError, ShutdownReport};
use super::Lifecycle;

impl Lifecycle {
    fn active_execution_count(&self) -> i64 {
        scalar_i64(
            &self.inner.db,
            "SELECT COUNT(*) AS n FROM executions
             WHERE state IN ('starting', 'running', 'waiting_retry', 'stopping')",
        )
        .unwrap_or(0)
    }

    fn live_service_session_count(&self) -> i64 {
        scalar_i64(
            &self.inner.db,
            "SELECT COUNT(*) AS n FROM service_sessions
             WHERE state IN ('starting', 'ready', 'running_not_ready', 'waiting_restart', 'stopping')",
        )
        .unwrap_or(0)
    }

    pub fn shutdown(&self) -> Result<ShutdownReport, LifecycleError> {
        let _guard = self
            .inner
            .shutdown_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if self.inner.shutting_down.load(Ordering::SeqCst) {
            return Ok(self
                .inner
                .shutdown_report
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
                .unwrap_or_default());
        }
        self.inner.shutting_down.store(true, Ordering::SeqCst);
        let started = Instant::now();

        // 1. Refuse new tasks/services (gates set above for services; task gate
        //    is set immediately below before stopping anything).
        // 1. Refuse new tasks/services (gates set above for services; task gate
        //    is set immediately below before stopping anything) and close the
        //    optional loopback gateway listener + bound subscriptions first.
        self.inner.gateway_http.shutdown();
        self.inner.tasks.begin_shutdown();
        self.inner.services.begin_shutdown();
        // Revoke every in-memory media token immediately on shutdown
        // (doc/02 §4, doc/03 §27) so no late media request can resolve while
        // draining.
        let _ = self.inner.media_protocol.revoke_all();
        // Stop plugin actions right after listeners close and before run
        // directories are scrubbed (doc/02 §9.2, §14.5).
        self.inner.plugin_actions.request_shutdown();

        // 3. Stop scheduler/activation workers before draining.
        if let Some(thread) = self
            .inner
            .scheduler_thread
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            thread.stop_and_join(StdDuration::from_millis(200));
        }
        if let Some(thread) = self
            .inner
            .activation_thread
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            thread.stop_and_join(StdDuration::from_millis(200));
        }

        let tasks_cancelled = self.active_execution_count() as usize;
        let services_stopped = self.live_service_session_count() as usize;

        // 4/5. Cancel queued/retry/task work and request service stops without
        //      blocking on any actor response.
        let _ = self.inner.tasks.stop_all_for_shutdown();
        self.inner.services.request_shutdown_stop();

        // 6. Wait within the global deadline.
        let deadline = started + self.inner.config.shutdown_deadline;
        let mut forced = false;
        loop {
            let tasks_active = self.active_execution_count();
            let services_active = self.live_service_session_count();
            let plugins_active = self.inner.plugin_actions.active_run_count();
            if tasks_active == 0 && services_active == 0 && plugins_active == 0 {
                break;
            }
            let now = Instant::now();
            if now >= deadline {
                forced = true;
                break;
            }
            let remaining = deadline.saturating_duration_since(now);
            thread::sleep(remaining.min(StdDuration::from_millis(10)));
        }

        // 7. Force termination after the deadline, then scrub contexts.
        if forced
            || self.active_execution_count() > 0
            || self.live_service_session_count() > 0
            || self.inner.plugin_actions.active_run_count() > 0
        {
            forced = true;
            self.inner.tasks.force_shutdown();
            self.inner.services.force_shutdown();
            self.inner.plugin_actions.force_shutdown();
            let cleanup_deadline = Instant::now() + StdDuration::from_millis(200);
            loop {
                if self.active_execution_count() == 0
                    && self.live_service_session_count() == 0
                    && self.inner.plugin_actions.active_run_count() == 0
                {
                    break;
                }
                if Instant::now() >= cleanup_deadline {
                    break;
                }
                thread::sleep(StdDuration::from_millis(5));
            }
        }
        let scrubbed_runs = scrub_all_run_directories(&self.inner.data_dir);

        // 8. Stop notification delivery queue (bounded), revoke every live
        //    run-scoped AI token and flush state.
        let revoked_tokens = self.inner.ai_gateway.revoke_all_run_tokens();
        let _ = revoked_tokens;
        let notifications_stopped = self
            .inner
            .notifications
            .shutdown(StdDuration::from_millis(300));

        let report = ShutdownReport {
            forced,
            tasks_cancelled,
            services_stopped,
            scrubbed_runs,
            duration: started.elapsed(),
            notifications_stopped,
        };
        *self
            .inner
            .shutdown_report
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(report.clone());
        Ok(report)
    }
}
