pub mod credentials;
pub mod job;
pub mod notifications;

use crate::platform::windows::notifications::NotificationActivation;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

/// Single-instance coordination seam (doc/02 §4). The primary instance owns
/// the lock; secondary launches forward their optional activation payload and
/// exit before opening the database/scheduler/services.
pub trait SingleInstance: Send + Sync {
    fn try_acquire_primary(&self) -> Result<bool, String>;
    fn forward_activation(&self, activation: &NotificationActivation) -> Result<(), String>;
    fn take_forwarded_activations(&self) -> Vec<String>;
}

/// Windows implementation using an exclusively shared lock file (the OS drops
/// the handle on crash) plus an append-only activation inbox polled by the
/// primary instance.
pub struct WindowsSingleInstance {
    lock_path: PathBuf,
    inbox_path: PathBuf,
    lock_file: Mutex<Option<File>>,
    primary: AtomicBool,
}

impl WindowsSingleInstance {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            lock_path: data_dir.join("instance.lock"),
            inbox_path: data_dir.join("activation.queue"),
            lock_file: Mutex::new(None),
            primary: AtomicBool::new(false),
        }
    }

    fn ensure_parent(path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        Ok(())
    }
}

fn is_sharing_violation(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(32) || error.kind() == std::io::ErrorKind::PermissionDenied
}

impl SingleInstance for WindowsSingleInstance {
    fn try_acquire_primary(&self) -> Result<bool, String> {
        if self.primary.load(Ordering::SeqCst) {
            return Ok(true);
        }
        Self::ensure_parent(&self.lock_path)?;
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(&self.lock_path)
        {
            Ok(file) => {
                let mut guard = self
                    .lock_file
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if guard.is_none() {
                    *guard = Some(file);
                    self.primary.store(true, Ordering::SeqCst);
                }
                Ok(true)
            }
            Err(error) if is_sharing_violation(&error) => {
                self.primary.store(false, Ordering::SeqCst);
                Ok(false)
            }
            Err(error) => Err(format!("cannot acquire single-instance lock: {error}")),
        }
    }

    fn forward_activation(&self, activation: &NotificationActivation) -> Result<(), String> {
        Self::ensure_parent(&self.inbox_path)?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.inbox_path)
            .map_err(|error| error.to_string())?;
        writeln!(file, "{}", activation.to_argument()).map_err(|error| error.to_string())?;
        file.flush().map_err(|error| error.to_string())
    }

    fn take_forwarded_activations(&self) -> Vec<String> {
        let text = match fs::read_to_string(&self.inbox_path) {
            Ok(text) => text,
            Err(_) => return Vec::new(),
        };
        let activations: Vec<String> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();
        if !activations.is_empty() {
            let _ = fs::write(&self.inbox_path, b"");
        }
        activations
    }
}
