//! Per-run log files, quota/truncation and log-only retention cleanup
//! (doc/01 §6.7, doc/02 §9.3, §13.2, doc/03 §9).
//!
//! Logs live strictly under `logs/` (`tasks/<execution-id>/<run-id>/run.log`,
//! `services/<session-id>/run.log`, `plugins/<registration-id>/<run-id>/run.log`).
//! Each run has a single append-only log file with a hard byte quota: when the
//! quota is reached a truncation marker is written inside the quota and further
//! lines are no longer persisted. Write failures mark the writer `degraded`
//! without surfacing errors to the process supervisor. Cleanup only deletes
//! `.log` files beneath the logs root and never follows reparse points, so it
//! cannot touch artifacts or script directories.

use crate::protocol::framer::Stream;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use uuid::Uuid;

/// Default per-run log quota: 256 MiB (doc/02 §13.2).
pub const DEFAULT_RUN_LOG_MAX_BYTES: u64 = 256 * 1024 * 1024;
/// Default log retention in days (doc/02 §13.2).
/// Default total size of retained logs: 1 GiB (doc/02 §13.2).
/// File name of the per-run log inside its run log directory.
pub const LOG_FILE_NAME: &str = "run.log";
/// Marker appended when the per-run quota is exhausted. The newline keeps the
/// log line-oriented; the marker bytes are reserved inside the quota.
pub const LOG_TRUNCATION_MARKER: &str = "[log truncated: quota reached]\n";
/// Default log retention in days (doc/02 ยง13.2).
#[allow(dead_code)] // 保留：日志留存天数默认值，P2-1 保留期 GC 接线时使用
pub const DEFAULT_LOG_RETENTION_DAYS: u32 = 30;
/// Default total size of retained logs: 1 GiB (doc/02 ยง13.2).
#[allow(dead_code)] // 保留：日志总量上限默认值，P2-1 保留期 GC 接线时使用
pub const DEFAULT_LOG_TOTAL_MAX_BYTES: u64 = 1024 * 1024 * 1024;
#[allow(dead_code)] // 保留：日志清理重解析点防护常量，P2-1 GC 接线时使用
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// Which per-run log directory layout applies (doc/02 §13.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RunLogScope {
    Task { execution_id: Uuid, run_id: Uuid },
    Service { session_id: Uuid },
    #[allow(dead_code)] // 保留：插件运行日志作用域枚举预留，插件日志落盘接线时使用
    Plugin { registration_id: Uuid, run_id: Uuid },
}

impl RunLogScope {
    /// Directory that holds this run's log file, strictly below `logs_root`.
    pub fn directory(&self, logs_root: &Path) -> PathBuf {
        match self {
            RunLogScope::Task {
                execution_id,
                run_id,
            } => logs_root
                .join("tasks")
                .join(execution_id.to_string())
                .join(run_id.to_string()),
            RunLogScope::Service { session_id } => {
                logs_root.join("services").join(session_id.to_string())
            }
            RunLogScope::Plugin {
                registration_id,
                run_id,
            } => logs_root
                .join("plugins")
                .join(registration_id.to_string())
                .join(run_id.to_string()),
        }
    }

    /// Full path of this run's log file.
    pub fn log_file(&self, logs_root: &Path) -> PathBuf {
        self.directory(logs_root).join(LOG_FILE_NAME)
    }
}

/// Hard byte quota for one run log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LogQuota {
    pub max_bytes: u64,
}

impl Default for LogQuota {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_RUN_LOG_MAX_BYTES,
        }
    }
}

/// Observable writer state (also used by `logging_degraded` reporting).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LogStatus {
    pub bytes_written: u64,
    pub max_bytes: u64,
    pub truncated: bool,
    pub degraded: bool,
}

/// Outcome of a single append attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendOutcome {
    /// The complete stream-tagged line was appended.
    Written,
    /// The quota is exhausted; only (part of) this line plus the truncation
    /// marker was written and later lines are dropped from disk.
    Truncated,
    /// Writing failed; the writer is degraded and later appends are dropped.
    Degraded,
}

