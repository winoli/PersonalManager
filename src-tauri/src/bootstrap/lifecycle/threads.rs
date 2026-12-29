//! Scheduler and activation background worker threads.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration as StdDuration, Instant};

use super::{Lifecycle, LifecycleInner};
// ---------------------------------------------------------------------------
// Background workers
// ---------------------------------------------------------------------------

pub(super) struct BackgroundThread {
    stop: Arc<AtomicBool>,
    done: Mutex<Option<mpsc::Receiver<()>>>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl BackgroundThread {
    fn spawn(
        name: &str,
        interval: StdDuration,
        stop: Arc<AtomicBool>,
        mut work: impl FnMut() + Send + 'static,
    ) -> Self {
        let (done_tx, done_rx) = mpsc::channel();
        let thread_stop = stop.clone();
        let join = thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                while !thread_stop.load(Ordering::SeqCst) {
                    work();
                    let deadline = Instant::now() + interval;
                    while Instant::now() < deadline {
                        if thread_stop.load(Ordering::SeqCst) {
                            break;
                        }
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        thread::sleep(remaining.min(StdDuration::from_millis(10)));
                    }
                }
                let _ = done_tx.send(());
            })
            .expect("failed to start background lifecycle worker");
        Self {
            stop,
            done: Mutex::new(Some(done_rx)),
            join: Mutex::new(Some(join)),
        }
    }

    pub(super) fn stop_and_join(&self, timeout: StdDuration) {
        self.stop.store(true, Ordering::SeqCst);
        let completed = match self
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
                .join
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
            {
                let _ = join.join();
            }
        } else {
            let _ = self
                .join
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
        }
    }
}

impl Lifecycle {
    pub(super) fn start_background_workers(&self) {
        if self.inner.config.scheduler_auto_tick {
            let weak: Weak<LifecycleInner> = Arc::downgrade(&self.inner);
            let stop = Arc::new(AtomicBool::new(false));
            let thread = BackgroundThread::spawn(
                "pm-scheduler",
                self.inner.config.scheduler_interval,
                stop,
                move || {
                    if let Some(inner) = weak.upgrade() {
                        if !inner.shutting_down.load(Ordering::SeqCst) {
                            if let Err(error) = inner.scheduler.tick() {
                                tracing::warn!(%error, "scheduler tick failed");
                            }
                        }
                    }
                },
            );
            *self
                .inner
                .scheduler_thread
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(thread);
        }
        if self.inner.config.activation_auto_poll {
            let weak: Weak<LifecycleInner> = Arc::downgrade(&self.inner);
            let stop = Arc::new(AtomicBool::new(false));
            let thread = BackgroundThread::spawn(
                "pm-activation",
                self.inner.config.activation_poll_interval,
                stop,
                move || {
                    if let Some(inner) = weak.upgrade() {
                        if !inner.shutting_down.load(Ordering::SeqCst) {
                            inner.poll_activations();
                        }
                    }
                },
            );
            *self
                .inner
                .activation_thread
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(thread);
        }
    }
}
