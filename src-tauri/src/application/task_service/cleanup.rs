//! Run-context and run-directory scrub/cleanup helpers for task attempts.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
/// Failure of a run-context scrub/delete step. Messages never contain
/// context contents or secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextCleanupError {
    pub operation: &'static str,
    pub path: PathBuf,
    pub message: String,
}

impl fmt::Display for ContextCleanupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} `{}` failed: {}",
            self.operation,
            self.path.display(),
            self.message
        )
    }
}

impl std::error::Error for ContextCleanupError {}

pub(super) fn cleanup_error(
    operation: &'static str,
    path: &Path,
    error: impl fmt::Display,
) -> ContextCleanupError {
    ContextCleanupError {
        operation,
        path: path.to_path_buf(),
        message: error.to_string(),
    }
}

fn metadata_is_link(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        (metadata.file_attributes() & 0x400) != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn remove_file_if_exists(path: &Path, operation: &'static str) -> Result<(), ContextCleanupError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(cleanup_error(operation, path, error)),
    }
}

/// Overwrite exactly `length` bytes from the start with zeros and flush them
/// to disk. Error messages contain only the operation, path and OS error.
fn overwrite_file_with_zeros(
    file: &mut File,
    length: u64,
    path: &Path,
) -> Result<(), ContextCleanupError> {
    file.seek(SeekFrom::Start(0))
        .map_err(|error| cleanup_error("seek context.json", path, error))?;
    let zeros = [0u8; 8192];
    let mut remaining = length;
    while remaining > 0 {
        let chunk = usize::try_from(remaining.min(zeros.len() as u64)).unwrap_or(zeros.len());
        file.write_all(&zeros[..chunk])
            .map_err(|error| cleanup_error("overwrite context.json", path, error))?;
        remaining -= chunk as u64;
    }
    file.flush()
        .map_err(|error| cleanup_error("flush context.json", path, error))?;
    file.sync_all()
        .map_err(|error| cleanup_error("sync context.json", path, error))?;
    Ok(())
}

/// `context.json` created for one run, with its original handle retained so
/// cleanup overwrites the exact file this run wrote even if the path was
/// replaced by a link to another file.
#[derive(Debug)]
pub struct RunContextFile {
    path: PathBuf,
    original_len: u64,
    file: Mutex<Option<File>>,
}

impl RunContextFile {
    pub(crate) fn create(path: &Path, contents: &[u8]) -> Result<Arc<Self>, ContextCleanupError> {
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|error| cleanup_error("create context.json", path, error))?;
        let original_len = contents.len() as u64;
        let write_result = file
            .write_all(contents)
            .and_then(|()| file.flush())
            .and_then(|()| file.sync_all());
        if let Err(error) = write_result {
            let mut rollback_failures = Vec::new();
            if let Err(cleanup) = overwrite_file_with_zeros(&mut file, original_len, path) {
                rollback_failures.push(format!("overwrite failed: {cleanup}"));
            }
            drop(file);
            if let Err(cleanup) =
                remove_file_if_exists(path, "delete context.json after write failure")
            {
                rollback_failures.push(format!("delete failed: {cleanup}"));
            }
            let suffix = if rollback_failures.is_empty() {
                String::new()
            } else {
                format!("; rollback: {}", rollback_failures.join("; "))
            };
            return Err(cleanup_error(
                "write context.json",
                path,
                format!("{error}{suffix}"),
            ));
        }
        Ok(Arc::new(Self {
            path: path.to_path_buf(),
            original_len,
            file: Mutex::new(Some(file)),
        }))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn original_len(&self) -> u64 {
        self.original_len
    }