/// Append-only per-run log file writer. Never panics on I/O errors.
pub struct LogWriter {
    #[allow(dead_code)] // 保留：日志路径字段供后续诊断/清理查询使用
    path: PathBuf,
    sink: Box<dyn Write + Send>,
    limit: u64,
    bytes_written: u64,
    truncated: bool,
    degraded: bool,
    last_error: Option<String>,
}

impl LogWriter {
    /// Create/truncate `path` (creating parent directories) with `quota`.
    pub fn open(path: impl Into<PathBuf>, quota: LogQuota) -> io::Result<Self> {
        let path = path.into();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)?;
        Ok(Self::new(path, Box::new(file), quota))
    }

    fn new(path: PathBuf, sink: Box<dyn Write + Send>, quota: LogQuota) -> Self {
        Self {
            path,
            sink,
            limit: quota.max_bytes,
            bytes_written: 0,
            truncated: false,
            degraded: false,
            last_error: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_sink_for_tests(
        #[allow(dead_code)] // 保留：日志路径字段供后续诊断/清理查询使用
        path: PathBuf,
        sink: Box<dyn Write + Send>,
        quota: LogQuota,
    ) -> Self {
        Self::new(path, sink, quota)
    }

    #[allow(dead_code)] // 保留：日志路径访问器供后续诊断/清理查询使用
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn status(&self) -> LogStatus {
        LogStatus {
            bytes_written: self.bytes_written,
            max_bytes: self.limit,
            truncated: self.truncated,
            degraded: self.degraded,
        }
    }

    #[allow(dead_code)] // 保留：降级状态访问器供后续健康诊断使用
    pub fn is_degraded(&self) -> bool {
        self.degraded
    }

    #[allow(dead_code)] // 保留：截断状态访问器供后续健康诊断使用
    pub fn is_truncated(&self) -> bool {
        self.truncated
    }

    #[allow(dead_code)] // 保留：错误访问器供后续健康诊断使用
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Append one framed line tagged with its stream. Never returns `Err`:
    /// write failures set the `degraded` state and return [`AppendOutcome::Degraded`].
    pub fn append_line(&mut self, stream: Stream, text: &str) -> AppendOutcome {
        if self.degraded {
            return AppendOutcome::Degraded;
        }
        if self.truncated {
            return AppendOutcome::Truncated;
        }
        let prefix: &[u8] = match stream {
            Stream::Stdout => b"[stdout] ",
            Stream::Stderr => b"[stderr] ",
        };
        let mut record = Vec::with_capacity(prefix.len() + text.len() + 1);
        record.extend_from_slice(prefix);
        record.extend_from_slice(text.as_bytes());
        record.push(b'\n');

        // Reserve room for the truncation marker inside the quota so the
        // marker is always persisted and the file never exceeds `limit`.
        let marker = LOG_TRUNCATION_MARKER.as_bytes();
        let content_budget = self.limit.saturating_sub(marker.len() as u64);
        let available = content_budget.saturating_sub(self.bytes_written);
        if record.len() as u64 <= available {
            if self.write_chunk(&record) {
                self.bytes_written += record.len() as u64;
                AppendOutcome::Written
            } else {
                AppendOutcome::Degraded
            }
        } else {
            if self.limit >= marker.len() as u64 {
                let mut keep = available.min(record.len() as u64) as usize;
                // Never cut a multibyte UTF-8 sequence in half.
                while keep > 0 && keep < record.len() && (record[keep] & 0xC0) == 0x80 {
                    keep -= 1;
                }
                let mut out = Vec::with_capacity(keep + marker.len());
                out.extend_from_slice(&record[..keep]);
                out.extend_from_slice(marker);
                if self.write_chunk(&out) {
                    self.bytes_written += out.len() as u64;
                }
            }
            self.truncated = true;
            if self.degraded {
                AppendOutcome::Degraded
            } else {
                AppendOutcome::Truncated
            }
        }
    }

    fn write_chunk(&mut self, bytes: &[u8]) -> bool {
        match self.sink.write_all(bytes).and_then(|_| self.sink.flush()) {
            Ok(()) => true,
            Err(error) => {
                self.degraded = true;
                self.last_error = Some(error.to_string());
                false
            }
        }
    }

    /// Flush the underlying file. A degraded writer reports an error but stays
    /// in the degraded state.
    pub fn flush(&mut self) -> io::Result<()> {
        if self.degraded {
            return Err(io::Error::other("log writer is degraded"));
        }
        if let Err(error) = self.sink.flush() {
            self.degraded = true;
            self.last_error = Some(error.to_string());
            return Err(error);
        }
        Ok(())
    }
}

/// Log retention policy (doc/02 §13.2 defaults).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // 保留：日志留存策略类型，P2-1 GC 接线时使用
pub struct LogRetentionPolicy {
    pub retention_days: u32,
    pub max_total_bytes: u64,
}

impl Default for LogRetentionPolicy {
    fn default() -> Self {
        Self {
            retention_days: DEFAULT_LOG_RETENTION_DAYS,
            max_total_bytes: DEFAULT_LOG_TOTAL_MAX_BYTES,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // 保留：日志清理原因枚举，P2-1 GC 接线时使用
pub enum LogRemovalReason {
    Expired,
    Capacity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)] // 保留：日志清理记录类型，P2-1 GC 接线时使用
pub struct RemovedLog {
    pub path: PathBuf,
    pub bytes: u64,
    pub reason: LogRemovalReason,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[allow(dead_code)] // 保留：日志清理报告类型，P2-1 GC 接线时使用
pub struct CleanupReport {
    pub removed: Vec<RemovedLog>,
    pub removed_bytes: u64,
    pub remaining_bytes: u64,
    pub remaining_files: usize,
}

#[allow(dead_code)] // 保留：日志文件扫描元信息，P2-1 GC 接线时使用
struct LogFileInfo {
    #[allow(dead_code)] // 保留：日志路径字段供后续诊断/清理查询使用
    path: PathBuf,
    len: u64,
    modified: SystemTime,
}

#[allow(dead_code)] // 保留：重解析点防护函数，P2-1 GC 接线时使用
fn is_reparse_point(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[allow(dead_code)] // 保留：日志扫描函数，P2-1 GC 接线时使用
fn collect_log_files(directory: &Path, out: &mut Vec<LogFileInfo>) -> io::Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        // Never follow symlinks/junctions: a reparse point inside logs/ could
        // otherwise redirect cleanup onto artifacts or script directories.
        let meta = fs::symlink_metadata(&path)?;
        if is_reparse_point(&meta) {
            continue;
        }
        let file_type = meta.file_type();
        if file_type.is_dir() {
            collect_log_files(&path, out)?;
        } else if file_type.is_file()
            && path
                .extension()
                .and_then(|ext| ext.to_str())
                .map(|ext| ext.eq_ignore_ascii_case("log"))
                .unwrap_or(false)
        {
            out.push(LogFileInfo {
                path,
                len: meta.len(),
                modified: meta.modified()?,
            });
        }
    }
    Ok(())
}

/// Delete expired `.log` files under `logs_root` (oldest first), then delete the
/// oldest remaining `.log` files until the total fits `max_total_bytes`.
/// Only regular, non-reparse `.log` files below a real `logs_root` directory are
/// considered; artifacts and script directories are never inspected or removed.
#[allow(dead_code)] // 保留：日志留存清理入口，P2-1 GC 接线时使用
pub fn cleanup_logs(
    logs_root: &Path,
    policy: &LogRetentionPolicy,
    now: SystemTime,
) -> io::Result<CleanupReport> {
    let root_meta = match fs::symlink_metadata(logs_root) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(CleanupReport::default());
        }
        Err(error) => return Err(error),
    };
    if is_reparse_point(&root_meta) || !root_meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "logs root must be a real directory (not a file or reparse point)",
        ));
    }

    let mut files = Vec::new();
    collect_log_files(logs_root, &mut files)?;

    let retention = Duration::from_secs(u64::from(policy.retention_days).saturating_mul(86_400));
    let mut report = CleanupReport::default();
    let mut kept = Vec::new();
    for file in files {
        let expired = now
            .duration_since(file.modified)
            .map(|age| age > retention)
            .unwrap_or(false);
        if expired {
            let bytes = file.len;
            fs::remove_file(&file.path)?;
            report.removed.push(RemovedLog {
                path: file.path,
                bytes,
                reason: LogRemovalReason::Expired,
            });
            report.removed_bytes += bytes;
        } else {
            kept.push(file);
        }
    }

    kept.sort_by(|a, b| {
        a.modified
            .cmp(&b.modified)
            .then_with(|| a.path.cmp(&b.path))
    });
    let mut total: u64 = kept.iter().map(|file| file.len).sum();
    for file in kept {
        if total > policy.max_total_bytes {
            let bytes = file.len;
            fs::remove_file(&file.path)?;
            total -= bytes;
            report.removed.push(RemovedLog {
                path: file.path,
                bytes,
                reason: LogRemovalReason::Capacity,
            });
            report.removed_bytes += bytes;
        } else {
            report.remaining_files += 1;
        }
    }
    report.remaining_bytes = total;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TestDir {
        #[allow(dead_code)] // 保留：日志路径字段供后续诊断/清理查询使用
        path: PathBuf,
    }

    impl TestDir {
        fn new(name: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir()
                .join("personal-manager-tests")
                .join(format!(
                    "log-{name}-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::SeqCst)
                ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self { path: dir }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn write_log(path: &Path, bytes: usize, age_days: u64, now: SystemTime) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![b'a'; bytes]).unwrap();
        let file = OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(now - Duration::from_secs(age_days * 86_400))
            .unwrap();
    }

    #[test]
    fn log_paths_follow_per_run_layout_under_logs_root() {
        let root = Path::new(r"C:\Data\logs");
        let task = RunLogScope::Task {
            execution_id: id(1),
            run_id: id(2),
        };
        assert_eq!(
            task.directory(root),
            root.join("tasks")
                .join(id(1).to_string())
                .join(id(2).to_string())
        );
        assert_eq!(
            task.log_file(root),
            root.join("tasks")
                .join(id(1).to_string())
                .join(id(2).to_string())
                .join("run.log")
        );
        let service = RunLogScope::Service { session_id: id(3) };
        assert_eq!(
            service.log_file(root),
            root.join("services")
                .join(id(3).to_string())
                .join("run.log")
        );
        let plugin = RunLogScope::Plugin {
            registration_id: id(4),
            run_id: id(5),
        };
        assert_eq!(
            plugin.log_file(root),
            root.join("plugins")
                .join(id(4).to_string())
                .join(id(5).to_string())
                .join("run.log")
        );
    }

    #[test]
    fn defaults_match_documented_limits() {
        assert_eq!(LogQuota::default().max_bytes, 256 * 1024 * 1024);
        let policy = LogRetentionPolicy::default();
        assert_eq!(policy.retention_days, 30);
        assert_eq!(policy.max_total_bytes, 1024 * 1024 * 1024);
    }

    #[test]
    fn append_writes_stream_tagged_utf8_lines_and_tracks_status() {
        let dir = TestDir::new("append");
        let path = dir.path().join("run.log");
        let mut writer = LogWriter::open(&path, LogQuota { max_bytes: 4096 }).unwrap();
        assert_eq!(
            writer.append_line(Stream::Stdout, "普通行"),
            AppendOutcome::Written
        );
        assert_eq!(
            writer.append_line(Stream::Stderr, "错误行"),
            AppendOutcome::Written
        );
        assert!(writer.flush().is_ok());
        let content = fs::read_to_string(&path).unwrap();
        assert_eq!(content, "[stdout] 普通行\n[stderr] 错误行\n");
        let status = writer.status();
        assert_eq!(status.bytes_written, content.len() as u64);
        assert_eq!(status.max_bytes, 4096);
        assert!(!status.truncated);
        assert!(!status.degraded);
        assert_eq!(writer.path(), path);
        assert!(!writer.is_degraded());
        assert!(!writer.is_truncated());
        assert!(writer.last_error().is_none());
    }

    #[test]
    fn exceeding_quota_writes_truncation_marker_within_limit_and_stops_landing() {
        let dir = TestDir::new("quota");
        let path = dir.path().join("run.log");
        let quota = 160u64;
        let marker_len = LOG_TRUNCATION_MARKER.len() as u64;
        let mut writer = LogWriter::open(&path, LogQuota { max_bytes: quota }).unwrap();
        assert_eq!(
            writer.append_line(Stream::Stdout, "first"),
            AppendOutcome::Written
        );
        let big = "中".repeat(80);
        assert_eq!(
            writer.append_line(Stream::Stdout, &big),
            AppendOutcome::Truncated
        );
        let status = writer.status();
        assert!(status.truncated);
        assert!(status.bytes_written <= quota);
        assert!(status.bytes_written >= marker_len);
        let content = fs::read_to_string(&path).unwrap();
        assert_eq!(content.len() as u64, status.bytes_written);
        assert!(content.starts_with("[stdout] first\n"));
        assert!(content.ends_with(LOG_TRUNCATION_MARKER));
        assert!(content.is_char_boundary(content.len()));
        assert_eq!(
            writer.append_line(Stream::Stderr, "after"),
            AppendOutcome::Truncated
        );
        assert_eq!(writer.status().bytes_written, status.bytes_written);
        let after = fs::read_to_string(&path).unwrap();
        assert_eq!(after, content);
        assert!(!after.contains("after"));
    }

    #[test]
    fn exact_content_budget_fit_then_next_line_writes_only_marker_within_quota() {
        let dir = TestDir::new("exact");
        let path = dir.path().join("run.log");
        let record = "[stdout] abc\n";
        let quota = record.len() as u64 + LOG_TRUNCATION_MARKER.len() as u64;
        let mut writer = LogWriter::open(&path, LogQuota { max_bytes: quota }).unwrap();
        assert_eq!(
            writer.append_line(Stream::Stdout, "abc"),
            AppendOutcome::Written
        );
        assert!(!writer.status().truncated);
        assert_eq!(
            writer.append_line(Stream::Stdout, "x"),
            AppendOutcome::Truncated
        );
        let content = fs::read_to_string(&path).unwrap();
        assert_eq!(content, format!("{record}{LOG_TRUNCATION_MARKER}"));
        assert_eq!(content.len() as u64, quota);
        assert_eq!(writer.status().bytes_written, quota);
    }

    struct FailAfter {
        allowed: usize,
        seen: usize,
    }

    impl Write for FailAfter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.seen >= self.allowed {
                return Err(io::Error::other("simulated disk write failure"));
            }
            let take = buf.len().min(self.allowed - self.seen);
            self.seen += take;
            Ok(take)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn simulated_write_failure_marks_logging_degraded_and_keeps_status_available() {
        let dir = TestDir::new("degraded");
        let mut writer = LogWriter::with_sink_for_tests(
            dir.path().join("run.log"),
            Box::new(FailAfter {
                allowed: 0,
                seen: 0,
            }),
            LogQuota::default(),
        );
        assert_eq!(
            writer.append_line(Stream::Stdout, "line"),
            AppendOutcome::Degraded
        );
        let status = writer.status();
        assert!(status.degraded);
        assert!(!status.truncated);
        assert_eq!(status.bytes_written, 0);
        assert_eq!(
            writer.append_line(Stream::Stderr, "more"),
            AppendOutcome::Degraded
        );
        assert!(writer.flush().is_err());
        assert!(writer.last_error().is_some());
    }

    #[test]
    fn open_fails_cleanly_when_parent_path_is_a_file_or_target_is_a_directory() {
        let dir = TestDir::new("open-fail");
        let blocker = dir.path().join("blocked");
        fs::write(&blocker, b"x").unwrap();
        assert!(LogWriter::open(blocker.join("run.log"), LogQuota::default()).is_err());
        assert!(LogWriter::open(dir.path(), LogQuota::default()).is_err());
        assert_eq!(fs::read(&blocker).unwrap(), b"x");
    }

    #[test]
    fn cleanup_removes_expired_logs_first_and_never_touches_artifacts_or_non_logs() {
        let dir = TestDir::new("cleanup-age");
        let logs = dir.path().join("logs");
        let artifacts = dir.path().join("artifacts");
        let scripts = dir.path().join("scripts");
        let now = SystemTime::now();
        let expired = logs.join("tasks").join("e1").join("r1").join("run.log");
        let fresh = logs.join("tasks").join("e1").join("r2").join("run.log");
        let non_log = logs
            .join("tasks")
            .join("e1")
            .join("r2")
            .join("artifact-index.json");
        let artifact = artifacts.join("output.bin");
        let script = scripts.join("script.js");
        write_log(&expired, 100, 31, now);
        write_log(&fresh, 100, 1, now);
        fs::write(&non_log, b"index").unwrap();
        let non_log_file = OpenOptions::new().write(true).open(&non_log).unwrap();
        non_log_file
            .set_modified(now - Duration::from_secs(60 * 86_400))
            .unwrap();
        drop(non_log_file);
        fs::create_dir_all(&artifacts).unwrap();
        fs::create_dir_all(&scripts).unwrap();
        fs::write(&artifact, b"precious artifact").unwrap();
        fs::write(&script, b"user script").unwrap();

        let report = cleanup_logs(
            &logs,
            &LogRetentionPolicy {
                retention_days: 30,
                max_total_bytes: 1000,
            },
            now,
        )
        .unwrap();
        assert!(!expired.exists());
        assert!(fresh.exists());
        assert!(non_log.exists());
        assert_eq!(fs::read(&artifact).unwrap(), b"precious artifact");
        assert_eq!(fs::read(&script).unwrap(), b"user script");
        assert_eq!(report.removed.len(), 1);
        assert_eq!(report.removed[0].path, expired);
        assert_eq!(report.removed[0].reason, LogRemovalReason::Expired);
        assert_eq!(report.removed[0].bytes, 100);
        assert_eq!(report.removed_bytes, 100);
        assert_eq!(report.remaining_bytes, 100);
        assert_eq!(report.remaining_files, 1);
    }

    #[test]
    fn cleanup_enforces_total_capacity_by_deleting_oldest_logs_first() {
        let dir = TestDir::new("cleanup-capacity");
        let logs = dir.path().join("logs");
        let now = SystemTime::now();
        let oldest = logs.join("tasks").join("e1").join("r1").join("run.log");
        let middle = logs.join("tasks").join("e1").join("r2").join("run.log");
        let newest = logs.join("services").join("s1").join("run.log");
        write_log(&oldest, 100, 25, now);
        write_log(&middle, 100, 10, now);
        write_log(&newest, 100, 1, now);
        let artifact = dir.path().join("artifacts").join("output.bin");
        fs::create_dir_all(artifact.parent().unwrap()).unwrap();
        fs::write(&artifact, b"artifact").unwrap();

        let report = cleanup_logs(
            &logs,
            &LogRetentionPolicy {
                retention_days: 30,
                max_total_bytes: 250,
            },
            now,
        )
        .unwrap();
        assert!(!oldest.exists());
        assert!(middle.exists());
        assert!(newest.exists());
        assert_eq!(report.removed.len(), 1);
        assert_eq!(report.removed[0].path, oldest);
        assert_eq!(report.removed[0].reason, LogRemovalReason::Capacity);
        assert_eq!(report.remaining_bytes, 200);
        assert_eq!(report.remaining_files, 2);
        assert_eq!(fs::read(&artifact).unwrap(), b"artifact");

        // A zero capacity removes every remaining .log file but leaves artifacts alone.
        let report = cleanup_logs(
            &logs,
            &LogRetentionPolicy {
                retention_days: 30,
                max_total_bytes: 0,
            },
            now,
        )
        .unwrap();
        assert!(!middle.exists());
        assert!(!newest.exists());
        assert_eq!(report.removed.len(), 2);
        assert_eq!(report.remaining_bytes, 0);
        assert_eq!(report.remaining_files, 0);
        assert_eq!(fs::read(&artifact).unwrap(), b"artifact");
    }

    #[test]
    fn cleanup_of_missing_root_is_a_noop_and_file_root_is_rejected() {
        let dir = TestDir::new("cleanup-root");
        let missing = dir.path().join("logs");
        let report =
            cleanup_logs(&missing, &LogRetentionPolicy::default(), SystemTime::now()).unwrap();
        assert!(report.removed.is_empty());
        assert_eq!(report.remaining_bytes, 0);
        assert_eq!(report.remaining_files, 0);
        assert!(!missing.exists());

        let file_root = dir.path().join("logs-file");
        fs::write(&file_root, b"x").unwrap();
        assert!(cleanup_logs(&file_root, &LogRetentionPolicy::default(), SystemTime::now()).is_err());
        assert_eq!(fs::read(&file_root).unwrap(), b"x");
    }
}
