//! Subscription-driven live managed-log stream (`pm-log-append`).
//!
//! Design choice (phase 2.2 backend fallback): the task/service log write
//! path (`LogWriter` inside `task_service` / `service_supervisor`) stays
//! untouched. Instead the frontend opts a live session into tailing via the
//! `subscribe_log_append` IPC command; while a session has an active
//! subscriber, a dedicated thread tails the existing managed log through
//! [`HistoryService`] on a fixed 100 ms window and emits one coalesced
//! `pm-log-append` batch per window. Sessions without subscribers spawn no
//! thread and cause zero work on the log write hot path, and on-disk logging
//! (quota, truncation markers, retention) is unchanged.
//!
//! Event payload (`pm-log-append`):
//! `{ sessionId, registrationId, entries: LogEntryDto[] }` where each entry
//! is the exact `history_service::LogEntryDto` shape used by
//! `getRunLogPage` / `tailRunLog` / `getServiceLogPage` / `tailServiceLog`
//! (`seq`, `offset`, `stream`, `text`, `timestamp`, `lineTruncated`).

use crate::application::history_service::{
    HistoryService, LogEntryDto, LogPageQuery, LogTailQuery,
};
use crate::infrastructure::db::Database;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{Emitter, State};

/// Event name emitted for each coalesced log batch.
pub const LOG_APPEND_EVENT: &str = "pm-log-append";
/// Coalescing window between tail polls and emitted batches.
pub const LOG_APPEND_TICK: Duration = Duration::from_millis(100);
/// Maximum entries returned per tail page / emitted batch.
pub const LOG_APPEND_BATCH_LIMIT: u32 = 200;
const STOP_POLL_STEP: Duration = Duration::from_millis(25);

/// Which managed log namespace a live session refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogSessionKind {
    Run,
    Service,
}

impl LogSessionKind {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "run" => Ok(Self::Run),
            "service" => Ok(Self::Service),
            other => Err(format!(
                "unknown log session kind `{other}` (expected `run` or `service`)"
            )),
        }
    }
}

/// Payload of one `pm-log-append` event: a coalesced batch of appended
/// managed-log entries for one session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogAppendBatch {
    pub session_id: String,
    pub registration_id: String,
    pub entries: Vec<LogEntryDto>,
}

/// Event delivery seam (Tauri `AppHandle::emit` in production, collector in
/// tests).
pub type LogAppendEmitter = Arc<dyn Fn(LogAppendBatch) + Send + Sync>;

/// Managed state behind the log append subscription commands.
pub struct LogAppendState {
    db: Arc<Database>,
    data_dir: PathBuf,
    subscriptions: Mutex<HashMap<(LogSessionKind, String), Arc<AtomicBool>>>,
}

impl LogAppendState {
    pub fn new(db: Arc<Database>, data_dir: PathBuf) -> Self {
        Self {
            db,
            data_dir,
            subscriptions: Mutex::new(HashMap::new()),
        }
    }

    /// Resolve the registration UUID owning a live run/session from its id.
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn resolve_registration_id(
        &self,
        kind: LogSessionKind,
        session_id: &str,
    ) -> Result<String, String> {
        resolve_registration_id(&self.db, kind, session_id)
    }

    /// Number of sessions currently subscribed (diagnostics/tests).
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn active_subscription_count(&self) -> usize {
        self.subscriptions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    /// Start (or restart) tailing a session log. With `after_offset = None`
    /// tailing starts at the current end of the log; pass the byte cursor
    /// already loaded by the panel to avoid gaps between the initial page
    /// and the subscription.
    pub fn subscribe_with_emitter(
        &self,
        kind: LogSessionKind,
        session_id: &str,
        after_offset: Option<u64>,
        emit: LogAppendEmitter,
    ) -> Result<(), String> {
        let registration_id = resolve_registration_id(&self.db, kind, session_id)?;
        let db = Arc::clone(&self.db);
        let data_dir = self.data_dir.clone();
        let session = session_id.to_string();
        let history = HistoryService::new(db, data_dir);
        let initial_cursor = match after_offset {
            Some(offset) => offset,
            None => current_log_end(&history, kind, &session)?,
        };

        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread_session = session.clone();
        let thread_registration = registration_id.clone();
        let mut subscriptions = self
            .subscriptions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(previous) = subscriptions.insert((kind, session.clone()), Arc::clone(&stop)) {
            previous.store(true, Ordering::SeqCst);
        }
        let spawn = std::thread::Builder::new()
            .name(format!("pm-log-stream-{}", short_session_name(&session)))
            .spawn(move || {
                run_log_tail(
                    history,
                    kind,
                    thread_session,
                    thread_registration,
                    initial_cursor,
                    thread_stop,
                    emit,
                );
            });
        if let Err(error) = spawn {
            subscriptions.remove(&(kind, session));
            return Err(format!("cannot start log stream thread: {error}"));
        }
        Ok(())
    }

    /// Stop tailing a session. Returns `true` when a subscription existed.
    pub fn unsubscribe(&self, kind: LogSessionKind, session_id: &str) -> bool {
        let removed = self
            .subscriptions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&(kind, session_id.to_string()));
        match removed {
            Some(stop) => {
                stop.store(true, Ordering::SeqCst);
                true
            }
            None => false,
        }
    }