    /// Unconditionally overwrite the original bytes at their original length,
    /// sync, close the handle, then remove the path. Idempotent: a second call
    /// after the handle was consumed only retries removing the path entry and
    /// never opens a possibly replaced path for overwriting.
    pub fn scrub_and_remove(&self) -> Result<(), ContextCleanupError> {
        let mut first_error: Option<ContextCleanupError> = None;
        let record = |result: Result<(), ContextCleanupError>,
                      first: &mut Option<ContextCleanupError>| {
            if let Err(error) = result {
                if first.is_none() {
                    *first = Some(error);
                }
            }
        };

        let handle = self
            .file
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(mut file) = handle {
            record(
                overwrite_file_with_zeros(&mut file, self.original_len, &self.path),
                &mut first_error,
            );
            // Close our handle before deleting so the delete-pending state can
            // complete while the path still refers to the original file.
            drop(file);
        }
        record(
            remove_file_if_exists(&self.path, "delete context.json"),
            &mut first_error,
        );
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

/// Path-only fallback for orphan contexts found during shutdown/recovery.
/// A path replaced by a symlink/reparse point is never opened or overwritten:
/// only the link entry itself is removed.
fn scrub_context_path(context_path: &Path) -> Result<(), ContextCleanupError> {
    let metadata = match fs::symlink_metadata(context_path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(cleanup_error("inspect context.json", context_path, error)),
    };
    if metadata_is_link(&metadata) {
        return remove_file_if_exists(context_path, "delete context.json link");
    }
    let length = metadata.len();
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(context_path)
        .map_err(|error| cleanup_error("open context.json", context_path, error))?;
    let overwrite = overwrite_file_with_zeros(&mut file, length, context_path);
    drop(file);
    match overwrite {
        Ok(()) => remove_file_if_exists(context_path, "delete context.json"),
        Err(overwrite_error) => match remove_file_if_exists(context_path, "delete context.json") {
            Ok(()) => Err(overwrite_error),
            Err(delete_error) => Err(cleanup_error(
                "cleanup context.json",
                context_path,
                format!("{overwrite_error}; delete also failed: {delete_error}"),
            )),
        },
    }
}

/// Scrub and delete `context.json` found at a known path (shutdown/orphan
/// recovery). Prefer [`RunContextFile::scrub_and_remove`] when the original
/// handle from this run is still available.
pub fn scrub_and_remove_context_path(context_path: &Path) -> Result<(), ContextCleanupError> {
    scrub_context_path(context_path)
}

/// Cleanup for one attempt's run directory: scrub the context through its
/// retained handle, remove the cancel marker and the now-empty directory.
pub(super) fn cleanup_attempt_run(
    context: &RunContextFile,
    run_dir: &Path,
) -> Result<(), ContextCleanupError> {
    let mut first_error: Option<ContextCleanupError> = None;
    let record = |result: Result<(), ContextCleanupError>,
                  first: &mut Option<ContextCleanupError>| {
        if let Err(error) = result {
            if first.is_none() {
                *first = Some(error);
            }
        }
    };
    record(context.scrub_and_remove(), &mut first_error);
    record(
        remove_file_if_exists(&run_dir.join("cancel.requested"), "delete cancel marker"),
        &mut first_error,
    );
    match fs::remove_dir(run_dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => record(
            Err(cleanup_error("remove run directory", run_dir, error)),
            &mut first_error,
        ),
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

/// Reusable cleanup entry point for shutdown/orphan recovery (Task 3.2):
/// overwrite `context.json` with zeros at its length, sync, delete it and
/// remove the run directory. Failures are returned, never silently ignored,
/// and never contain context contents.
pub fn scrub_and_remove_run_directory(run_dir: &Path) -> Result<(), ContextCleanupError> {
    let mut first_error: Option<ContextCleanupError> = None;
    let record = |result: Result<(), ContextCleanupError>,
                  first: &mut Option<ContextCleanupError>| {
        if let Err(error) = result {
            if first.is_none() {
                *first = Some(error);
            }
        }
    };
    record(
        scrub_context_path(&run_dir.join("context.json")),
        &mut first_error,
    );
    record(
        remove_file_if_exists(&run_dir.join("cancel.requested"), "delete cancel marker"),
        &mut first_error,
    );
    match fs::remove_dir(run_dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => record(
            Err(cleanup_error("remove run directory", run_dir, error)),
            &mut first_error,
        ),
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}