    /// Stop every active subscription (shutdown/tests).
    #[allow(dead_code)] // 保留：当前未接线但属于既有 API/协议/平台预留项；本次仅清除 blanket allow，后续按需接线或删除
    pub fn unsubscribe_all(&self) -> usize {
        let mut subscriptions = self
            .subscriptions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let count = subscriptions.len();
        for stop in subscriptions.drain().map(|(_, stop)| stop) {
            stop.store(true, Ordering::SeqCst);
        }
        count
    }
}

fn short_session_name(session: &str) -> &str {
    session.get(..8).unwrap_or(session)
}

fn resolve_registration_id(
    db: &Database,
    kind: LogSessionKind,
    session_id: &str,
) -> Result<String, String> {
    let sql = match kind {
        LogSessionKind::Run => {
            "SELECT d.registration_id AS registration_id
             FROM attempts a
             JOIN executions e ON e.id = a.execution_id
             JOIN task_definitions d ON d.id = e.task_id
             WHERE a.id = ?1"
        }
        LogSessionKind::Service => {
            "SELECT d.registration_id AS registration_id
             FROM service_sessions s
             JOIN service_definitions d ON d.id = s.service_id
             WHERE s.id = ?1"
        }
    };
    let rows = db
        .read_json(sql, &[&session_id])
        .map_err(|error| error.to_string())?;
    rows.first()
        .and_then(|row| row.get("registration_id"))
        .and_then(|value| value.as_str())
        .map(str::to_owned)
        .ok_or_else(|| format!("log session `{session_id}` was not found"))
}

/// Current end-of-log byte offset (`0` when no log file exists yet).
fn current_log_end(
    history: &HistoryService,
    kind: LogSessionKind,
    session_id: &str,
) -> Result<u64, String> {
    let query = LogPageQuery {
        limit: Some(1),
        ..LogPageQuery::default()
    };
    let page = match kind {
        LogSessionKind::Run => history.run_log_page(session_id, &query),
        LogSessionKind::Service => history.service_log_page(session_id, &query),
    }
    .map_err(|error| error.to_string())?;
    Ok(page.total_bytes)
}

/// One bounded forward scan of the managed log; entries match the existing
/// log page DTO shape exactly because the same `HistoryService` reader is
/// used.
pub fn tail_log_once(
    history: &HistoryService,
    kind: LogSessionKind,
    session_id: &str,
    after_offset: u64,
) -> Result<(Vec<LogEntryDto>, u64), String> {
    let query = LogTailQuery {
        after_offset: Some(after_offset),
        limit: Some(LOG_APPEND_BATCH_LIMIT),
        stream: None,
    };
    let page = match kind {
        LogSessionKind::Run => history.tail_run_log(session_id, &query),
        LogSessionKind::Service => history.tail_service_log(session_id, &query),
    }
    .map_err(|error| error.to_string())?;
    Ok((page.entries, page.byte_cursor))
}

fn wait_for_tick(stop: &AtomicBool) {
    let mut remaining = LOG_APPEND_TICK;
    while !remaining.is_zero() {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        let step = remaining.min(STOP_POLL_STEP);
        std::thread::sleep(step);
        remaining = remaining.saturating_sub(step);
    }
}

fn run_log_tail(
    history: HistoryService,
    kind: LogSessionKind,
    session_id: String,
    registration_id: String,
    initial_cursor: u64,
    stop: Arc<AtomicBool>,
    emit: LogAppendEmitter,
) {
    let mut cursor = initial_cursor;
    while !stop.load(Ordering::SeqCst) {
        wait_for_tick(&stop);
        if stop.load(Ordering::SeqCst) {
            break;
        }
        match tail_log_once(&history, kind, &session_id, cursor) {
            Ok((entries, byte_cursor)) => {
                cursor = byte_cursor;
                if entries.is_empty() {
                    continue;
                }
                emit(LogAppendBatch {
                    session_id: session_id.clone(),
                    registration_id: registration_id.clone(),
                    entries,
                });
            }
            // The session/log disappeared or is no longer readable: stop this
            // subscription rather than spinning on errors.
            Err(_) => break,
        }
    }
}

/// Subscribe the current webview to live `pm-log-append` batches for one
/// managed log session. `afterOffset` may be the byte cursor already loaded
/// by the panel; when omitted tailing starts at the current end of the log.
#[tauri::command]
#[specta::specta]
pub fn subscribe_log_append(
    app: tauri::AppHandle,
    state: State<'_, LogAppendState>,
    kind: String,
    session_id: String,
    after_offset: Option<u64>,
) -> Result<(), String> {
    let kind = LogSessionKind::parse(&kind)?;
    let emit: LogAppendEmitter = Arc::new(move |batch| {
        let _ = app.emit(LOG_APPEND_EVENT, &batch);
    });
    state.subscribe_with_emitter(kind, &session_id, after_offset, emit)
}

/// Stop live `pm-log-append` batches for a managed log session.
#[tauri::command]
#[specta::specta]
pub fn unsubscribe_log_append(
    state: State<'_, LogAppendState>,
    kind: String,
    session_id: String,
) -> Result<bool, String> {
    let kind = LogSessionKind::parse(&kind)?;
    Ok(state.unsubscribe(kind, &session_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::fs;
    use std::sync::mpsc;
    use std::time::Instant;
    use uuid::Uuid;

    const TS: &str = "2026-01-01T00:00:00.000Z";

    struct Fixture {
        root: PathBuf,
        db: Arc<Database>,
        state: LogAppendState,
        session_id: String,
        registration_id: String,
        log_file: PathBuf,
    }

    impl Fixture {
        fn service(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!("pm-log-stream-{label}-{}", Uuid::new_v4()));
            fs::create_dir_all(&root).unwrap();
            let db = Arc::new(Database::open_in_memory().unwrap());
            let registration_id = Uuid::new_v4().to_string();
            let session_id = Uuid::new_v4().to_string();
            let log_dir = root.join("logs").join("services").join(&session_id);
            fs::create_dir_all(&log_dir).unwrap();
            let log_file = log_dir.join("run.log");
            fs::write(&log_file, "").unwrap();
            let log_path = log_file.to_string_lossy().into_owned();
            db.with_write_txn(|tx| {
                tx.execute(
                    "INSERT INTO registered_scripts
                         (id, path, manifest_id, name, kind, created_at, updated_at)
                     VALUES (?1, 'C:\\pkg', 'demo.service', 'Demo', 'service', ?2, ?2)",
                    rusqlite::params![registration_id, TS],
                )
                .unwrap();
                tx.execute(
                    "INSERT INTO service_definitions
                         (id, registration_id, display_name, created_at, updated_at)
                     VALUES ('svc-1', ?1, 'Demo', ?2, ?2)",
                    rusqlite::params![registration_id, TS],
                )
                .unwrap();
                tx.execute(
                    "INSERT INTO service_sessions
                         (id, service_id, trigger_type, state, log_path, created_at, updated_at)
                     VALUES (?1, 'svc-1', 'manual', 'ready', ?2, ?3, ?3)",
                    rusqlite::params![session_id, log_path, TS],
                )
                .unwrap();
                Ok::<_, crate::infrastructure::db::DbError>(())
            })
            .unwrap();
            let state = LogAppendState::new(Arc::clone(&db), root.clone());
            Self {
                root,
                db,
                state,
                session_id,
                registration_id,
                log_file,
            }
        }

        fn append(&self, line: &str) {
            use std::io::Write;
            let mut file = fs::OpenOptions::new()
                .append(true)
                .open(&self.log_file)
                .unwrap();
            file.write_all(line.as_bytes()).unwrap();
            file.flush().unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn wait_for_batches(
        rx: &mpsc::Receiver<LogAppendBatch>,
        expected: usize,
        timeout: Duration,
    ) -> Vec<LogAppendBatch> {
        let deadline = Instant::now() + timeout;
        let mut batches = Vec::new();
        while batches.len() < expected {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match rx.recv_timeout(remaining) {
                Ok(batch) => batches.push(batch),
                Err(_) => break,
            }
        }
        batches
    }

    #[test]
    fn subscribe_emits_coalesced_batches_with_existing_log_entry_shape() {
        let fixture = Fixture::service("batch");
        let (tx, rx) = mpsc::channel();
        let sender = Mutex::new(tx);
        let emitter: LogAppendEmitter = Arc::new(move |batch| {
            if let Ok(sender) = sender.lock() {
                let _ = sender.send(batch);
            }
        });
        assert_eq!(fixture.state.active_subscription_count(), 0);

        fixture
            .state
            .subscribe_with_emitter(
                LogSessionKind::Service,
                &fixture.session_id,
                Some(0),
                emitter,
            )
            .unwrap();
        assert_eq!(fixture.state.active_subscription_count(), 1);

        // Two lines written together are delivered as one batch (100 ms window).
        fixture.append("[stdout] first\n[stderr] second\n");
        let batches = wait_for_batches(&rx, 1, Duration::from_secs(3));
        assert_eq!(batches.len(), 1, "expected one coalesced batch");
        let batch = &batches[0];
        assert_eq!(batch.session_id, fixture.session_id);
        assert_eq!(batch.registration_id, fixture.registration_id);
        assert_eq!(batch.entries.len(), 2);
        assert_eq!(batch.entries[0].seq, 0);
        assert_eq!(batch.entries[0].offset, 0);
        assert_eq!(batch.entries[0].text, "first");
        assert_eq!(batch.entries[0].timestamp, None);
        assert!(!batch.entries[0].line_truncated);
        assert_eq!(batch.entries[1].text, "second");

        // Wire shape stays identical to the existing LogEntryDto / client types.
        let payload: Value = serde_json::to_value(batch).unwrap();
        assert_eq!(payload["sessionId"], json!(fixture.session_id));
        assert_eq!(payload["registrationId"], json!(fixture.registration_id));
        let entries = payload["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0]["seq"], json!(0));
        assert_eq!(entries[0]["offset"], json!(0));
        assert_eq!(entries[0]["stream"], json!("stdout"));
        assert_eq!(entries[0]["text"], json!("first"));
        assert!(entries[0]["timestamp"].is_null());
        assert_eq!(entries[0]["lineTruncated"], json!(false));
        assert_eq!(entries[1]["stream"], json!("stderr"));
        assert_eq!(entries[1]["text"], json!("second"));

        // Only newly appended lines are sent in the next batch.
        fixture.append("[stdout] third\n");
        let more = wait_for_batches(&rx, 1, Duration::from_secs(3));
        assert_eq!(more.len(), 1);
        assert_eq!(more[0].entries.len(), 1);
        assert_eq!(more[0].entries[0].text, "third");

        // Unsubscribing stops delivery completely.
        assert!(fixture
            .state
            .unsubscribe(LogSessionKind::Service, &fixture.session_id));
        assert!(!fixture
            .state
            .unsubscribe(LogSessionKind::Service, &fixture.session_id));
        std::thread::sleep(Duration::from_millis(150));
        fixture.append("[stdout] after-unsubscribe\n");
        std::thread::sleep(Duration::from_millis(300));
        assert!(rx.try_recv().is_err(), "no events after unsubscribe");
        assert_eq!(fixture.state.active_subscription_count(), 0);
        let _ = fixture.db.current_revision();
    }

    #[test]
    fn subscription_starts_at_current_end_when_no_cursor_is_given() {
        let fixture = Fixture::service("eof");
        fixture.append("[stdout] history line\n");
        let (tx, rx) = mpsc::channel();
        let emitter: LogAppendEmitter = Arc::new(move |batch| {
            let _ = tx.send(batch);
        });
        fixture
            .state
            .subscribe_with_emitter(
                LogSessionKind::Service,
                &fixture.session_id,
                None,
                emitter,
            )
            .unwrap();
        fixture.append("[stdout] live line\n");
        let batches = wait_for_batches(&rx, 1, Duration::from_secs(3));
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].entries.len(), 1);
        assert_eq!(batches[0].entries[0].text, "live line");
        // The historical line alone must not trigger an event.
        std::thread::sleep(Duration::from_millis(250));
        assert!(rx.try_recv().is_err());
        fixture.state.unsubscribe_all();
    }

    #[test]
    fn tail_log_once_returns_only_new_entries_and_advances_cursor() {
        let fixture = Fixture::service("tail-once");
        fixture.append("[stdout] a\n[stderr] b\n");
        let history = HistoryService::new(Arc::clone(&fixture.db), fixture.root.clone());
        let (entries, cursor) =
            tail_log_once(&history, LogSessionKind::Service, &fixture.session_id, 0).unwrap();
        assert_eq!(entries.len(), 2);
        assert!(cursor > 0);
        let (empty, same_cursor) =
            tail_log_once(&history, LogSessionKind::Service, &fixture.session_id, cursor).unwrap();
        assert!(empty.is_empty());
        assert_eq!(same_cursor, cursor);
        let remainder = fixture.state.resolve_registration_id(
            LogSessionKind::Service,
            &fixture.session_id,
        );
        assert_eq!(remainder.unwrap(), fixture.registration_id);
    }
}
