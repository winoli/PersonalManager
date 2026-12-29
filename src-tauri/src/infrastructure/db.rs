//! SQLite storage foundation (doc/02 §13.1).
//!
//! - Forward-only SQL migrations: the default open path applies the
//!   compile-time [`EMBEDDED_MIGRATIONS`] manifest (`include_str!` of
//!   `src-tauri/migrations/*.sql`, filename order); explicit-directory
//!   entries ([`migrate`]) remain for dev and tests. Applied versions are
//!   recorded in `schema_migrations` (one transaction per file).
//! - A single connection guarded by a [`Mutex`] — acceptable for a
//!   single-process desktop app.
//! - Write transactions go through [`Database::with_write_txn`] — the
//!   only public write API — which bumps the read-model revision exactly
//!   once after the caller's closure succeeds, so a state change, its
//!   Activity projection and the revision commit in the same transaction
//!   (doc/02 §13.1 关键约束: 每次写事务递增全局 read-model revision).
//! - Reads go through [`Database::read_json`] — a restricted, read-only
//!   entry point that hands out JSON rows instead of the connection, never
//!   starts a write transaction and therefore never bumps the revision
//!   (plan 0.6).
//!
//! The database stores log paths and summaries only — never log or
//! artifact file contents.
#![allow(dead_code)]

use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::{Connection, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// Busy timeout applied to every connection, in milliseconds.
pub const BUSY_TIMEOUT_MS: i64 = 5_000;

/// Errors surfaced by the storage layer.
#[derive(Debug)]
pub enum DbError {
    Sqlite(rusqlite::Error),
    Io(std::io::Error),
    /// A migration failed; that file's transaction was rolled back.
    Migration { version: String, message: String },
    PoisonedLock,
    Msg(String),
}

impl std::fmt::Display for DbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DbError::Sqlite(e) => write!(f, "sqlite error: {e}"),
            DbError::Io(e) => write!(f, "io error: {e}"),
            DbError::Migration { version, message } => {
                write!(f, "migration {version} failed: {message}")
            }
            DbError::PoisonedLock => write!(f, "database lock poisoned"),
            DbError::Msg(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for DbError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            DbError::Sqlite(e) => Some(e),
            DbError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for DbError {
    fn from(e: rusqlite::Error) -> Self {
        DbError::Sqlite(e)
    }
}

impl From<std::io::Error> for DbError {
    fn from(e: std::io::Error) -> Self {
        DbError::Io(e)
    }
}

/// One row produced by [`Database::read_json`]: column name → JSON value.
/// Rows are plain owned JSON — no [`Connection`], no statement handles and
/// therefore no way to smuggle a write through a read.
pub type ReadRow = serde_json::Map<String, serde_json::Value>;

/// Read-model scope carried by an invalidation event. The schema currently
/// keeps a single global revision row, so every commit invalidates `global`;
/// the list is kept so finer-grained scopes can be added without changing the
/// event contract.
pub const INVALIDATION_SCOPE_GLOBAL: &str = "global";

/// Default coalescing window for post-commit invalidations (50–100 ms).
pub const INVALIDATION_THROTTLE_WINDOW: Duration = Duration::from_millis(80);

/// Payload delivered to the invalidation sink: the latest committed global
/// revision plus the read-model scopes it may have invalidated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InvalidationEvent {
    pub revision: i64,
    pub scopes: Vec<String>,
}

/// Receives coalesced invalidation payloads after transactions commit.
pub type InvalidationSink = Arc<dyn Fn(InvalidationEvent) + Send + Sync>;

/// Scopes invalidated by a commit today (kept as a list for future splits).
pub fn invalidation_scopes() -> Vec<String> {
    vec![INVALIDATION_SCOPE_GLOBAL.to_string()]
}

struct InvalidationState {
    pending: Mutex<Option<i64>>,
    cond: Condvar,
    stop: AtomicBool,
    window: Duration,
    sink: InvalidationSink,
}

impl InvalidationState {
    fn notify(&self, revision: i64) {
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *pending = Some(pending.map_or(revision, |current| current.max(revision)));
        self.cond.notify_one();
    }

    /// Drain loop: waits for the first pending revision, then collects every
    /// commit landing within one coalescing window and emits the latest
    /// revision exactly once.
    fn run(self: Arc<Self>) {
        loop {
            let mut pending = self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            while pending.is_none() && !self.stop.load(Ordering::SeqCst) {
                pending = self
                    .cond
                    .wait(pending)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            if pending.is_none() && self.stop.load(Ordering::SeqCst) {
                break;
            }
            let deadline = Instant::now() + self.window;
            loop {
                if self.stop.load(Ordering::SeqCst) {
                    break;
                }
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (guard, _) = self
                    .cond
                    .wait_timeout(pending, deadline - now)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                pending = guard;
            }
            let revision = match pending.take() {
                Some(revision) => revision,
                None => continue,
            };
            drop(pending);
            if self.stop.load(Ordering::SeqCst) {
                break;
            }
            (self.sink)(InvalidationEvent {
                revision,
                scopes: invalidation_scopes(),
            });
        }
    }
}

struct InvalidationPipeline {
    state: Arc<InvalidationState>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Drop for InvalidationPipeline {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::SeqCst);
        self.state.cond.notify_all();
        let handle = self
            .thread
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }
}

/// Application database handle: one SQLite connection behind a mutex.
pub struct Database {
    conn: Mutex<Connection>,
    /// Optional post-commit invalidation pipeline (installed once, e.g. by
    /// the Tauri setup hook). Empty by default: no thread, no per-commit work
    /// beyond a single atomic load.
    invalidation: OnceLock<InvalidationPipeline>,
}

impl Database {
    /// Open (creating parent directories as needed) a file database,
    /// apply PRAGMAs and run pending **embedded** migrations
    /// ([`EMBEDDED_MIGRATIONS`]). Never reads the filesystem for
    /// migrations: packaged installations do not ship
    /// `src-tauri/migrations/`, and `CARGO_MANIFEST_DIR` points at the
    /// build machine's source tree at runtime.
    pub fn open_file(path: &Path) -> Result<Self, DbError> {
        let conn = open_file_connection(path)?;
        migrate_embedded(&conn)?;
        Ok(Self::from_connection(conn))
    }

    /// [`Self::open_file`] with an explicit migrations **directory**
    /// (dev/tests — the directory must exist at runtime).
    pub fn open_file_with_migrations(path: &Path, migrations_dir: &Path) -> Result<Self, DbError> {
        let conn = open_file_connection(path)?;
        migrate(&conn, migrations_dir)?;
        Ok(Self::from_connection(conn))
    }

    /// In-memory database (tests): PRAGMAs + **embedded** migrations, no WAL.
    pub fn open_in_memory() -> Result<Self, DbError> {
        let conn = open_memory_connection()?;
        migrate_embedded(&conn)?;
        Ok(Self::from_connection(conn))
    }

    /// [`Self::open_in_memory`] with an explicit migrations directory.
    pub fn open_in_memory_with_migrations(migrations_dir: &Path) -> Result<Self, DbError> {
        let conn = open_memory_connection()?;
        migrate(&conn, migrations_dir)?;
        Ok(Self::from_connection(conn))
    }

    fn from_connection(conn: Connection) -> Self {
        Self {
            conn: Mutex::new(conn),
            invalidation: OnceLock::new(),
        }
    }

    /// Run `f` inside a single write transaction (`IMMEDIATE`), then bump
    /// the global read-model revision exactly once and commit both
    /// together. This is **the** public write API: every write
    /// transaction increments the revision (doc/02 §13.1 关键约束), so a
    /// state change, its Activity projection and the revision always land
    /// in the same transaction.
    ///
    /// - Do **not** call [`bump_revision`] inside `f` — the wrapper bumps
    ///   exactly once after your closure returns `Ok`; calling it yourself
    ///   would double-bump.
    /// - If `f` returns `Err`, the whole transaction rolls back and the
    ///   revision is untouched.
    /// - The closure must **not** re-enter [`Self::with_write_txn`] (or
    ///   [`Self::lock`]) on the same `Database`: the connection mutex is
    ///   not reentrant, so a nested call would deadlock. Nested work
    ///   happens on the `tx` handle you already hold.
    ///
    /// After the transaction commits and the connection mutex is released,
    /// the committed revision is handed to the optional invalidation
    /// pipeline (see [`Self::set_invalidation_sink`]). Rolled-back
    /// transactions never notify.
    pub fn with_write_txn<F, T>(&self, f: F) -> Result<T, DbError>
    where
        F: FnOnce(&Transaction<'_>) -> Result<T, DbError>,
    {
        let mut committed_revision: Option<i64> = None;
        let result = self.with_write_txn_inner(|tx| {
            let value = f(tx)?;
            let revision = bump_revision(tx)?;
            committed_revision = Some(revision);
            Ok(value)
        });
        match result {
            Ok(value) => {
                // `with_write_txn_inner` has returned, so the transaction is
                // committed and the connection lock is released before any
                // sink sees the event.
                if let Some(revision) = committed_revision {
                    self.notify_committed(revision);
                }
                Ok(value)
            }
            Err(error) => Err(error),
        }
    }

    /// Install the post-commit invalidation sink (throttled with
    /// [`INVALIDATION_THROTTLE_WINDOW`]). Returns `false` when a sink was
    /// already installed or the drain thread could not be started.
    pub fn set_invalidation_sink(&self, sink: InvalidationSink) -> bool {
        self.set_invalidation_sink_with_window(sink, INVALIDATION_THROTTLE_WINDOW)
    }

    /// [`Self::set_invalidation_sink`] with an explicit coalescing window
    /// (tests use a short but deterministic window).
    pub fn set_invalidation_sink_with_window(
        &self,
        sink: InvalidationSink,
        window: Duration,
    ) -> bool {
        let state = Arc::new(InvalidationState {
            pending: Mutex::new(None),
            cond: Condvar::new(),
            stop: AtomicBool::new(false),
            window,
            sink,
        });
        let worker = Arc::clone(&state);
        let thread = match std::thread::Builder::new()
            .name("pm-invalidation".to_string())
            .spawn(move || worker.run())
        {
            Ok(thread) => thread,
            Err(_) => return false,
        };
        let pipeline = InvalidationPipeline {
            state,
            thread: Mutex::new(Some(thread)),
        };
        self.invalidation.set(pipeline).is_ok()
    }

    fn notify_committed(&self, revision: i64) {
        if let Some(pipeline) = self.invalidation.get() {
            pipeline.state.notify(revision);
        }
    }

    /// Raw write transaction: commit on `Ok`, roll back on `Err`, **no**
    /// revision bump. Private — all writes must go through
    /// [`Self::with_write_txn`] so the "every write transaction bumps the
    /// revision" invariant cannot be bypassed.
    fn with_write_txn_inner<F, T>(&self, f: F) -> Result<T, DbError>
    where
        F: FnOnce(&Transaction<'_>) -> Result<T, DbError>,
    {
        let mut conn = self.lock()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = f(&tx)?;
        tx.commit()?;
        Ok(value)
    }

    /// Current global read-model revision (0 when the row is missing).
    pub fn current_revision(&self) -> Result<i64, DbError> {
        let conn = self.lock()?;
        read_revision(&conn)
    }

    /// Restricted **read-only** query entry point (plan 0.6; doc/02 §13.1
    /// 为只读查询提供不递增 revision 的受限入口).
    ///
    /// It is the counterpart of [`Self::with_write_txn`] for reads: no
    /// transaction is opened, no revision is bumped — before **and** after a
    /// successful or a failed read the revision stays exactly where it was.
    ///
    /// The API never exposes the [`Connection`] and refuses anything that is
    /// not a single query. Three independent gates enforce that, in order:
    ///
    /// 1. **Static shape check** ([`validate_read_only_sql`]): the statement
    ///    must be non-empty, contain at most one terminating `;` (no
    ///    multi-statement batch) and start with `SELECT` / `WITH` (or be one
    ///    of the allow-listed metadata `PRAGMA`s, never in assignment form).
    ///    String literals, quoted identifiers and comments are masked first,
    ///    so `SELECT ';'` stays a read while `SELECT 1; DROP TABLE t` does not.
    /// 2. **SQLite authorizer** ([`QueryOnlyScope`]), installed *before*
    ///    `prepare` so preparing itself has no side effect: only query
    ///    actions (`SELECT` / `READ` / `FUNCTION` / allow-listed `PRAGMA`)
    ///    are authorized, every write, DDL, transaction, attach or
    ///    state-changing pragma is denied by SQLite itself — this is what
    ///    catches `WITH … REPLACE INTO …`, which no keyword list spots
    ///    because `replace()` is a read function. The authorizer is removed
    ///    again on every exit path (success and failure alike).
    /// 3. **`Statement::readonly()`** — SQLite's own verdict is re-checked
    ///    immediately before the statement is executed.
    ///
    /// Bind values through `params` instead of interpolating them into `sql`.
    /// Ordinary CTEs, bound parameters and read functions such as
    /// `replace()` keep working.
    ///
    /// A rejected or failing read leaves the connection untouched (no
    /// transaction is ever open, the authorizer is gone), so it can never
    /// break the next normal write transaction.
    pub fn read_json(
        &self,
        sql: &str,
        params: &[&dyn rusqlite::ToSql],
    ) -> Result<Vec<ReadRow>, DbError> {
        validate_read_only_sql(sql)?;
        let mut conn = self.lock()?;
        let (result, denials) = {
            // scope drops at the end of this block — on success and on error
            // — so the authorizer can never survive the read
            let scope = QueryOnlyScope::install(&mut conn)?;
            let rows = read_rows_json(scope.connection(), sql, params);
            let log = Arc::clone(&scope.denials);
            (rows, log)
        };
        result.map_err(|err| annotate_denial(err, &denials))
    }

    /// Internal access to the underlying connection (in-module helpers
    /// and tests only). Deliberately private: handing out the connection
    /// would expose a write path that skips the revision bump — all
    /// writes go through [`Self::with_write_txn`].
    fn lock(&self) -> Result<MutexGuard<'_, Connection>, DbError> {
        self.conn.lock().map_err(|_| DbError::PoisonedLock)
    }
}

/// Open a file connection with parent-directory creation and file
/// PRAGMAs (`foreign_keys`, `busy_timeout`, WAL).
fn open_file_connection(path: &Path) -> Result<Connection, DbError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let conn = Connection::open(path)?;
    configure_pragmas(&conn, true)?;
    Ok(conn)
}

/// Open an in-memory connection with non-WAL PRAGMAs.
fn open_memory_connection() -> Result<Connection, DbError> {
    let conn = Connection::open_in_memory()?;
    configure_pragmas(&conn, false)?;
    Ok(conn)
}

/// Apply the standard connection PRAGMAs: `foreign_keys = ON`,
/// `busy_timeout`, and `journal_mode = WAL` for file databases
/// (doc/02 §13.1 关键约束 / PRAGMA 要求).
pub fn configure_pragmas(conn: &Connection, journal_wal: bool) -> Result<(), DbError> {
    conn.execute_batch(&format!(
        "PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = {BUSY_TIMEOUT_MS};"
    ))?;
    if journal_wal {
        conn.execute_batch("PRAGMA journal_mode = WAL;")?;
    }
    Ok(())
}

/// A migration compiled into the binary via `include_str!`.
#[derive(Debug, Clone, Copy)]
pub struct EmbeddedMigration {
    /// Version identifier — identical to the `.sql` file stem used by
    /// directory mode, so databases migrated either way never re-apply.
    pub version: &'static str,
    /// Full SQL of the migration file.
    pub sql: &'static str,
}

/// Ordered manifest of migrations compiled into the binary. The default
/// [`Database::open_file`] / [`Database::open_in_memory`] path applies
/// exactly this list and never reads the filesystem for migrations:
/// packaged installations (`tauri.conf.json` `bundle` ships no
/// `resources`) do not contain `src-tauri/migrations/`, and
/// `CARGO_MANIFEST_DIR` would point at the build machine's source tree at
/// runtime. Keep entries in filename order with file-stem versions.
pub static EMBEDDED_MIGRATIONS: &[EmbeddedMigration] = &[EmbeddedMigration {
    version: "0001_initial_schema",
    sql: include_str!("../../migrations/0001_initial_schema.sql"),
}];

/// Directory holding the on-disk `*.sql` migrations — used only by the
/// **explicit-directory** entries ([`migrate`],
/// [`Database::open_file_with_migrations`], …), mainly for dev and tests.
/// The default open path does NOT use this: it applies
/// [`EMBEDDED_MIGRATIONS`] compiled into the binary.
pub fn default_migrations_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations")
}

/// Create `schema_migrations` if needed and return the versions already
/// recorded on this database.
fn applied_versions(conn: &Connection) -> Result<std::collections::HashSet<String>, DbError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
             version    TEXT PRIMARY KEY,
             applied_at TEXT NOT NULL
         );",
    )?;
    let mut applied: std::collections::HashSet<String> = Default::default();
    let mut stmt = conn.prepare("SELECT version FROM schema_migrations")?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    for row in rows {
        applied.insert(row?);
    }
    Ok(applied)
}

/// Apply a single migration inside its own transaction and record its
/// version. Shared by directory and embedded mode. Both the SQL
/// execution and the version record are wrapped in [`DbError::Migration`]
/// so every failure carries the version; the transaction rolls back
/// either way, so nothing partial is ever applied or recorded.
fn apply_migration(conn: &Connection, version: &str, sql: &str) -> Result<(), DbError> {
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch(sql).map_err(|e| DbError::Migration {
        version: version.to_string(),
        message: e.to_string(),
    })?;
    tx.execute(
        "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
        rusqlite::params![version, now_rfc3339()],
    )
    .map_err(|e| DbError::Migration {
        version: version.to_string(),
        message: format!("failed to record version: {e}"),
    })?;
    tx.commit()?;
    Ok(())
}

/// Collect `*.sql` migration paths from `read_dir` results, **propagating
/// per-entry I/O errors** instead of silently dropping them.
fn collect_migration_paths(
    entries: impl IntoIterator<Item = std::io::Result<PathBuf>>,
) -> Result<Vec<PathBuf>, DbError> {
    let mut paths = Vec::new();
    for entry in entries {
        let path = entry?;
        if path.extension().and_then(|e| e.to_str()) == Some("sql") {
            paths.push(path);
        }
    }
    Ok(paths)
}

/// Apply every unapplied `*.sql` migration in `migrations_dir`, in
/// filename order — the explicit-directory entry (dev/tests); the default
/// open path uses [`migrate_embedded`] instead. Each file runs inside its
/// own transaction and is recorded in `schema_migrations` only after its
/// statements succeed. Forward-only: there are no down migrations.
/// Returns the versions applied by this call (empty on an
/// already-migrated database).
pub fn migrate(conn: &Connection, migrations_dir: &Path) -> Result<Vec<String>, DbError> {
    let applied = applied_versions(conn)?;
    let mut files = collect_migration_paths(
        std::fs::read_dir(migrations_dir)?.map(|entry| entry.map(|e| e.path())),
    )?;
    files.sort();

    let mut newly_applied = Vec::new();
    for file in files {
        let version = file
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string();
        if version.is_empty() || applied.contains(&version) {
            continue;
        }
        let sql = std::fs::read_to_string(&file)?;
        apply_migration(conn, &version, &sql)?;
        newly_applied.push(version);
    }
    Ok(newly_applied)
}

/// Apply every unapplied migration from [`EMBEDDED_MIGRATIONS`] — the
/// default path used by [`Database::open_file`] /
/// [`Database::open_in_memory`]. Shares [`applied_versions`] and
/// [`apply_migration`] with directory mode, so version identifiers and
/// bookkeeping are identical and previously migrated databases never
/// re-apply.
fn migrate_embedded(conn: &Connection) -> Result<Vec<String>, DbError> {
    let applied = applied_versions(conn)?;
    let mut newly_applied = Vec::new();
    for migration in EMBEDDED_MIGRATIONS {
        if applied.contains(migration.version) {
            continue;
        }
        apply_migration(conn, migration.version, migration.sql)?;
        newly_applied.push(migration.version.to_string());
    }
    Ok(newly_applied)
}

/// Increment and return the global read-model revision (single row,
/// `id = 1`) inside `conn`.
///
/// Normal callers must **not** invoke this directly:
/// [`Database::with_write_txn`] bumps exactly once after its closure
/// succeeds — calling this inside that closure would double-bump. Kept
/// public for in-transaction use where the wrapper's bump is not in play
/// (tests and internal helpers).
pub fn bump_revision(conn: &Connection) -> Result<i64, DbError> {
    let revision = conn.query_row(
        "INSERT INTO read_model_revisions (id, revision) VALUES (1, 0)
         ON CONFLICT(id) DO UPDATE SET revision = revision + 1
         RETURNING revision",
        [],
        |row| row.get(0),
    )?;
    Ok(revision)
}

/// Read the current global read-model revision (0 when missing).
pub fn read_revision(conn: &Connection) -> Result<i64, DbError> {
    use rusqlite::OptionalExtension;
    let revision = conn
        .query_row("SELECT revision FROM read_model_revisions WHERE id = 1", [], |row| {
            row.get(0)
        })
        .optional()?
        .unwrap_or(0);
    Ok(revision)
}

// ---------------------------------------------------------------------------
// Restricted read-only query API (plan 0.6).
// ---------------------------------------------------------------------------

/// SQL functions the query-only authorizer refuses even though they are
/// reached from a `SELECT`: they have side effects outside the database
/// (dynamic extension loading, file writes) or expose legacy pointer
/// interfaces. Everything else stays available — `replace()`, `json_*()`,
/// aggregates, … — because [`Database::read_json`] authorizes SQLite
/// *actions*, not keywords.
const DENIED_FUNCTIONS: &[&str] = &["load_extension", "writefile", "fts3_tokenizer"];

/// `PRAGMA`s that only report metadata: they can neither change the
/// database file nor the connection's behaviour. Any other pragma —
/// `journal_mode`, `foreign_keys`, `user_version`, `writable_schema`,
/// `optimize`, … — is a modification and is rejected, as is any pragma
/// written in assignment form (`PRAGMA x = y`).
const READ_ONLY_PRAGMAS: &[&str] = &[
    "TABLE_INFO",
    "TABLE_LIST",
    "INDEX_LIST",
    "INDEX_INFO",
    "FOREIGN_KEY_CHECK",
    "DATABASE_LIST",
    "COMPILE_OPTIONS",
    "PRAGMA_LIST",
    "FUNCTION_LIST",
    "MODULE_LIST",
    "COLLATION_LIST",
    "FREELIST_COUNT",
    "PAGE_COUNT",
    "PAGE_SIZE",
];

/// Shared log of the first action the query-only authorizer refused. SQLite
/// itself only reports a bare "not authorized", so the scope remembers what
/// was actually denied and [`annotate_denial`] turns it into a precise
/// [`DbError::Msg`].
type DenialLog = Arc<Mutex<Option<String>>>;

/// Decide what the query-only authorizer may do: only actions that read
/// data (or report metadata) are allowed — **every** write, DDL, transaction,
/// savepoint, attach/detach, reindex/analyze and non-allow-listed pragma is
/// denied by SQLite itself, before the statement exists as bytecode. This is
/// what refuses `WITH … REPLACE INTO …` regardless of how the statement's
/// keywords are spelled.
fn query_only_action(action: &AuthAction<'_>) -> Authorization {
    match action {
        AuthAction::Read { .. } | AuthAction::Select | AuthAction::Recursive => Authorization::Allow,
        AuthAction::Function { function_name } if !DENIED_FUNCTIONS.contains(function_name) => {
            Authorization::Allow
        }
        AuthAction::Pragma { pragma_name, .. }
            if READ_ONLY_PRAGMAS.contains(&pragma_name.to_ascii_uppercase().as_str()) =>
        {
            Authorization::Allow
        }
        _ => Authorization::Deny,
    }
}

/// Human-readable name of a refused action, for the error message.
fn describe_action(action: &AuthAction<'_>) -> String {
    match action {
        AuthAction::Insert { table_name } => format!("INSERT INTO {table_name}"),
        AuthAction::Update { table_name, .. } => format!("UPDATE {table_name}"),
        AuthAction::Delete { table_name } => format!("DELETE FROM {table_name}"),
        AuthAction::CreateTable { table_name } => format!("CREATE TABLE {table_name}"),
        AuthAction::DropTable { table_name } => format!("DROP TABLE {table_name}"),
        AuthAction::AlterTable { table_name, .. } => format!("ALTER TABLE {table_name}"),
        AuthAction::Attach { filename } => format!("ATTACH {filename}"),
        AuthAction::Detach { database_name } => format!("DETACH {database_name}"),
        AuthAction::Pragma { pragma_name, .. } => format!("PRAGMA {pragma_name}"),
        AuthAction::Function { function_name } => format!("function {function_name}()"),
        AuthAction::Transaction { operation } => format!("TRANSACTION {operation:?}"),
        AuthAction::Savepoint {
            operation,
            savepoint_name,
        } => format!("SAVEPOINT {savepoint_name} ({operation:?})"),
        other => format!("{other:?}"),
    }
}

/// Replaces a prepare/query error with a precise message when — and only
/// when — the authorizer actually refused an action. Otherwise the original
/// error (e.g. "no such table") is passed through untouched, so ordinary
/// SQL failures keep their `DbError::Sqlite` shape.
fn annotate_denial(err: DbError, denials: &DenialLog) -> DbError {
    let reason = denials
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    match reason {
        Some(reason) => DbError::Msg(format!(
            "read-only query refused by the SQLite authorizer: {reason}"
        )),
        None => err,
    }
}

/// Installs the query-only [`authorizer`](Connection::authorizer) on the
/// shared connection for exactly one [`Database::read_json`] call.
///
/// - It is installed **before** `prepare`, so preparing a write statement
///   has no side effect either (SQLite consults the authorizer during
///   preparation, and denies it before any bytecode exists).
/// - [`Drop`] removes it unconditionally — on success, on a rejected
///   statement and on a SQLite error alike — so a failed read can never
///   leave the connection restricted and break a later write.
/// - Installation is all-or-nothing: if SQLite refuses the hook, a
///   best-effort removal runs before the error propagates.
struct QueryOnlyScope<'c> {
    conn: &'c mut Connection,
    denials: DenialLog,
}

impl<'c> QueryOnlyScope<'c> {
    fn install(conn: &'c mut Connection) -> Result<Self, DbError> {
        let denials = DenialLog::default();
        let log = Arc::clone(&denials);
        let installed = conn.authorizer(Some(move |ctx: AuthContext<'_>| {
            let decision = query_only_action(&ctx.action);
            if decision == Authorization::Deny {
                let mut slot = log.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                if slot.is_none() {
                    *slot = Some(describe_action(&ctx.action));
                }
            }
            decision
        }));
        if let Err(e) = installed {
            // never leave a half-installed authorizer behind
            let _ = conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
            return Err(DbError::Sqlite(e));
        }
        Ok(Self { conn, denials })
    }

    fn connection(&self) -> &Connection {
        self.conn
    }
}

impl Drop for QueryOnlyScope<'_> {
    fn drop(&mut self) {
        // A read must never leave the connection restricted; removal errors
        // are swallowed because the authorizer has no further job once the
        // statement is prepared and the read result matters more.
        let _ = self.conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
    }
}

/// Replace string literals, quoted identifiers and comments with spaces so
/// keyword checks never look *inside* data: `SELECT ';'` is a read,
/// `SELECT 1; DROP TABLE t` is not, and a quoted `"delete"` column name is
/// just an identifier. The **original** SQL is what eventually executes —
/// masking is validation-only.
fn mask_sql_literals_and_comments(sql: &str) -> String {
    let chars: Vec<char> = sql.chars().collect();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            // 'single-quoted' literal — '' escapes a quote
            '\'' => {
                out.push(' ');
                i += 1;
                while i < chars.len() {
                    if chars[i] == '\'' {
                        if i + 1 < chars.len() && chars[i + 1] == '\'' {
                            out.push_str("  ");
                            i += 2;
                            continue;
                        }
                        out.push(' ');
                        i += 1;
                        break;
                    }
                    out.push(' ');
                    i += 1;
                }
            }
            // "double-quoted" identifier or literal — "" escapes a quote
            '"' | '`' => {
                let quote = c;
                out.push(' ');
                i += 1;
                while i < chars.len() {
                    if chars[i] == quote {
                        if i + 1 < chars.len() && chars[i + 1] == quote {
                            out.push_str("  ");
                            i += 2;
                            continue;
                        }
                        out.push(' ');
                        i += 1;
                        break;
                    }
                    out.push(' ');
                    i += 1;
                }
            }
            // -- line comment
            '-' if i + 1 < chars.len() && chars[i + 1] == '-' => {
                while i < chars.len() && chars[i] != '\n' {
                    out.push(' ');
                    i += 1;
                }
            }
            // /* block comment */
            '/' if i + 1 < chars.len() && chars[i + 1] == '*' => {
                out.push_str("  ");
                i += 2;
                while i < chars.len() {
                    if chars[i] == '*' && i + 1 < chars.len() && chars[i + 1] == '/' {
                        out.push_str("  ");
                        i += 2;
                        break;
                    }
                    out.push(if chars[i] == '\n' { '\n' } else { ' ' });
                    i += 1;
                }
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// Static *shape* checks for [`Database::read_json`], run before the
/// connection is touched at all: non-empty, exactly one statement, and a
/// statement kind that can only read (`SELECT` / `WITH`, or an allow-listed
/// metadata `PRAGMA` without an assignment).
///
/// This deliberately does **not** scan the statement body for "write
/// keywords": keyword lists cannot distinguish the `REPLACE` statement from
/// the `replace()` function, which is exactly how `WITH … REPLACE INTO …`
/// used to slip through. Anything past the first keyword is judged by
/// SQLite's own authorizer ([`QueryOnlyScope`]) and
/// [`Statement::readonly()`](rusqlite::Statement::readonly) instead.
///
/// [`Statement::readonly()`]: rusqlite::Statement::readonly
fn validate_read_only_sql(sql: &str) -> Result<(), DbError> {
    let masked = mask_sql_literals_and_comments(sql);
    let trimmed = masked.trim();
    if trimmed.is_empty() {
        return Err(DbError::Msg("read-only query must not be empty".into()));
    }
    // Exactly one statement: ';' may only terminate the whole statement.
    let body = trimmed.strip_suffix(';').unwrap_or(trimmed);
    if body.contains(';') {
        return Err(DbError::Msg(
            "read-only query must be a single statement (extra ';' found)".into(),
        ));
    }
    let tokens: Vec<String> = body
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|t| !t.is_empty())
        .map(|t| t.to_ascii_uppercase())
        .collect();
    match tokens.first().map(String::as_str).unwrap_or_default() {
        "SELECT" | "WITH" => Ok(()),
        "PRAGMA" => {
            let name = tokens.get(1).map(String::as_str).unwrap_or_default();
            if name.is_empty() {
                return Err(DbError::Msg("PRAGMA without a name".into()));
            }
            if !READ_ONLY_PRAGMAS.contains(&name) {
                return Err(DbError::Msg(format!(
                    "PRAGMA {name} is not on the read-only list; modifications are rejected"
                )));
            }
            if body.contains('=') {
                return Err(DbError::Msg(format!(
                    "PRAGMA {name} assignment is rejected; queries must stay read-only"
                )));
            }
            Ok(())
        }
        other => Err(DbError::Msg(format!(
            "read-only query must start with SELECT or WITH, got {other:?}"
        ))),
    }
}

/// Execute an already-validated read statement and map every row to
/// [`ReadRow`] JSON values. No transaction is opened: a failing prepare or
/// step leaves the shared connection exactly as it was, so a broken read can
/// never poison the next [`Database::with_write_txn`] call.
fn read_rows_json(
    conn: &Connection,
    sql: &str,
    params: &[&dyn rusqlite::ToSql],
) -> Result<Vec<ReadRow>, DbError> {
    let mut stmt = conn.prepare(sql)?;
    // Third gate: SQLite's own read-only verdict on the *prepared* statement
    // (`sqlite3_stmt_readonly`), re-checked immediately before execution.
    // The authorizer already refused every write action during `prepare`;
    // this catches anything that would still touch the database file.
    if !stmt.readonly() {
        return Err(DbError::Msg(
            "read-only query refused: the prepared statement would modify the database".into(),
        ));
    }
    let columns: Vec<String> = stmt.column_names().map(str::to_string).collect();
    let mut rows = stmt.query(params)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut obj = ReadRow::new();
        for (idx, name) in columns.iter().enumerate() {
            let value = match row.get_ref(idx)? {
                rusqlite::types::ValueRef::Null => serde_json::Value::Null,
                rusqlite::types::ValueRef::Integer(v) => serde_json::Value::from(v),
                rusqlite::types::ValueRef::Real(v) => serde_json::Number::from_f64(v)
                    .map(serde_json::Value::Number)
                    .unwrap_or(serde_json::Value::Null),
                rusqlite::types::ValueRef::Text(bytes) => {
                    serde_json::Value::String(String::from_utf8_lossy(bytes).into_owned())
                }
                rusqlite::types::ValueRef::Blob(bytes) => serde_json::Value::Array(
                    bytes.iter().map(|b| serde_json::Value::from(*b)).collect(),
                ),
            };
            obj.insert(name.clone(), value);
        }
        out.push(obj);
    }
    Ok(out)
}

/// RFC 3339 UTC timestamp with milliseconds, e.g.
/// `2026-11-12T04:00:00.000Z` — the storage layer's time format.
pub fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

// ---------------------------------------------------------------------------
// Tests (TDD): migrations, constraints, transactions, revision helper.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::request_state::{CancelReason, RequestOutcome, RequestStatus, SkipReason};
    use crate::domain::service_state::ServiceState;
    use crate::domain::types::{AttemptState, ExecutionState, FailureReason, OverlapPolicy};
    use rusqlite::params;
    use serde::Serialize;
    use std::collections::HashSet;

    const TS: &str = "2026-01-01T00:00:00.000Z";

    /// All tables required by doc/02 §13.1 (baseline + v1.3 request layer)
    /// + read_model_revisions.
    const ALL_TABLES: [&str; 17] = [
        "schema_migrations",
        "registered_scripts",
        "task_definitions",
        "schedules",
        "task_requests",
        "request_dedup",
        "service_definitions",
        "executions",
        "attempts",
        "service_sessions",
        "service_bindings",
        "recovery_chains",
        "structured_events",
        "artifacts",
        "activities",
        "settings",
        "read_model_revisions",
    ];

    fn db() -> Database {
        Database::open_in_memory().expect("in-memory database with migrations")
    }

    fn table_exists(conn: &Connection, name: &str) -> bool {
        conn.query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [name],
            |_| Ok(()),
        )
        .is_ok()
    }

    fn index_exists(conn: &Connection, name: &str) -> bool {
        conn.query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = ?1",
            [name],
            |_| Ok(()),
        )
        .is_ok()
    }

    /// Extract the string set of a `column IN ('a', 'b', ...)` CHECK
    /// constraint from a table's CREATE statement.
    fn check_in_values(conn: &Connection, table: &str, column: &str) -> HashSet<String> {
        let sql: String = conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [table],
                |row| row.get(0),
            )
            .unwrap_or_else(|e| panic!("no CREATE statement for {table}: {e}"));
        let needle = format!("{column} IN (");
        let start = sql
            .find(&needle)
            .unwrap_or_else(|| panic!("no {needle} CHECK in {table}"))
            + needle.len();
        let end = start + sql[start..].find(')').expect("closing paren");
        sql[start..end]
            .split('\'')
            .skip(1)
            .step_by(2)
            .map(str::to_string)
            .collect()
    }

    /// Domain enum variants as their serde (snake_case) string set —
    /// the DB CHECK constraints must match these exactly.
    fn serde_strings<T: Serialize>(values: &[T]) -> HashSet<String> {
        values
            .iter()
            .map(|v| serde_json::to_string(v).unwrap().trim_matches('"').to_string())
            .collect()
    }

    // -- fixtures -----------------------------------------------------------

    fn insert_script(conn: &Connection, id: &str, path: &str, manifest_id: &str) -> Result<(), DbError> {
        insert_script_kind(conn, id, path, manifest_id, "task")
    }

    fn insert_script_kind(
        conn: &Connection,
        id: &str,
        path: &str,
        manifest_id: &str,
        kind: &str,
    ) -> Result<(), DbError> {
        conn.execute(
            "INSERT INTO registered_scripts
                 (id, path, manifest_id, name, kind, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
            params![id, path, manifest_id, id, kind, TS],
        )?;
        Ok(())
    }

    fn insert_task(conn: &Connection, id: &str, registration_id: &str) -> Result<(), DbError> {
        conn.execute(
            "INSERT INTO task_definitions
                 (id, registration_id, display_name, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?4)",
            params![id, registration_id, id, TS],
        )?;
        Ok(())
    }

    fn insert_schedule(conn: &Connection, id: &str, task_id: &str) -> Result<(), DbError> {
        conn.execute(
            "INSERT INTO schedules
                 (id, task_id, spec_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?4)",
            params![id, task_id, r#"{"type":"daily","localTime":"09:00:00","timeZone":"Asia/Shanghai"}"#, TS],
        )?;
        Ok(())
    }

    fn insert_execution(
        conn: &Connection,
        id: &str,
        task_id: &str,
        request_id: &str,
        state: &str,
    ) -> Result<(), DbError> {
        conn.execute(
            "INSERT INTO executions
                 (id, task_id, request_id, state, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![id, task_id, request_id, state, TS],
        )?;
        Ok(())
    }

    fn insert_attempt(
        conn: &Connection,
        id: &str,
        execution_id: &str,
        attempt_no: i64,
        state: &str,
    ) -> Result<(), DbError> {
        conn.execute(
            "INSERT INTO attempts
                 (id, execution_id, attempt_no, state, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![id, execution_id, attempt_no, state, TS],
        )?;
        Ok(())
    }

    /// An execution row that also carries a `failure_reason`.
    fn insert_execution_with_reason(
        conn: &Connection,
        id: &str,
        task_id: &str,
        request_id: &str,
        reason: &str,
    ) -> Result<(), DbError> {
        conn.execute(
            "INSERT INTO executions
                 (id, task_id, request_id, state, failure_reason, created_at, updated_at)
             VALUES (?1, ?2, ?3, 'failed', ?4, ?5, ?5)",
            params![id, task_id, request_id, reason, TS],
        )?;
        Ok(())
    }

    /// An attempt row that also carries a `failure_reason`.
    fn insert_attempt_with_reason(
        conn: &Connection,
        id: &str,
        execution_id: &str,
        attempt_no: i64,
        reason: &str,
    ) -> Result<(), DbError> {
        conn.execute(
            "INSERT INTO attempts
                 (id, execution_id, attempt_no, state, failure_reason, created_at, updated_at)
             VALUES (?1, ?2, ?3, 'failed', ?4, ?5, ?5)",
            params![id, execution_id, attempt_no, reason, TS],
        )?;
        Ok(())
    }

    fn insert_service_def(conn: &Connection, id: &str, registration_id: &str) -> Result<(), DbError> {
        conn.execute(
            "INSERT INTO service_definitions
                 (id, registration_id, display_name, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?4)",
            params![id, registration_id, id, TS],
        )?;
        Ok(())
    }

    fn insert_chain(conn: &Connection, id: &str, service_id: &str) -> Result<(), DbError> {
        conn.execute(
            "INSERT INTO recovery_chains (id, service_id, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?3)",
            params![id, service_id, TS],
        )?;
        Ok(())
    }

    fn insert_session(
        conn: &Connection,
        id: &str,
        service_id: &str,
        chain_id: Option<&str>,
        state: &str,
    ) -> Result<(), DbError> {
        conn.execute(
            "INSERT INTO service_sessions
                 (id, service_id, recovery_chain_id, trigger_type, state,
                  created_at, updated_at)
             VALUES (?1, ?2, ?3, 'manual', ?4, ?5, ?5)",
            params![id, service_id, chain_id, state, TS],
        )?;
        Ok(())
    }

    // -- migrations ---------------------------------------------------------

    #[test]
    fn migration_applies_and_records_version() {
        let conn = Connection::open_in_memory().unwrap();
        configure_pragmas(&conn, false).unwrap();
        let applied = migrate(&conn, &default_migrations_dir()).unwrap();
        assert_eq!(applied, vec!["0001_initial_schema".to_string()]);
        let (version, applied_at): (String, String) = conn
            .query_row("SELECT version, applied_at FROM schema_migrations", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert_eq!(version, "0001_initial_schema");
        assert!(!applied_at.is_empty());
    }

    #[test]
    fn migration_second_run_applies_nothing() {
        let conn = Connection::open_in_memory().unwrap();
        configure_pragmas(&conn, false).unwrap();
        let first = migrate(&conn, &default_migrations_dir()).unwrap();
        assert_eq!(first, vec!["0001_initial_schema".to_string()]);
        let second = migrate(&conn, &default_migrations_dir()).unwrap();
        assert!(second.is_empty(), "second run must apply nothing: {second:?}");
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 1);
        // schema survives the idempotent re-run
        assert!(table_exists(&conn, "executions"));
    }

    // -- embedded manifest & migration execution (packaged installs) --------

    #[test]
    fn embedded_migration_manifest_is_ordered_and_complete() {
        let versions: Vec<&str> = EMBEDDED_MIGRATIONS.iter().map(|m| m.version).collect();
        assert_eq!(
            versions,
            vec!["0001_initial_schema"],
            "ordered manifest must contain exactly the initial migration"
        );
        let sql = EMBEDDED_MIGRATIONS[0].sql;
        assert!(
            sql.contains("CREATE TABLE IF NOT EXISTS read_model_revisions"),
            "embedded SQL must be the real 0001 schema"
        );
        // sync guard: the compile-time copy equals the on-disk file
        let on_disk = std::fs::read_to_string(
            default_migrations_dir().join("0001_initial_schema.sql"),
        )
        .expect("0001_initial_schema.sql must exist in the source tree");
        assert_eq!(
            sql, on_disk,
            "embedded manifest must stay in sync with the .sql file"
        );
    }

    #[test]
    fn embedded_manifest_matches_directory_mode_versions() {
        // directory (explicit-dir) entry …
        let dir_conn = Connection::open_in_memory().unwrap();
        configure_pragmas(&dir_conn, false).unwrap();
        let dir_applied = migrate(&dir_conn, &default_migrations_dir()).unwrap();
        // … and embedded (default) entry must record identical versions
        let emb_conn = Connection::open_in_memory().unwrap();
        configure_pragmas(&emb_conn, false).unwrap();
        let emb_applied = migrate_embedded(&emb_conn).unwrap();
        assert_eq!(
            dir_applied, emb_applied,
            "version identifiers must be identical between directory and embedded modes"
        );
    }

    #[test]
    fn existing_database_reopened_does_not_replay_migrations() {
        let dir = std::env::temp_dir().join(format!("pm-replay-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("app.db");
        // legacy directory-mode database (pre-fix installs used the dir entry)
        {
            let conn = Connection::open(&path).unwrap();
            configure_pragmas(&conn, true).unwrap();
            let applied = migrate(&conn, &default_migrations_dir()).unwrap();
            assert_eq!(applied, vec!["0001_initial_schema".to_string()]);
            drop(conn); // close before reopening
        }
        // default (embedded) open must not re-apply or duplicate versions
        let db = Database::open_file(&path).unwrap();
        {
            let conn = db.lock().unwrap();
            let count: i64 = conn
                .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| row.get(0))
                .unwrap();
            assert_eq!(count, 1, "old DB reopened must not replay migrations");
            let version: String = conn
                .query_row("SELECT version FROM schema_migrations", [], |row| row.get(0))
                .unwrap();
            assert_eq!(version, "0001_initial_schema");
        }
        drop(db); // a second default open is also a no-op
        let db2 = Database::open_file(&path).unwrap();
        {
            let conn = db2.lock().unwrap();
            let count: i64 = conn
                .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| row.get(0))
                .unwrap();
            assert_eq!(count, 1, "second default open must not replay either");
        }
        drop(db2); // close the connection before cleaning the temp dir
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_file_migrations_apply_in_filename_order() {
        let dir = std::env::temp_dir().join(format!("pm-order-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        // created in scrambled order on purpose — filename order must win
        std::fs::write(dir.join("0010_tenth.sql"), "CREATE TABLE IF NOT EXISTS t_tenth (x);")
            .unwrap();
        std::fs::write(dir.join("0002_second.sql"), "CREATE TABLE IF NOT EXISTS t_second (x);")
            .unwrap();
        std::fs::write(dir.join("0001_first.sql"), "CREATE TABLE IF NOT EXISTS t_first (x);")
            .unwrap();
        // non-.sql files are ignored
        std::fs::write(dir.join("README.md"), "not a migration").unwrap();

        let conn = Connection::open_in_memory().unwrap();
        configure_pragmas(&conn, false).unwrap();
        let applied = migrate(&conn, &dir).unwrap();
        assert_eq!(applied, vec!["0001_first", "0002_second", "0010_tenth"]);
        assert!(
            migrate(&conn, &dir).unwrap().is_empty(),
            "second run must apply nothing"
        );
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bad_migration_rolls_back_is_not_recorded_and_can_retry() {
        let dir = std::env::temp_dir().join(format!("pm-bad-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("0001_ok.sql"), "CREATE TABLE IF NOT EXISTS ok_base (x);")
            .unwrap();
        std::fs::write(
            dir.join("0002_bad.sql"),
            "CREATE TABLE IF NOT EXISTS partial_row (x);\n\
             INSERT INTO partial_row VALUES (1);\n\
             THIS IS NOT VALID SQL;",
        )
        .unwrap();

        let conn = Connection::open_in_memory().unwrap();
        configure_pragmas(&conn, false).unwrap();
        // one migrate call applies 0001 (own transaction, committed) and
        // then fails on 0002 — its statements roll back with the tx
        let err = migrate(&conn, &dir).unwrap_err();
        match &err {
            DbError::Migration { version, .. } => assert_eq!(version, "0002_bad"),
            other => panic!("expected Migration error, got {other:?}"),
        }
        assert!(
            table_exists(&conn, "ok_base"),
            "0001 must have committed in its own transaction"
        );
        assert!(
            !table_exists(&conn, "partial_row"),
            "failed migration statements must roll back"
        );
        let recorded: i64 = conn
            .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| row.get(0))
            .unwrap();
        assert_eq!(recorded, 1, "failed migration must not be recorded");

        // fix the file, then retry succeeds
        std::fs::write(dir.join("0002_bad.sql"), "CREATE TABLE IF NOT EXISTS partial_row (x);")
            .unwrap();
        let second = migrate(&conn, &dir).unwrap();
        assert_eq!(second, vec!["0002_bad"]);
        assert!(table_exists(&conn, "partial_row"));
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn version_record_failure_error_carries_version() {
        let dir = std::env::temp_dir().join(format!("pm-recverr-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("0001_ok.sql"), "CREATE TABLE IF NOT EXISTS ok_base (x);")
            .unwrap();
        // the migration file pre-inserts its own version row, so the
        // executor's record INSERT hits the PRIMARY KEY conflict
        std::fs::write(
            dir.join("0002_conflict.sql"),
            "INSERT INTO schema_migrations (version, applied_at)\n\
             VALUES ('0002_conflict', '2026-01-01T00:00:00.000Z');",
        )
        .unwrap();

        let conn = Connection::open_in_memory().unwrap();
        configure_pragmas(&conn, false).unwrap();
        // 0001 commits first; recording 0002 then hits the PRIMARY KEY
        // conflict created by the file's own self-insert
        let err = migrate(&conn, &dir).unwrap_err();
        assert!(
            matches!(&err, DbError::Migration { version, .. } if version == "0002_conflict"),
            "expected Migration{{0002_conflict}}, got {err:?}"
        );
        let msg = err.to_string();
        assert!(
            msg.contains("0002_conflict"),
            "version-record failure must carry the version: {msg}"
        );
        // the file's own self-insert rolled back with the transaction
        let recorded: i64 = conn
            .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| row.get(0))
            .unwrap();
        assert_eq!(recorded, 1, "conflicted record must roll back");
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn collect_migration_paths_propagates_entry_errors() {
        let entries = vec![
            Ok::<PathBuf, std::io::Error>(PathBuf::from("0001_ok.sql")),
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "entry vanished",
            )),
            Ok(PathBuf::from("0002_next.sql")),
        ];
        let err = collect_migration_paths(entries).unwrap_err();
        assert!(
            matches!(err, DbError::Io(_)),
            "read_dir entry errors must propagate, got {err:?}"
        );
    }

    #[test]
    fn all_required_tables_exist_with_path_only_columns() {
        let db = db();
        let conn = db.lock().unwrap();
        for name in ALL_TABLES {
            assert!(table_exists(&conn, name), "missing table {name}");
        }
        // doc/02 §13.1: the DB stores log paths and summaries only.
        let attempt_cols = table_columns(&conn, "attempts");
        assert!(has_column(&attempt_cols, "log_path"));
        assert!(has_column(&attempt_cols, "summary"));
        let session_cols = table_columns(&conn, "service_sessions");
        assert!(has_column(&session_cols, "log_path"));
        assert!(has_column(&session_cols, "summary"));
        let artifact_cols = table_columns(&conn, "artifacts");
        assert!(has_column(&artifact_cols, "path"));
        assert!(has_column(&artifact_cols, "label"));
        // no full-log / blob content columns anywhere
        for table in ALL_TABLES {
            for col in table_columns(&conn, table) {
                let lower = col.to_lowercase();
                assert!(
                    !lower.contains("content") && !lower.contains("body") && lower != "blob",
                    "unexpected content-like column {col} on {table}"
                );
            }
        }
    }

    fn table_columns(conn: &Connection, table: &str) -> Vec<String> {
        let mut stmt = conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .unwrap();
        let rows = stmt.query_map([], |row| row.get::<_, String>(1)).unwrap();
        rows.collect::<Result<Vec<_>, _>>().unwrap()
    }

    fn has_column(columns: &[String], name: &str) -> bool {
        columns.iter().any(|c| c == name)
    }

    #[test]
    fn pragmas_foreign_keys_busy_timeout_and_wal() {
        // in-memory: foreign keys + busy timeout, no WAL requirement
        let db = db();
        {
            let conn = db.lock().unwrap();
            let fk: i64 = conn.query_row("PRAGMA foreign_keys", [], |row| row.get(0)).unwrap();
            assert_eq!(fk, 1, "foreign_keys must be ON");
            let busy: i64 = conn
                .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
                .unwrap();
            assert_eq!(busy, BUSY_TIMEOUT_MS);
        }
        // file database: WAL journal mode
        let dir = std::env::temp_dir().join(format!("pm-pragma-{}", uuid::Uuid::new_v4()));
        let path = dir.join("nested").join("app.db");
        let dbf = Database::open_file(&path).unwrap();
        {
            let conn = dbf.lock().unwrap();
            let mode: String = conn
                .query_row("PRAGMA journal_mode", [], |row| row.get(0))
                .unwrap();
            assert_eq!(mode.to_lowercase(), "wal");
            let fk: i64 = conn.query_row("PRAGMA foreign_keys", [], |row| row.get(0)).unwrap();
            assert_eq!(fk, 1);
        }
        drop(dbf); // close the connection before cleaning the temp dir
        let _ = std::fs::remove_dir_all(&dir);
    }

    // -- uniqueness constraints (doc/02 §13.1) -------------------------------

    #[test]
    fn registered_script_path_unique() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        let dup = insert_script(&conn, "s2", "C:\\Scripts\\backup", "home.example.other");
        assert!(dup.is_err(), "duplicate normalized path must be rejected");
    }

    #[test]
    fn registered_script_manifest_id_unique() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        let dup = insert_script(&conn, "s2", "C:\\Scripts\\other", "home.example.backup");
        assert!(dup.is_err(), "duplicate manifest id must be rejected");
    }

    #[test]
    fn schedule_occurrence_dedup_moved_to_task_requests() {
        // doc/02 §13.1 v1.3: 计划去重与来源字段迁入请求层 — executions no
        // longer own (schedule_id, scheduled_at_utc); the dedup key lives on
        // task_requests and is asserted in task_requests_schedule_dedup_partial_unique.
        let db = db();
        let conn = db.lock().unwrap();
        let cols = table_columns(&conn, "executions");
        for legacy in ["schedule_id", "scheduled_at_utc", "trigger"] {
            assert!(
                !has_column(&cols, legacy),
                "executions.{legacy} must move to the request layer"
            );
        }
        assert!(has_column(&cols, "request_id"), "executions.request_id must exist");
        assert!(
            index_exists(&conn, "ux_executions_request"),
            "executions.request_id must be unique"
        );
        assert!(
            !index_exists(&conn, "ux_executions_schedule_occurrence"),
            "legacy schedule dedup index must not exist on executions"
        );
    }

    // -- state CHECK constraints match the domain enums ----------------------

    #[test]
    fn execution_state_check_matches_domain_enum() {
        let all = [
            ExecutionState::Starting,
            ExecutionState::Running,
            ExecutionState::WaitingRetry,
            ExecutionState::Stopping,
            ExecutionState::Succeeded,
            ExecutionState::Failed,
            ExecutionState::TimedOut,
            ExecutionState::Cancelled,
            ExecutionState::Interrupted,
        ];
        let db = db();
        let conn = db.lock().unwrap();
        let expected = serde_strings(&all);
        assert_eq!(check_in_values(&conn, "executions", "state"), expected);
        // doc/03 §28.1: a skip never creates an Execution, so `skipped` is
        // a request status only and must be gone from the execution CHECK.
        assert!(
            !expected.contains("skipped"),
            "executions.state must not accept 'skipped' (skip has no Execution)"
        );
        // every domain variant is accepted by the DB (each execution needs
        // its own accepted request — request_id is NOT NULL UNIQUE)
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        insert_task(&conn, "t1", "s1").unwrap();
        for (i, state) in expected.iter().enumerate() {
            let request_id = format!("r{i}");
            insert_request(&conn, &request_id, "s1", "started", None).unwrap();
            insert_execution(&conn, &format!("e{i}"), "t1", &request_id, state)
                .unwrap_or_else(|e| panic!("state {state} must be accepted: {e}"));
        }
        // an unknown state string is rejected
        insert_request(&conn, "rbad", "s1", "started", None).unwrap();
        let bad = insert_execution(&conn, "ebad", "t1", "rbad", "exploded");
        assert!(bad.is_err(), "bogus execution state must be rejected");
        // the retired skip state is rejected too
        insert_request(&conn, "rskip", "s1", "started", None).unwrap();
        let skipped = insert_execution(&conn, "eskip", "t1", "rskip", "skipped");
        assert!(
            skipped.is_err(),
            "'skipped' must be rejected by executions.state (doc/03 §28.1)"
        );
    }

    /// `failure_reason` on executions and attempts mirrors
    /// `domain::types::FailureReason` — schedule misses and overlap skips
    /// never reach an execution (doc/03 §28.1), so they are not failure
    /// reasons of an execution or attempt.
    #[test]
    fn failure_reason_check_matches_domain_enum() {
        let all = [
            FailureReason::NonZeroExit,
            FailureReason::SpawnFailed,
            FailureReason::TimedOut,
            FailureReason::UserCancelled,
            FailureReason::ClientInterrupted,
        ];
        let db = db();
        let conn = db.lock().unwrap();
        let expected = serde_strings(&all);
        assert_eq!(check_in_values(&conn, "executions", "failure_reason"), expected);
        assert_eq!(check_in_values(&conn, "attempts", "failure_reason"), expected);
        for retired in ["missed_schedule", "overlap_skipped"] {
            assert!(
                !expected.contains(retired),
                "{retired} must not survive as an execution failure reason"
            );
        }
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        insert_task(&conn, "t1", "s1").unwrap();
        for (i, reason) in expected.iter().enumerate() {
            let request_id = format!("fr{i}");
            insert_request(&conn, &request_id, "s1", "started", None).unwrap();
            let execution_id = format!("fe{i}");
            insert_execution_with_reason(&conn, &execution_id, "t1", &request_id, reason)
                .unwrap_or_else(|e| panic!("failure reason {reason} must be accepted: {e}"));
            insert_attempt_with_reason(&conn, &format!("fa{i}"), &execution_id, 1, reason)
                .unwrap_or_else(|e| panic!("failure reason {reason} must be accepted: {e}"));
        }
        // the retired reasons are rejected on both tables
        for retired in ["missed_schedule", "overlap_skipped"] {
            let request_id = format!("fr-{retired}");
            insert_request(&conn, &request_id, "s1", "started", None).unwrap();
            assert!(
                insert_execution_with_reason(&conn, "fe-bad", "t1", &request_id, retired).is_err(),
                "executions.failure_reason must reject {retired}"
            );
            assert!(
                insert_attempt_with_reason(&conn, "fa-bad", "fe0", 99, retired).is_err(),
                "attempts.failure_reason must reject {retired}"
            );
        }
    }

    #[test]
    fn attempt_state_check_matches_domain_enum() {
        let all = [
            AttemptState::Created,
            AttemptState::Starting,
            AttemptState::Running,
            AttemptState::Stopping,
            AttemptState::Succeeded,
            AttemptState::Failed,
            AttemptState::TimedOut,
            AttemptState::Cancelled,
            AttemptState::Interrupted,
        ];
        let db = db();
        let conn = db.lock().unwrap();
        let expected = serde_strings(&all);
        assert_eq!(check_in_values(&conn, "attempts", "state"), expected);
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        insert_task(&conn, "t1", "s1").unwrap();
        insert_request(&conn, "r1", "s1", "started", None).unwrap();
        insert_execution(&conn, "e1", "t1", "r1", "running").unwrap();
        for (i, state) in expected.iter().enumerate() {
            insert_attempt(&conn, &format!("a{i}"), "e1", (i + 1) as i64, state)
                .unwrap_or_else(|e| panic!("attempt state {state} must be accepted: {e}"));
        }
        let bad = insert_attempt(&conn, "abad", "e1", 99, "paused");
        assert!(bad.is_err(), "bogus attempt state must be rejected");
    }

    #[test]
    fn service_state_check_matches_domain_enum() {
        let all = [
            ServiceState::Stopped,
            ServiceState::Starting,
            ServiceState::Ready,
            ServiceState::RunningNotReady,
            ServiceState::StartFailed,
            ServiceState::Crashed,
            ServiceState::WaitingRestart,
            ServiceState::Stopping,
            ServiceState::RestartFailed,
        ];
        let db = db();
        let conn = db.lock().unwrap();
        let expected = serde_strings(&all);
        assert_eq!(check_in_values(&conn, "service_sessions", "state"), expected);
        insert_script_kind(&conn, "s1", "C:\\Scripts\\web", "home.example.web", "service").unwrap();
        insert_service_def(&conn, "d1", "s1").unwrap();
        insert_chain(&conn, "c1", "d1").unwrap();
        for (i, state) in expected.iter().enumerate() {
            insert_session(&conn, &format!("x{i}"), "d1", Some("c1"), state)
                .unwrap_or_else(|e| panic!("service state {state} must be accepted: {e}"));
        }
        let bad = insert_session(&conn, "xbad", "d1", Some("c1"), "hibernating");
        assert!(bad.is_err(), "bogus service state must be rejected");
    }

    #[test]
    fn overlap_policy_check_matches_domain_enum() {
        let all = [OverlapPolicy::Skip, OverlapPolicy::QueueOne, OverlapPolicy::Parallel];
        let db = db();
        let conn = db.lock().unwrap();
        let expected = serde_strings(&all);
        assert_eq!(
            check_in_values(&conn, "task_definitions", "overlap_policy"),
            expected
        );
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        for (i, policy) in expected.iter().enumerate() {
            conn.execute(
                "INSERT INTO task_definitions
                     (id, registration_id, display_name, overlap_policy,
                      created_at, updated_at)
                 VALUES (?1, 's1', ?2, ?3, ?4, ?4)",
                params![format!("t{i}"), format!("t{i}"), policy, TS],
            )
            .unwrap_or_else(|e| panic!("overlap policy {policy} must be accepted: {e}"));
        }
        let bad = conn.execute(
            "INSERT INTO task_definitions
                 (id, registration_id, display_name, overlap_policy,
                  created_at, updated_at)
             VALUES ('tbad', 's1', 'bad', 'maybe', ?1, ?1)",
            [TS],
        );
        assert!(bad.is_err(), "bogus overlap policy must be rejected");
    }

    // -- task_requests receipt / status / reason CHECKs vs domain enums -----

    #[test]
    fn request_outcome_status_and_reason_checks_match_domain_enums() {
        let outcomes = [
            RequestOutcome::Started,
            RequestOutcome::Queued,
            RequestOutcome::Skipped,
        ];
        let statuses = [
            RequestStatus::Queued,
            RequestStatus::Started,
            RequestStatus::Replaced,
            RequestStatus::Cancelled,
            RequestStatus::Skipped,
        ];
        let skip_reasons = serde_strings(&[SkipReason::Overlap, SkipReason::ParallelLimit]);
        let cancel_reasons = serde_strings(&[
            CancelReason::User,
            CancelReason::Shutdown,
            CancelReason::Recovery,
            CancelReason::AuthorizationChanged,
            CancelReason::PackageChanged,
            CancelReason::ValidationFailed,
        ]);
        let mut reasons = skip_reasons.clone();
        reasons.extend(cancel_reasons.iter().cloned());

        let db = db();
        let conn = db.lock().unwrap();
        assert_eq!(
            check_in_values(&conn, "task_requests", "outcome"),
            serde_strings(&outcomes),
            "outcome is the immutable initial receipt (doc/03 §28.1)"
        );
        assert_eq!(
            check_in_values(&conn, "task_requests", "status"),
            serde_strings(&statuses),
            "status is the current five-value state (doc/03 §28.1)"
        );
        assert_eq!(
            check_in_values(&conn, "task_requests", "reason"),
            reasons,
            "reason = skip causes ∪ cancel causes (doc/03 §28.1–28.2)"
        );

        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        insert_script(&conn, "s2", "C:\\Scripts\\other", "home.example.other").unwrap();

        // every domain status is accepted (the single queue slot lives on s1,
        // so the raw consistency pairs below use s2)
        for (i, status) in statuses.iter().enumerate() {
            let status = serde_json::to_string(status).unwrap();
            let status = status.trim_matches('"');
            insert_request(&conn, &format!("rq{i}"), "s1", status, None)
                .unwrap_or_else(|e| panic!("status {status} must be accepted: {e}"));
        }
        // skip and cancel reasons are accepted
        for reason in &skip_reasons {
            insert_raw_request(
                &conn,
                &format!("rs-{reason}"),
                "s2",
                "skipped",
                "skipped",
                Some(reason),
            )
            .unwrap_or_else(|e| panic!("skip reason {reason} must be accepted: {e}"));
        }
        for reason in &cancel_reasons {
            insert_raw_request(
                &conn,
                &format!("rx-{reason}"),
                "s2",
                "queued",
                "cancelled",
                Some(reason),
            )
            .unwrap_or_else(|e| panic!("cancel reason {reason} must be accepted: {e}"));
        }

        // unknown strings are rejected
        assert!(
            insert_raw_request(&conn, "rb-outcome", "s2", "accepted", "started", None).is_err(),
            "bogus outcome must be rejected"
        );
        assert!(
            insert_raw_request(&conn, "rb-status", "s2", "queued", "pending", None).is_err(),
            "bogus status must be rejected"
        );
        assert!(
            insert_raw_request(&conn, "rb-reason", "s2", "queued", "cancelled", Some("maybe"))
                .is_err(),
            "bogus reason must be rejected"
        );
    }

    #[test]
    fn request_receipt_and_status_stay_consistent() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();

        // admissible pairs: the receipt records the admission, the status
        // tracks what happened afterwards (doc/03 §28.1)
        insert_raw_request(&conn, "c1", "s1", "started", "started", None).unwrap();
        insert_raw_request(&conn, "c2", "s1", "queued", "queued", None).unwrap();
        insert_raw_request(&conn, "c3", "s1", "queued", "started", None).unwrap();
        insert_raw_request(&conn, "c4", "s1", "queued", "replaced", None).unwrap();
        insert_raw_request(&conn, "c5", "s1", "queued", "cancelled", None).unwrap();
        insert_raw_request(&conn, "c6", "s1", "skipped", "skipped", None).unwrap();

        // inadmissible pairs: a started receipt never un-starts, a skipped
        // receipt is terminal from admission, a queued receipt is never skipped
        for (id, outcome, status) in [
            ("b1", "started", "queued"),
            ("b2", "started", "replaced"),
            ("b3", "started", "cancelled"),
            ("b4", "started", "skipped"),
            ("b5", "queued", "skipped"),
            ("b6", "skipped", "queued"),
            ("b7", "skipped", "started"),
            ("b8", "skipped", "replaced"),
            ("b9", "skipped", "cancelled"),
        ] {
            assert!(
                insert_raw_request(&conn, id, "s1", outcome, status, None).is_err(),
                "receipt {outcome} + status {status} must be rejected"
            );
        }
    }

    #[test]
    fn skipped_and_replaced_requests_never_own_an_execution() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        insert_task(&conn, "t1", "s1").unwrap();

        // a started request owns exactly one execution (doc/03 §28.1)
        insert_request(&conn, "r-start", "s1", "started", None).unwrap();
        insert_execution(&conn, "e-start", "t1", "r-start", "starting").unwrap();
        conn.execute(
            "UPDATE task_requests SET execution_id = 'e-start' WHERE id = 'r-start'",
            [],
        )
        .unwrap();

        // skipped / replaced / cancelled requests keep execution_id NULL
        insert_request(&conn, "r-skip", "s1", "skipped", None).unwrap();
        insert_request(&conn, "r-repl", "s1", "replaced", None).unwrap();
        insert_request(&conn, "r-canc", "s1", "cancelled", None).unwrap();
        for id in ["r-skip", "r-repl", "r-canc"] {
            let eid: Option<String> = conn
                .query_row(
                    "SELECT execution_id FROM task_requests WHERE id = ?1",
                    [id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(eid, None, "{id} must not reference an execution");
        }

        // … and they can never be linked to one later: the receipt stays
        // without an execution even when a free execution id exists
        insert_request(&conn, "r-free", "s1", "started", None).unwrap();
        insert_execution(&conn, "e-free", "t1", "r-free", "starting").unwrap();
        for id in ["r-skip", "r-repl", "r-canc"] {
            assert!(
                conn.execute(
                    "UPDATE task_requests SET execution_id = 'e-free' WHERE id = ?1",
                    [id],
                )
                .is_err(),
                "{id} must never be linked to an execution (doc/03 §28.1)"
            );
        }
        // the started request keeps its link
        let linked: Option<String> = conn
            .query_row(
                "SELECT execution_id FROM task_requests WHERE id = 'r-start'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(linked.as_deref(), Some("e-start"));
    }

    /// A `task_requests` row with explicit receipt/status/reason — used to
    /// probe the consistency CHECKs the domain enums are synced against.
    fn insert_raw_request(
        conn: &Connection,
        id: &str,
        registration_id: &str,
        outcome: &str,
        status: &str,
        reason: Option<&str>,
    ) -> Result<(), DbError> {
        conn.execute(
            "INSERT INTO task_requests
                 (id, registration_id, trigger_type, principal_type, principal_id,
                  package_generation, outcome, status, reason, created_at, updated_at)
             VALUES (?1, ?2, 'manual', 'user', 'local-user', 0, ?3, ?4, ?5, ?6, ?6)",
            params![id, registration_id, outcome, status, reason, TS],
        )?;
        Ok(())
    }

    // -- executions ↔ request status gating (doc/03 §28.1) ------------------

    #[test]
    fn execution_reference_requires_a_started_request() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        insert_task(&conn, "t1", "s1").unwrap();

        // one request per non-started status; the queue slot holds r-queue
        insert_request(&conn, "r-skip", "s1", "skipped", None).unwrap();
        insert_request(&conn, "r-repl", "s1", "replaced", None).unwrap();
        insert_request(&conn, "r-canc", "s1", "cancelled", None).unwrap();
        insert_request(&conn, "r-start", "s1", "started", None).unwrap();
        // a queued receipt dequeues to started first …
        insert_request(&conn, "r-deq", "s1", "queued", None).unwrap();
        conn.execute(
            "UPDATE task_requests SET status = 'started' WHERE id = 'r-deq'",
            [],
        )
        .unwrap();
        // … and only then does the slot hold a fresh queued request
        insert_request(&conn, "r-queue", "s1", "queued", None).unwrap();
        insert_request(&conn, "r-start2", "s1", "started", None).unwrap();

        let insert_exec = |id: &str, request_id: &str| -> rusqlite::Result<usize> {
            conn.execute(
                "INSERT INTO executions (id, task_id, request_id, state, created_at, updated_at)
                 VALUES (?1, 't1', ?2, 'starting', ?3, ?3)",
                params![id, request_id, TS],
            )
        };

        // skipped / replaced / cancelled / queued requests never own an
        // Execution — the INSERT must be refused (doc/03 §28.1)
        for bad in ["r-skip", "r-repl", "r-canc", "r-queue"] {
            assert!(
                insert_exec(&format!("e-bad-{bad}"), bad).is_err(),
                "executions must not reference the {bad} request"
            );
        }
        // started receipts and dequeued (queued → started) requests do
        insert_exec("e-start", "r-start").unwrap();
        insert_exec("e-deq", "r-deq").unwrap();

        // re-pointing request_id follows the same rule …
        assert!(
            conn.execute(
                "UPDATE executions SET request_id = 'r-skip' WHERE id = 'e-start'",
                [],
            )
            .is_err(),
            "re-pointing to a skipped request must be refused"
        );
        assert!(
            conn.execute(
                "UPDATE executions SET request_id = 'r-queue' WHERE id = 'e-start'",
                [],
            )
            .is_err(),
            "re-pointing to a queued request must be refused"
        );
        // … the execution keeps its original request …
        let owner: String = conn
            .query_row(
                "SELECT request_id FROM executions WHERE id = 'e-start'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(owner, "r-start");
        // A different started request cannot take ownership.
        assert!(conn.execute(
            "UPDATE executions SET request_id = 'r-start2' WHERE id = 'e-start'",
            [],
        ).is_err());
        conn.execute(
            "UPDATE executions SET request_id = 'r-start' WHERE id = 'e-start'",
            [],
        )
        .unwrap();
        assert!(conn.execute(
            "UPDATE task_requests SET execution_id='e-start' WHERE id='r-start2'", [],
        ).is_err());
        insert_script(&conn, "s2", "C:\\Scripts\\other", "home.example.other").unwrap();
        insert_request(&conn, "r-other", "s2", "started", None).unwrap();
        assert!(insert_exec("e-other", "r-other").is_err());
    }

    #[test]
    fn linked_request_status_cannot_invalidate_the_execution_association() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        insert_task(&conn, "t1", "s1").unwrap();

        // legal order: request (queued receipt) → dequeued to started →
        // execution → backfill of the reverse link
        insert_request(&conn, "r-deq", "s1", "queued", None).unwrap();
        conn.execute(
            "UPDATE task_requests SET status = 'started' WHERE id = 'r-deq'",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO executions (id, task_id, request_id, state, created_at, updated_at)
             VALUES ('e-deq', 't1', 'r-deq', 'running', ?1, ?1)",
            [TS],
        )
        .unwrap();

        // once the execution exists the status must stay `started` — no
        // move may invalidate the association (doc/03 §28.1)
        for status in ["replaced", "cancelled", "queued", "skipped"] {
            assert!(
                conn.execute(
                    &format!("UPDATE task_requests SET status = '{status}' WHERE id = 'r-deq'"),
                    [],
                )
                .is_err(),
                "linked request must not move away from started (→ {status})"
            );
        }
        let (status, execution_id): (String, Option<String>) = conn
            .query_row(
                "SELECT status, execution_id FROM task_requests WHERE id = 'r-deq'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(status, "started", "status unchanged after rejection");
        assert_eq!(execution_id, None, "backfill not written yet");

        // the backfill half of the legal order still works
        conn.execute(
            "UPDATE task_requests SET execution_id = 'e-deq' WHERE id = 'r-deq'",
            [],
        )
        .unwrap();

        // same guarantee once the reverse link is written (the receipt that
        // started as `queued` is the interesting case: its outcome CHECK
        // alone would still allow a status move)
        insert_request(&conn, "r-deq2", "s1", "queued", None).unwrap();
        conn.execute(
            "UPDATE task_requests SET status = 'started' WHERE id = 'r-deq2'",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO executions (id, task_id, request_id, state, created_at, updated_at)
             VALUES ('e-deq2', 't1', 'r-deq2', 'running', ?1, ?1)",
            [TS],
        )
        .unwrap();
        conn.execute(
            "UPDATE task_requests SET execution_id = 'e-deq2' WHERE id = 'r-deq2'",
            [],
        )
        .unwrap();
        assert!(
            conn.execute(
                "UPDATE task_requests SET status = 'cancelled' WHERE id = 'r-deq2'",
                [],
            )
            .is_err(),
            "backfilled request must not move away from started"
        );

        // Terminal status is independent of the lifetime of the execution.
        insert_request(&conn, "r-free", "s1", "queued", None).unwrap();
        conn.execute(
            "UPDATE task_requests SET status = 'started' WHERE id = 'r-free'",
            [],
        )
        .unwrap();
        assert!(conn.execute(
            "UPDATE task_requests SET status = 'replaced' WHERE id = 'r-free'",
            [],
        ).is_err());

        // delete cleanup: removing the execution clears the reverse link
        // (ON DELETE SET NULL) without reopening the request
        conn.execute("DELETE FROM executions WHERE id = 'e-deq'", []).unwrap();
        let execution_id: Option<String> = conn
            .query_row(
                "SELECT execution_id FROM task_requests WHERE id = 'r-deq'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(execution_id, None, "link cleared by the delete");
        assert!(conn.execute(
            "UPDATE task_requests SET status = 'replaced' WHERE id = 'r-deq'",
            [],
        ).is_err());
    }

    // -- policy range CHECK constraints (doc/01 §6.2 / §6.3 / §11) ----------

    #[test]
    fn task_policy_range_checks_reject_violations() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();

        let insert = |id: &str,
                      timeout: Option<i64>,
                      max_retries: i64,
                      retry_interval: i64,
                      stop_grace: i64|
         -> Result<(), DbError> {
            conn.execute(
                "INSERT INTO task_definitions
                     (id, registration_id, display_name, timeout_seconds, max_retries,
                      retry_interval_seconds, stop_grace_seconds, created_at, updated_at)
                 VALUES (?1, 's1', ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
                params![id, id, timeout, max_retries, retry_interval, stop_grace, TS],
            )?;
            Ok(())
        };

        // timeout_seconds: NULL (no timeout) and 1..=604800 accepted
        insert("t-null", None, 0, 30, 10).unwrap();
        insert("t-tmin", Some(1), 0, 30, 10).unwrap();
        insert("t-tmax", Some(604800), 0, 30, 10).unwrap();
        assert!(insert("t-t0", Some(0), 0, 30, 10).is_err(), "timeout 0 must be rejected");
        assert!(
            insert("t-tbig", Some(604801), 0, 30, 10).is_err(),
            "timeout 604801 must be rejected"
        );

        // max_retries: 0..=10 accepted, 11 rejected
        insert("t-r0", None, 0, 30, 10).unwrap();
        insert("t-r10", None, 10, 30, 10).unwrap();
        assert!(insert("t-r11", None, 11, 30, 10).is_err(), "max_retries 11 must be rejected");

        // retry_interval_seconds: 1..=86400 accepted, 0 / 86401 rejected
        insert("t-i1", None, 0, 1, 10).unwrap();
        insert("t-imax", None, 0, 86400, 10).unwrap();
        assert!(insert("t-i0", None, 0, 0, 10).is_err(), "retry interval 0 must be rejected");
        assert!(
            insert("t-imax1", None, 0, 86401, 10).is_err(),
            "retry interval 86401 must be rejected"
        );

        // stop_grace_seconds: 1..=300 accepted, 0 / 301 rejected
        insert("t-g1", None, 0, 30, 1).unwrap();
        insert("t-gmax", None, 0, 30, 300).unwrap();
        assert!(insert("t-g0", None, 0, 30, 0).is_err(), "stop grace 0 must be rejected");
        assert!(insert("t-g301", None, 0, 30, 301).is_err(), "stop grace 301 must be rejected");

        // overlap_policy: bogus string rejected (valid set pinned by
        // overlap_policy_check_matches_domain_enum)
        let bad = conn.execute(
            "INSERT INTO task_definitions
                 (id, registration_id, display_name, overlap_policy,
                  created_at, updated_at)
             VALUES ('t-polbad', 's1', 'bad', 'maybe', ?1, ?1)",
            [TS],
        );
        assert!(bad.is_err(), "bogus overlap policy must be rejected");
    }

    #[test]
    fn service_policy_range_checks_reject_violations() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script_kind(&conn, "s1", "C:\\Scripts\\web", "home.example.web", "service").unwrap();

        let insert = |id: &str,
                      ready_timeout: i64,
                      max_restarts: i64,
                      backoff: &str,
                      stable_reset: i64,
                      stop_grace: i64|
         -> Result<(), DbError> {
            conn.execute(
                "INSERT INTO service_definitions
                     (id, registration_id, display_name, ready_timeout_seconds, max_restarts,
                      restart_backoff_seconds_json, stable_reset_seconds, stop_grace_seconds,
                      created_at, updated_at)
                 VALUES (?1, 's1', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
                params![id, id, ready_timeout, max_restarts, backoff, stable_reset, stop_grace, TS],
            )?;
            Ok(())
        };

        // accepted boundaries (defaults / min / max)
        insert("d-rtmin", 1, 3, "[5,15,30]", 300, 10).unwrap();
        insert("d-rtmax", 3600, 0, "[5]", 60, 1).unwrap();
        insert("d-stmax", 60, 10, "[1,2,3]", 86400, 300).unwrap();

        // ready_timeout_seconds: 1..=3600, 0 / 3601 rejected
        assert!(insert("d-rt0", 0, 3, "[5]", 300, 10).is_err(), "ready timeout 0 must be rejected");
        assert!(
            insert("d-rt3601", 3601, 3, "[5]", 300, 10).is_err(),
            "ready timeout 3601 must be rejected"
        );

        // max_restarts: 0..=10, 11 rejected
        assert!(
            insert("d-mr11", 60, 11, "[5]", 300, 10).is_err(),
            "max_restarts 11 must be rejected"
        );

        // stable_reset_seconds: 60..=86400, 59 / 86401 rejected
        assert!(
            insert("d-st59", 60, 3, "[5]", 59, 10).is_err(),
            "stable reset 59 must be rejected"
        );
        assert!(
            insert("d-st86401", 60, 3, "[5]", 86401, 10).is_err(),
            "stable reset 86401 must be rejected"
        );

        // stop_grace_seconds: 1..=300, 0 / 301 rejected
        assert!(insert("d-sg0", 60, 3, "[5]", 300, 0).is_err(), "stop grace 0 must be rejected");
        assert!(
            insert("d-sg301", 60, 3, "[5]", 300, 301).is_err(),
            "stop grace 301 must be rejected"
        );

        // restart_backoff_seconds_json must be valid JSON (json_valid)
        assert!(
            insert("d-badjson", 60, 3, "not-json", 300, 10).is_err(),
            "invalid backoff JSON must be rejected"
        );
    }

    #[test]
    fn registered_script_kind_check_rejects_bogus() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script_kind(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup", "task").unwrap();
        insert_script_kind(&conn, "s2", "C:\\Scripts\\web", "home.example.web", "service").unwrap();
        insert_script_kind(&conn, "s3", "C:\\Plugins\\theme", "home.example.theme", "plugin")
            .expect("plugin registration kind must be accepted (doc/02 §13.1)");
        let bad = insert_script_kind(&conn, "s4", "C:\\Scripts\\job", "home.example.job", "job");
        assert!(bad.is_err(), "bogus registration kind must be rejected");
    }

    // -- foreign keys --------------------------------------------------------

    #[test]
    fn fk_rejects_execution_with_unknown_task() {
        let db = db();
        let conn = db.lock().unwrap();
        let fk: i64 = conn.query_row("PRAGMA foreign_keys", [], |row| row.get(0)).unwrap();
        assert_eq!(fk, 1);
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        insert_request(&conn, "r1", "s1", "started", None).unwrap();
        let bad = insert_execution(&conn, "e1", "no-such-task", "r1", "starting");
        assert!(bad.is_err(), "execution with unknown task_id must be rejected");
    }

    #[test]
    fn fk_rejects_attempt_with_unknown_execution() {
        let db = db();
        let conn = db.lock().unwrap();
        let bad = insert_attempt(&conn, "a1", "no-such-execution", 1, "created");
        assert!(bad.is_err(), "attempt with unknown execution_id must be rejected");
    }

    #[test]
    fn fk_rejects_session_with_unknown_recovery_chain() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script_kind(&conn, "s1", "C:\\Scripts\\web", "home.example.web", "service").unwrap();
        insert_service_def(&conn, "d1", "s1").unwrap();
        let bad = insert_session(&conn, "x1", "d1", Some("no-such-chain"), "starting");
        assert!(bad.is_err(), "session with unknown recovery_chain_id must be rejected");
    }

    #[test]
    fn delete_task_definition_cascades_schedules_and_executions() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        insert_task(&conn, "t1", "s1").unwrap();
        insert_schedule(&conn, "sc1", "t1").unwrap();
        insert_request(&conn, "r1", "s1", "started", None).unwrap();
        insert_execution(&conn, "e1", "t1", "r1", "running").unwrap();
        insert_attempt(&conn, "a1", "e1", 1, "created").unwrap();

        conn.execute("DELETE FROM task_definitions WHERE id = 't1'", [])
            .unwrap();

        let count = |table: &str| -> i64 {
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0))
                .unwrap()
        };
        assert_eq!(count("task_definitions"), 0);
        assert_eq!(count("schedules"), 0, "schedules must cascade with the task");
        assert_eq!(count("executions"), 0, "executions must cascade with the task");
        assert_eq!(count("attempts"), 0, "attempts must cascade transitively");
        // request history belongs to the registration, not the task definition:
        // the row survives with its execution link cleared (doc/01 §6.1)
        assert_eq!(count("task_requests"), 1, "request history must survive");
        let execution_id: Option<String> = conn
            .query_row("SELECT execution_id FROM task_requests WHERE id = 'r1'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(execution_id, None, "request must lose its deleted execution");
    }

    // -- transactions & read-model revision (doc/02 §13.1) -------------------

    #[test]
    fn with_write_txn_commits_state_and_revision_together() {
        let db = db();
        let inserted = db
            .with_write_txn(|tx| {
                let n = tx.execute(
                    "INSERT INTO activities (entity_type, entity_id, kind, message, created_at)
                     VALUES ('task', 't1', 'started', '任务已开始', ?1)",
                    [TS],
                )?;
                // No explicit bump_revision(): the wrapper bumps exactly
                // once after this closure succeeds (doc/02 §13.1).
                Ok(n)
            })
            .unwrap();
        assert_eq!(inserted, 1);
        // exactly one bump — not zero, not two
        assert_eq!(
            db.current_revision().unwrap(),
            1,
            "with_write_txn must bump the revision exactly once per call"
        );
        let conn = db.lock().unwrap();
        let activities: i64 = conn
            .query_row("SELECT COUNT(*) FROM activities", [], |row| row.get(0))
            .unwrap();
        assert_eq!(activities, 1, "activity row must be committed");
        let stored: i64 = read_revision(&conn).unwrap();
        assert_eq!(stored, 1, "revision must commit with the writes");
    }

    #[test]
    fn with_write_txn_rolls_back_on_error() {
        let db = db();
        let res: Result<(), DbError> = db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO settings (key, value_json) VALUES ('logRetentionDays', ?1)",
                ["30"],
            )?;
            Err(DbError::Msg("boom".into()))
        });
        assert!(res.is_err());
        let conn = db.lock().unwrap();
        let settings: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM settings WHERE key = 'logRetentionDays'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(settings, 0, "settings insert must be rolled back");
        // the migration-seeded first-start defaults are untouched by the rollback
        let seeded: i64 = conn
            .query_row("SELECT COUNT(*) FROM settings", [], |row| row.get(0))
            .unwrap();
        assert_eq!(seeded, 4, "seeded defaults must survive the rolled-back write");
        drop(conn);
        assert_eq!(
            db.current_revision().unwrap(),
            0,
            "a failed write transaction must not bump the revision"
        );
    }

    #[test]
    fn bump_revision_monotonic_across_transactions_and_persists() {
        let dir = std::env::temp_dir().join(format!("pm-rev-{}", uuid::Uuid::new_v4()));
        let path = dir.join("data").join("app.db");
        {
            let db = Database::open_file(&path).unwrap();
            for expected in 1..=3i64 {
                db.with_write_txn(|tx| {
                    tx.execute(
                        "INSERT INTO settings (key, value_json) VALUES (?1, ?2)",
                        params![format!("k{expected}"), "1"],
                    )?;
                    Ok(())
                })
                .unwrap();
                assert_eq!(
                    db.current_revision().unwrap(),
                    expected,
                    "revision must increase monotonically once per write transaction"
                );
            }
            assert_eq!(db.current_revision().unwrap(), 3);
        }
        // revision persists across a reopen
        let db = Database::open_file(&path).unwrap();
        assert_eq!(db.current_revision().unwrap(), 3);
        // bump_revision() itself still works for in-module manual use
        {
            let conn = db.lock().unwrap();
            let tx = conn.unchecked_transaction().unwrap();
            let got = bump_revision(&tx).unwrap();
            tx.commit().unwrap();
            assert_eq!(got, 4);
        }
        assert_eq!(db.current_revision().unwrap(), 4);
        drop(db); // close the connection before cleaning the temp dir
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn revision_row_is_single_seeded_row() {
        let db = db();
        {
            let conn = db.lock().unwrap();
            let (id, revision): (i64, i64) = conn
                .query_row("SELECT id, revision FROM read_model_revisions", [], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .unwrap();
            assert_eq!((id, revision), (1, 0));
            let count: i64 = conn
                .query_row("SELECT COUNT(*) FROM read_model_revisions", [], |row| row.get(0))
                .unwrap();
            assert_eq!(count, 1, "read_model_revisions must hold exactly one row");
        }
        db.with_write_txn(|tx| {
            tx.execute(
                "INSERT INTO settings (key, value_json) VALUES (?1, ?2)",
                params!["logRetentionDays", "30"],
            )?;
            Ok(())
        })
        .unwrap();
        assert_eq!(db.current_revision().unwrap(), 1);
        let conn = db.lock().unwrap();
        let value: String = conn
            .query_row(
                "SELECT value_json FROM settings WHERE key = 'logRetentionDays'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(value, "30");
    }

    // -- other required constraints -----------------------------------------

    #[test]
    fn required_indexes_exist() {
        let db = db();
        let conn = db.lock().unwrap();
        for name in [
            // baseline
            "ix_activities_created_at",
            "ix_executions_task_started",
            "ix_artifacts_execution",
            "ix_attempts_state",
            "ix_service_sessions_service",
            // v1.3 (doc/02 §13.1)
            "ux_registered_scripts_path_active",
            "ux_registered_scripts_manifest_id_active",
            "ux_task_requests_queued",
            "ux_task_requests_schedule",
            "ux_executions_request",
            "ux_request_dedup_scope",
            "ix_request_dedup_expires",
            "ux_service_bindings_pair",
            "ix_service_bindings_service",
        ] {
            assert!(index_exists(&conn, name), "missing index {name}");
        }
        // the retired queue-marker index must be gone
        assert!(
            !index_exists(&conn, "ix_task_queue_markers_execution"),
            "retired task_queue_markers index must not exist"
        );
    }

    #[test]
    fn attempt_no_unique_per_execution() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        insert_task(&conn, "t1", "s1").unwrap();
        insert_request(&conn, "r1", "s1", "started", None).unwrap();
        insert_execution(&conn, "e1", "t1", "r1", "running").unwrap();
        insert_attempt(&conn, "a1", "e1", 1, "created").unwrap();
        let dup = insert_attempt(&conn, "a2", "e1", 1, "created");
        assert!(dup.is_err(), "duplicate attempt_no per execution must be rejected");
        insert_attempt(&conn, "a3", "e1", 2, "created").unwrap();
    }

    // queue markers are retired: task_queue_markers_replaced_by_task_requests
    // asserts the queue now lives on task_requests.

    #[test]
    fn structured_events_owner_seq_and_payload_cap() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        insert_task(&conn, "t1", "s1").unwrap();
        insert_request(&conn, "r1", "s1", "started", None).unwrap();
        insert_execution(&conn, "e1", "t1", "r1", "running").unwrap();

        // an event needs an execution or session owner
        let no_owner = conn.execute(
            "INSERT INTO structured_events (event_type, payload_json, seq, created_at)
             VALUES ('status', '{}', 1, ?1)",
            [TS],
        );
        assert!(no_owner.is_err(), "ownerless structured event must be rejected");

        conn.execute(
            "INSERT INTO structured_events (execution_id, event_type, payload_json, seq, created_at)
             VALUES ('e1', 'status', ?1, 1, ?2)",
            params![r#"{"text":"hello"}"#, TS],
        )
        .unwrap();
        // (execution_id, seq) is unique
        let dup = conn.execute(
            "INSERT INTO structured_events (execution_id, event_type, payload_json, seq, created_at)
             VALUES ('e1', 'progress', '{}', 1, ?1)",
            [TS],
        );
        assert!(dup.is_err(), "duplicate (execution_id, seq) must be rejected");
        conn.execute(
            "INSERT INTO structured_events (execution_id, event_type, payload_json, seq, created_at)
             VALUES ('e1', 'progress', '{}', 2, ?1)",
            [TS],
        )
        .unwrap();
        // payload capped at 64 KiB (doc/01 §10.3)
        let over = "x".repeat(65_537);
        let cap = conn.execute(
            "INSERT INTO structured_events (execution_id, event_type, payload_json, seq, created_at)
             VALUES ('e1', 'status', ?1, 3, ?2)",
            params![over, TS],
        );
        assert!(cap.is_err(), "payload over 64 KiB must be rejected");
        let exact = "x".repeat(65_536);
        conn.execute(
            "INSERT INTO structured_events (execution_id, event_type, payload_json, seq, created_at)
             VALUES ('e1', 'status', ?1, 4, ?2)",
            params![exact, TS],
        )
        .unwrap();
    }

    // -- v1.3 request & registration storage (plan 0.5; doc/02 §13.1,
    //    doc/01 §6.1/§8, doc/03 §28–30) ------------------------------------

    /// One `task_requests` row (doc/02 §6.4, doc/03 §28.1). `outcome` is the
    /// immutable initial receipt; `status` is the current five-value state.
    fn insert_request(
        conn: &Connection,
        id: &str,
        registration_id: &str,
        status: &str,
        scheduled_at: Option<&str>,
    ) -> Result<(), DbError> {
        let outcome = match status {
            "queued" | "started" | "skipped" => status,
            // replaced / cancelled requests were originally accepted as queued
            _ => "queued",
        };
        conn.execute(
            "INSERT INTO task_requests
                 (id, registration_id, trigger_type, principal_type, principal_id,
                  package_generation, scheduled_at, outcome, status,
                  created_at, updated_at)
             VALUES (?1, ?2, 'manual', 'user', 'local-user', 0, ?3, ?4, ?5, ?6, ?6)",
            params![id, registration_id, scheduled_at, outcome, status, TS],
        )?;
        Ok(())
    }

    /// One `service_bindings` row (doc/02 §6.11, doc/03 §29). The declaring
    /// side is a registration UUID; `kind = 'plugin'` arrives with plugin
    /// support (plan 0.8/8.1), so the storage contract is tested with the
    /// kinds that exist today.
    fn insert_binding(
        conn: &Connection,
        id: &str,
        plugin_registration_id: &str,
        service_registration_id: &str,
        service_manifest_id: &str,
    ) -> Result<(), DbError> {
        conn.execute(
            "INSERT INTO service_bindings
                 (id, plugin_registration_id, service_registration_id,
                  service_manifest_id, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![id, plugin_registration_id, service_registration_id, service_manifest_id, TS],
        )?;
        Ok(())
    }

    /// One `request_dedup` row (doc/03 §28.2): scope + key + input HMAC +
    /// initial receipt + expiry.
    #[allow(clippy::too_many_arguments)]
    fn insert_dedup(
        conn: &Connection,
        id: &str,
        principal_type: &str,
        principal_id: &str,
        registration_id: &str,
        idempotency_key: &str,
        input_hmac: &str,
        request_id: &str,
        expires_at: &str,
    ) -> Result<(), DbError> {
        conn.execute(
            "INSERT INTO request_dedup
                 (id, principal_type, principal_id, registration_id, idempotency_key,
                  input_hmac, receipt_json, request_id, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                id,
                principal_type,
                principal_id,
                registration_id,
                idempotency_key,
                input_hmac,
                format!(r#"{{"requestId":"{request_id}","outcome":"started"}}"#),
                request_id,
                TS,
                expires_at
            ],
        )?;
        Ok(())
    }

    /// Full request → execution → attempt graph for the final schema:
    /// the request is accepted first, the execution then claims it, and the
    /// back-reference is written in the same flow the application uses
    /// (doc/02 §6.4: only `started` has exactly one Execution).
    fn insert_run(
        conn: &Connection,
        registration_id: &str,
        execution_id: &str,
        request_id: &str,
        attempt_id: &str,
    ) -> Result<(), DbError> {
        insert_request(conn, request_id, registration_id, "started", None)?;
        conn.execute(
            "INSERT INTO executions
                 (id, task_id, request_id, state, created_at, updated_at)
             VALUES (?1,
                     (SELECT id FROM task_definitions
                      WHERE registration_id = ?2 LIMIT 1),
                     ?3, 'running', ?4, ?4)",
            params![execution_id, registration_id, request_id, TS],
        )?;
        conn.execute(
            "UPDATE task_requests SET execution_id = ?1 WHERE id = ?2",
            params![execution_id, request_id],
        )?;
        conn.execute(
            "INSERT INTO attempts
                 (id, execution_id, attempt_no, state, created_at, updated_at)
             VALUES (?1, ?2, 1, 'created', ?3, ?3)",
            params![attempt_id, execution_id, TS],
        )?;
        Ok(())
    }

    /// Service session with an explicit trigger source (doc/03 §7.1) and
    /// optional caller identity (doc/02 §6.5).
    fn insert_session_source(
        conn: &Connection,
        id: &str,
        service_id: &str,
        chain_id: Option<&str>,
        state: &str,
        trigger_type: &str,
        caller_id: Option<&str>,
    ) -> Result<(), DbError> {
        conn.execute(
            "INSERT INTO service_sessions
                 (id, service_id, recovery_chain_id, trigger_type, caller_id,
                  state, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            params![id, service_id, chain_id, trigger_type, caller_id, state, TS],
        )?;
        Ok(())
    }

    // -- registration partial uniqueness & re-registration (doc/01 §6.1,
    //    doc/02 §13.1 关键约束) -------------------------------------------

    #[test]
    fn registered_scripts_archive_allows_reregistration() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        // two live registrations may not share path or manifest id
        assert!(
            insert_script(&conn, "s2", "C:\\Scripts\\backup", "home.example.other").is_err(),
            "live duplicate path must be rejected"
        );
        assert!(
            insert_script(&conn, "s3", "C:\\Scripts\\other", "home.example.backup").is_err(),
            "live duplicate manifest id must be rejected"
        );
        // soft-delete (archive) the first registration …
        conn.execute(
            "UPDATE registered_scripts SET removed_at = ?1 WHERE id = 's1'",
            [TS],
        )
        .unwrap();
        // … the archived path and manifest id become registrable again
        insert_script(&conn, "s4", "C:\\Scripts\\backup", "home.example.backup")
            .unwrap_or_else(|e| panic!("archived registration must not block re-registration: {e}"));
        // history is kept: the archived row still exists
        let archived: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM registered_scripts WHERE removed_at IS NOT NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(archived, 1, "archived registration must be kept");
        // … and the new live row owns the path again
        let live: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM registered_scripts
                 WHERE path = 'C:\\Scripts\\backup' AND removed_at IS NULL",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(live, 1, "exactly one live registration may hold the path");
    }

    // -- task_requests replace queue markers (doc/02 §13.1 v1.3,
    //    doc/03 §28.1) -----------------------------------------------------

    #[test]
    fn task_queue_markers_replaced_by_task_requests() {
        let db = db();
        let conn = db.lock().unwrap();
        assert!(
            !table_exists(&conn, "task_queue_markers"),
            "doc/02 §13.1 v1.3 retires task_queue_markers; the queue lives in task_requests"
        );
        assert!(table_exists(&conn, "task_requests"), "task_requests must exist");
        assert!(table_exists(&conn, "request_dedup"), "request_dedup must exist");

        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        // at most one queued request per registration (partial unique index)
        insert_request(&conn, "r1", "s1", "queued", None).unwrap();
        assert!(
            insert_request(&conn, "r2", "s1", "queued", None).is_err(),
            "second queued request for one registration must be rejected"
        );
        // once the first leaves 'queued' the slot frees up
        conn.execute("UPDATE task_requests SET status = 'started' WHERE id = 'r1'", [])
            .unwrap();
        insert_request(&conn, "r3", "s1", "queued", None).unwrap();
        // … and other registrations keep their own slot
        insert_script(&conn, "s2", "C:\\Scripts\\other", "home.example.other").unwrap();
        insert_request(&conn, "r4", "s2", "queued", None).unwrap();
        // non-queued history rows are never limited by the queue index
        conn.execute(
            "UPDATE task_requests SET status = 'replaced' WHERE id = 'r3'",
            [],
        )
        .unwrap();
        insert_request(&conn, "r5", "s1", "queued", None).unwrap();
        // the replaced request keeps its immutable initial receipt: only the
        // status changed (doc/03 §28.1 "outcome 是初始回执，不随后续状态改变")
        let (outcome, status): (String, String) = conn
            .query_row(
                "SELECT outcome, status FROM task_requests WHERE id = 'r3'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            (outcome.as_str(), status.as_str()),
            ("queued", "replaced"),
            "receipt stays queued while the status moves to replaced"
        );
        // … and it never owned an execution
        let eid: Option<String> = conn
            .query_row(
                "SELECT execution_id FROM task_requests WHERE id = 'r3'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(eid, None, "a replaced request has no execution");
    }

    #[test]
    fn task_requests_schedule_dedup_partial_unique() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        insert_script(&conn, "s2", "C:\\Scripts\\other", "home.example.other").unwrap();

        let at = "2026-11-12T04:00:00.000Z";
        insert_request(&conn, "r1", "s1", "started", Some(at)).unwrap();
        assert!(
            insert_request(&conn, "r2", "s1", "queued", Some(at)).is_err(),
            "duplicate (registration_id, scheduled_at) must be rejected"
        );
        // another occurrence of the same registration is fine
        insert_request(&conn, "r3", "s1", "started", Some("2026-11-13T04:00:00.000Z"))
            .unwrap();
        // the same occurrence of another registration is fine
        insert_request(&conn, "r4", "s2", "queued", Some(at)).unwrap();
        // manual / external triggers carry NULL scheduled_at — unlimited
        insert_request(&conn, "r5", "s1", "queued", None).unwrap();
        insert_request(&conn, "r6", "s1", "started", None).unwrap();
        // dedup does not depend on whether an Execution was created: a skip
        // for the same occurrence is rejected as well (doc/01 §6.2.1)
        assert!(
            insert_request(&conn, "r7", "s1", "skipped", Some(at)).is_err(),
            "a skipped request must not bypass (registrationId, scheduledAt) dedup"
        );
        // … and a skipped request may still take a *different* occurrence
        insert_request(&conn, "r8", "s1", "skipped", Some("2026-11-14T04:00:00.000Z"))
            .unwrap();
    }

    #[test]
    fn schedule_last_scheduled_at_high_watermark() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        insert_task(&conn, "t1", "s1").unwrap();
        insert_schedule(&conn, "sc1", "t1").unwrap();

        let cols = table_columns(&conn, "schedules");
        assert!(
            has_column(&cols, "last_scheduled_at"),
            "schedules.last_scheduled_at high-water mark must exist (doc/02 §13.1 v1.3)"
        );
        // NULL until the first accepted scheduled trigger
        let initial: Option<String> = conn
            .query_row(
                "SELECT last_scheduled_at FROM schedules WHERE id = 'sc1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(initial, None);
        // the watermark stores the last accepted UTC occurrence
        let at = "2026-11-12T04:00:00.000Z";
        conn.execute(
            "UPDATE schedules SET last_scheduled_at = ?1 WHERE id = 'sc1'",
            [at],
        )
        .unwrap();
        let stored: String = conn
            .query_row(
                "SELECT last_scheduled_at FROM schedules WHERE id = 'sc1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored, at, "high-water mark must round-trip");
        // moving the watermark forward keeps the column a plain nullable
        // TEXT — it is never part of a uniqueness rule
        let later = "2026-11-13T04:00:00.000Z";
        conn.execute(
            "UPDATE schedules SET last_scheduled_at = ?1 WHERE id = 'sc1'",
            [later],
        )
        .unwrap();
        let updated: String = conn
            .query_row(
                "SELECT last_scheduled_at FROM schedules WHERE id = 'sc1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(updated, later, "watermark must advance");
    }

    // -- request_dedup (doc/03 §28.2) --------------------------------------

    #[test]
    fn request_dedup_scope_key_and_expiry() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        insert_script(&conn, "s2", "C:\\Scripts\\other", "home.example.other").unwrap();
        insert_request(&conn, "r1", "s1", "started", None).unwrap();
        insert_request(&conn, "r2", "s2", "started", None).unwrap();

        let cols = table_columns(&conn, "request_dedup");
        for col in [
            "principal_type",
            "principal_id",
            "registration_id",
            "idempotency_key",
            "input_hmac",
            "receipt_json",
            "request_id",
            "created_at",
            "expires_at",
        ] {
            assert!(has_column(&cols, col), "request_dedup.{col} must exist");
        }
        assert!(
            index_exists(&conn, "ix_request_dedup_expires"),
            "expiry index required for window cleanup"
        );

        let expires = "2026-01-02T00:00:00.000Z"; // created + 24h
        insert_dedup(
            &conn, "d1", "external_caller", "caller_1", "s1", "key-1", "hmac-1", "r1", expires,
        )
        .unwrap();
        // (principal_type, principal_id, registration_id, key) is the scope
        assert!(
            insert_dedup(
                &conn, "d2", "external_caller", "caller_1", "s1", "key-1", "hmac-2", "r1", expires,
            )
            .is_err(),
            "duplicate idempotency scope must be rejected"
        );
        insert_dedup(
            &conn, "d3", "external_caller", "caller_2", "s1", "key-1", "hmac-1", "r1", expires,
        )
        .unwrap_or_else(|e| panic!("different principal must have its own scope: {e}"));
        insert_dedup(
            &conn, "d4", "plugin", "caller_1", "s1", "key-1", "hmac-1", "r1", expires,
        )
        .unwrap_or_else(|e| panic!("different principal type must have its own scope: {e}"));
        insert_dedup(
            &conn, "d5", "external_caller", "caller_1", "s2", "key-1", "hmac-1", "r2", expires,
        )
        .unwrap_or_else(|e| panic!("different registration must have its own scope: {e}"));
        insert_dedup(
            &conn, "d6", "external_caller", "caller_1", "s1", "key-2", "hmac-1", "r1", expires,
        )
        .unwrap_or_else(|e| panic!("different key must have its own scope: {e}"));

        // key charset: ^[A-Za-z0-9_-]{1,64}$ (doc/03 §28.2)
        assert!(
            insert_dedup(
                &conn, "d7", "user", "u1", "s1", "bad key!", "hmac", "r1", expires,
            )
            .is_err(),
            "idempotency key with illegal characters must be rejected"
        );
        let too_long = "k".repeat(65);
        assert!(
            insert_dedup(
                &conn, "d8", "user", "u1", "s1", &too_long, "hmac", "r1", expires,
            )
            .is_err(),
            "idempotency key longer than 64 chars must be rejected"
        );
        let exactly_64 = "k".repeat(64);
        insert_dedup(
            &conn, "d9", "user", "u1", "s1", &exactly_64, "hmac", "r1", expires,
        )
        .unwrap_or_else(|e| panic!("64-char key must be accepted: {e}"));
        assert!(
            insert_dedup(
                &conn, "d10", "user", "u1", "s1", "", "hmac", "r1", expires,
            )
            .is_err(),
            "empty idempotency key must be rejected"
        );
        // only the HMAC fingerprint and the receipt are stored — no raw input
        let raw_cols: Vec<String> = table_columns(&conn, "request_dedup")
            .into_iter()
            .filter(|c| c.contains("input") && c != "input_hmac")
            .collect();
        assert!(
            raw_cols.is_empty(),
            "request_dedup must not store raw inputs: {raw_cols:?}"
        );
    }

    // -- service bindings, both directions (doc/02 §6.11/§13.1, doc/03 §29)

    #[test]
    fn service_bindings_bidirectional_lookup() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script(&conn, "p1", "C:\\Plugins\\media", "home.example.media-studio").unwrap();
        insert_script_kind(&conn, "svc1", "C:\\Services\\web", "home.example.web", "service")
            .unwrap();

        insert_binding(&conn, "b1", "p1", "svc1", "home.example.web").unwrap();
        assert!(
            insert_binding(&conn, "b2", "p1", "svc1", "home.example.web").is_err(),
            "duplicate (plugin, service) binding must be rejected"
        );
        // both directions are indexed by registration UUID (doc/02 §13.1)
        assert!(
            index_exists(&conn, "ux_service_bindings_pair"),
            "missing plugin-side binding index"
        );
        assert!(
            index_exists(&conn, "ix_service_bindings_service"),
            "missing service-side binding index"
        );

        // forward: bindings declared by the plugin
        let mut stmt = conn
            .prepare(
                "SELECT service_registration_id FROM service_bindings
                 WHERE plugin_registration_id = 'p1'",
            )
            .unwrap();
        let forward: Vec<String> = stmt
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(forward, vec!["svc1".to_string()]);

        // reverse: plugins bound to this service (shared-stop confirmation)
        let mut stmt = conn
            .prepare(
                "SELECT plugin_registration_id FROM service_bindings
                 WHERE service_registration_id = 'svc1'",
            )
            .unwrap();
        let reverse: Vec<String> = stmt
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(reverse, vec!["p1".to_string()]);

        // removing the service unbinds both directions (doc/02 §6.11)
        conn.execute("DELETE FROM registered_scripts WHERE id = 'svc1'", [])
            .unwrap();
        let remaining: i64 = conn
            .query_row("SELECT COUNT(*) FROM service_bindings", [], |row| row.get(0))
            .unwrap();
        assert_eq!(remaining, 0, "service removal must unbind both directions");
    }

    // -- session trigger source (doc/02 §6.5/§13.1, doc/03 §7.1) -----------

    #[test]
    fn service_session_trigger_source_and_caller() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script_kind(&conn, "s1", "C:\\Scripts\\web", "home.example.web", "service").unwrap();
        insert_service_def(&conn, "d1", "s1").unwrap();
        insert_chain(&conn, "c1", "d1").unwrap();

        let cols = table_columns(&conn, "service_sessions");
        assert!(
            has_column(&cols, "trigger_type"),
            "service_sessions.trigger_type must exist (doc/02 §13.1)"
        );
        assert!(
            has_column(&cols, "caller_id"),
            "service_sessions.caller_id must exist (doc/02 §13.1)"
        );

        let sources = [
            ("manual", None),
            ("auto-start", None),
            ("restart", None),
            ("api", Some("caller_019ac200")),
            ("mcp", Some("caller_019ac200")),
            ("plugin", Some("home.example.media-studio")),
        ];
        for (i, (trigger_type, caller)) in sources.iter().enumerate() {
            insert_session_source(
                &conn,
                &format!("x{i}"),
                "d1",
                Some("c1"),
                "stopped",
                trigger_type,
                *caller,
            )
            .unwrap_or_else(|e| panic!("trigger source {trigger_type} must be accepted: {e}"));
        }
        assert!(
            insert_session_source(&conn, "xbad", "d1", Some("c1"), "stopped", "auto_start", None)
                .is_err(),
            "bogus trigger source must be rejected"
        );
        // caller identity round-trips for external/plugin sources
        let caller: String = conn
            .query_row(
                "SELECT caller_id FROM service_sessions WHERE trigger_type = 'plugin'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(caller, "home.example.media-studio");
        // host-owned sessions carry no caller
        let no_caller: Option<String> = conn
            .query_row(
                "SELECT caller_id FROM service_sessions WHERE trigger_type = 'manual'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(no_caller, None);
    }

    // -- registration package generation / authorization metadata
    //    (doc/02 §13.1 v1.3, doc/03 §30.2/§30.3) --------------------------

    #[test]
    fn registered_scripts_package_generation_metadata() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();

        let cols = table_columns(&conn, "registered_scripts");
        for col in [
            "package_generation",
            "package_fingerprint",
            "negotiation_summary",
            "authorization_revision",
            "kv_version",
        ] {
            assert!(
                has_column(&cols, col),
                "registered_scripts.{col} must exist (doc/02 §13.1 v1.3)"
            );
        }

        conn.execute(
            "UPDATE registered_scripts
             SET package_generation = 3,
                 package_fingerprint = 'sha256:0123',
                 negotiation_summary = '{\"protocolVersion\":\"1.2\",\"accepted\":true}',
                 authorization_revision = 7,
                 kv_version = 2
             WHERE id = 's1'",
            [],
        )
        .unwrap();
        let (gen, fp, neg, auth, kv): (i64, String, String, i64, i64) = conn
            .query_row(
                "SELECT package_generation, package_fingerprint, negotiation_summary,
                        authorization_revision, kv_version
                 FROM registered_scripts WHERE id = 's1'",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!((gen, fp, auth, kv), (3, "sha256:0123".to_string(), 7, 2));
        assert!(neg.contains("1.2"), "negotiation digest must round-trip");

        // negotiation summary must stay valid JSON
        assert!(
            conn.execute(
                "UPDATE registered_scripts SET negotiation_summary = 'not-json' WHERE id = 's1'",
                [],
            )
            .is_err(),
            "non-JSON negotiation summary must be rejected"
        );
        // KV structure version is bounded to 1..65535 (doc/03 §30.3)
        assert!(
            conn.execute(
                "UPDATE registered_scripts SET kv_version = 0 WHERE id = 's1'",
                [],
            )
            .is_err(),
            "kv_version 0 must be rejected"
        );
        assert!(
            conn.execute(
                "UPDATE registered_scripts SET kv_version = 65536 WHERE id = 's1'",
                [],
            )
            .is_err(),
            "kv_version 65536 must be rejected"
        );
        conn.execute(
            "UPDATE registered_scripts SET kv_version = 65535 WHERE id = 's1'",
            [],
        )
        .unwrap();
        // generation / authorization revision never go negative
        assert!(
            conn.execute(
                "UPDATE registered_scripts SET package_generation = -1 WHERE id = 's1'",
                [],
            )
            .is_err(),
            "negative package generation must be rejected"
        );
        assert!(
            conn.execute(
                "UPDATE registered_scripts SET authorization_revision = -1 WHERE id = 's1'",
                [],
            )
            .is_err(),
            "negative authorization revision must be rejected"
        );
    }

    // -- artifacts: run attribution + result truncation bits
    //    (doc/02 §13.1 v1.3, doc/03 §28.4) ---------------------------------

    #[test]
    fn artifacts_run_attribution_and_truncation_bits() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        insert_task(&conn, "t1", "s1").unwrap();
        insert_run(&conn, "s1", "e1", "r1", "a1").unwrap();

        let artifact_cols = table_columns(&conn, "artifacts");
        for col in ["run_id", "description", "available", "truncated"] {
            assert!(
                has_column(&artifact_cols, col),
                "artifacts.{col} must exist (doc/02 §13.1 v1.3)"
            );
        }
        let attempt_cols = table_columns(&conn, "attempts");
        assert!(
            has_column(&attempt_cols, "results_truncated"),
            "attempts.results_truncated must exist (doc/02 §13.1: 持久化各类结果截断位)"
        );

        conn.execute(
            "INSERT INTO artifacts
                 (id, execution_id, run_id, kind, path, label, description,
                  available, truncated, created_at)
             VALUES ('art1', 'e1', 'a1', 'file', 'C:\\out\\report.pdf',
                     'report', 'weekly report', 1, 0, ?1)",
            [TS],
        )
        .unwrap();
        assert!(
            conn.execute(
                "INSERT INTO artifacts
                     (id, execution_id, run_id, kind, path, created_at)
                 VALUES ('art2', 'e1', 'no-such-run', 'file', 'C:\\out\\x.bin', ?1)",
                [TS],
            )
            .is_err(),
            "artifact with unknown run_id must be rejected"
        );
        // truncation / availability bits are 0/1 only
        assert!(
            conn.execute("UPDATE artifacts SET truncated = 2 WHERE id = 'art1'", [])
                .is_err(),
            "truncated must be a 0/1 bit"
        );
        assert!(
            conn.execute("UPDATE artifacts SET available = 3 WHERE id = 'art1'", [])
                .is_err(),
            "available must be a 0/1 bit"
        );
        conn.execute("UPDATE attempts SET results_truncated = 1 WHERE id = 'a1'", [])
            .unwrap();
        assert!(
            conn.execute(
                "UPDATE attempts SET results_truncated = 2 WHERE id = 'a1'",
                []
            )
            .is_err(),
            "results_truncated must be a 0/1 bit"
        );
        // deleting the run clears the attribution but keeps the artifact row
        conn.execute("DELETE FROM attempts WHERE id = 'a1'", []).unwrap();
        let run: Option<String> = conn
            .query_row("SELECT run_id FROM artifacts WHERE id = 'art1'", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(run, None, "run attribution must be cleared with the run");
        let kept: i64 = conn
            .query_row("SELECT COUNT(*) FROM artifacts", [], |row| row.get(0))
            .unwrap();
        assert_eq!(kept, 1, "artifact history must survive its run");
    }

    // -- executions ↔ requests link (doc/02 §13.1: request_id 非空唯一) ----

    #[test]
    fn execution_request_link_is_non_null_unique() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        insert_task(&conn, "t1", "s1").unwrap();
        insert_request(&conn, "r1", "s1", "started", None).unwrap();

        assert!(
            conn.execute(
                "INSERT INTO executions (id, task_id, state, created_at, updated_at)
                 VALUES ('e-noreq', 't1', 'starting', ?1, ?1)",
                [TS],
            )
            .is_err(),
            "execution without request_id must be rejected (NOT NULL)"
        );
        assert!(
            conn.execute(
                "INSERT INTO executions (id, task_id, request_id, state, created_at, updated_at)
                 VALUES ('e-ghost', 't1', 'no-such-request', 'starting', ?1, ?1)",
                [TS],
            )
            .is_err(),
            "execution with unknown request_id must be rejected (FK)"
        );
        conn.execute(
            "INSERT INTO executions (id, task_id, request_id, state, created_at, updated_at)
             VALUES ('e1', 't1', 'r1', 'starting', ?1, ?1)",
            [TS],
        )
        .unwrap();
        assert!(
            conn.execute(
                "INSERT INTO executions (id, task_id, request_id, state, created_at, updated_at)
                 VALUES ('e2', 't1', 'r1', 'starting', ?1, ?1)",
                [TS],
            )
            .is_err(),
            "one request must map to at most one execution (UNIQUE)"
        );
        // reverse link: exactly one execution, set when it is scheduled
        conn.execute(
            "UPDATE task_requests SET execution_id = 'e1' WHERE id = 'r1'",
            [],
        )
        .unwrap();
        assert!(
            conn.execute(
                "UPDATE task_requests SET execution_id = 'e1' WHERE id = 'r1'",
                []
            )
            .is_ok(),
            "relinking the same execution is idempotent"
        );
        let (rid, eid): (String, Option<String>) = conn
            .query_row(
                "SELECT r.id, r.execution_id
                 FROM task_requests r
                 JOIN executions e ON e.request_id = r.id
                 WHERE e.id = 'e1'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((rid.as_str(), eid.as_deref()), ("r1", Some("e1")));
    }

    // -- startup integrity: init rollback, reopen idempotency, FK check ----

    #[test]
    fn initialization_failure_leaves_no_partial_schema() {
        let dir = std::env::temp_dir().join(format!("pm-initfail-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        // a broken initial schema: valid statements followed by garbage
        std::fs::write(
            dir.join("0001_initial_schema.sql"),
            "CREATE TABLE IF NOT EXISTS half_done (x);\n\
             INSERT INTO half_done VALUES (1);\n\
             THIS IS NOT VALID SQL;",
        )
        .unwrap();

        let conn = Connection::open_in_memory().unwrap();
        configure_pragmas(&conn, false).unwrap();
        let err = migrate(&conn, &dir).unwrap_err();
        assert!(
            matches!(&err, DbError::Migration { version, .. } if version == "0001_initial_schema"),
            "expected Migration{{0001_initial_schema}}, got {err:?}"
        );
        assert!(
            !table_exists(&conn, "half_done"),
            "failed initialization must roll back every statement"
        );
        assert!(
            !table_exists(&conn, "registered_scripts"),
            "a failed initial schema must leave no partial tables"
        );
        assert!(
            !table_exists(&conn, "task_requests"),
            "a failed initial schema must leave no partial tables"
        );
        let recorded: i64 = conn
            .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| row.get(0))
            .unwrap();
        assert_eq!(recorded, 0, "failed initialization must not record a version");
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reopen_is_idempotent_for_v13_schema() {
        let dir = std::env::temp_dir().join(format!("pm-reopen-{}", uuid::Uuid::new_v4()));
        let path = dir.join("data").join("app.db");
        {
            let db = Database::open_file(&path).unwrap();
            let conn = db.lock().unwrap();
            for name in ["task_requests", "request_dedup", "service_bindings"] {
                assert!(table_exists(&conn, name), "first open must create {name}");
            }
            assert!(
                !table_exists(&conn, "task_queue_markers"),
                "first open must not create the retired queue table"
            );
            assert!(
                index_exists(&conn, "ux_task_requests_queued"),
                "first open must create the queue partial unique index"
            );
        } // close before reopening
        let db = Database::open_file(&path).unwrap();
        {
            let conn = db.lock().unwrap();
            let count: i64 = conn
                .query_row("SELECT COUNT(*) FROM schema_migrations", [], |row| row.get(0))
                .unwrap();
            assert_eq!(count, 1, "reopen must not replay the migration");
            for name in ["task_requests", "request_dedup", "service_bindings"] {
                assert!(table_exists(&conn, name), "reopen must keep {name}");
            }
        }
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn foreign_key_check_clean_on_full_graph() {
        let db = db();
        let conn = db.lock().unwrap();
        // registrations
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        insert_script_kind(&conn, "s2", "C:\\Scripts\\web", "home.example.web", "service")
            .unwrap();
        insert_script(&conn, "s3", "C:\\Plugins\\media", "home.example.media-studio").unwrap();
        // task side
        insert_task(&conn, "t1", "s1").unwrap();
        insert_schedule(&conn, "sc1", "t1").unwrap();
        insert_run(&conn, "s1", "e1", "r1", "a1").unwrap();
        insert_dedup(
            &conn,
            "d1",
            "external_caller",
            "caller_1",
            "s1",
            "key-1",
            "hmac-1",
            "r1",
            "2026-11-02T00:00:00.000Z",
        )
        .unwrap();
        // service side
        insert_service_def(&conn, "sd1", "s2").unwrap();
        insert_chain(&conn, "c1", "sd1").unwrap();
        insert_session(&conn, "x1", "sd1", Some("c1"), "stopped").unwrap();
        insert_binding(&conn, "b1", "s3", "s2", "home.example.web").unwrap();
        // event / artifact side
        conn.execute(
            "INSERT INTO structured_events
                 (execution_id, event_type, payload_json, seq, created_at)
             VALUES ('e1', 'status', '{}', 1, ?1)",
            [TS],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO artifacts
                 (id, execution_id, run_id, kind, path, created_at)
             VALUES ('art1', 'e1', 'a1', 'file', 'C:\\out\\r.pdf', ?1)",
            [TS],
        )
        .unwrap();
        // non-FK tables
        conn.execute(
            "INSERT INTO activities (entity_type, entity_id, kind, message, created_at)
             VALUES ('task', 't1', 'started', 'ok', ?1)",
            [TS],
        )
        .unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO settings (key, value_json) VALUES ('theme', '\"system\"')",
            [],
        )
        .unwrap();

        let mut stmt = conn.prepare("PRAGMA foreign_key_check").unwrap();
        let violations: Vec<String> = stmt
            .query_map([], |row| {
                let table: String = row.get(0)?;
                let parent: String = row.get(2)?;
                Ok(format!("{table} -> {parent}"))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(
            violations.is_empty(),
            "PRAGMA foreign_key_check must return no rows, got: {violations:?}"
        );
    }

    fn wait_events(
        events: &Arc<Mutex<Vec<InvalidationEvent>>>,
        expected: usize,
        timeout: std::time::Duration,
    ) -> Vec<InvalidationEvent> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let snapshot = events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            if snapshot.len() >= expected || std::time::Instant::now() >= deadline {
                return snapshot;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn post_commit_hook_emits_incremented_revision_and_global_scope() {
        let db = db();
        let events: Arc<Mutex<Vec<InvalidationEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&events);
        assert!(db.set_invalidation_sink(Arc::new(move |event| {
            captured
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(event);
        })));

        db.with_write_txn(|_tx| Ok::<_, DbError>(())).unwrap();

        let events = wait_events(&events, 1, std::time::Duration::from_secs(2));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].revision, 1);
        assert_eq!(events[0].scopes, vec!["global".to_string()]);
        assert_eq!(db.current_revision().unwrap(), 1);
    }

    #[test]
    fn rolled_back_transaction_does_not_emit_invalidation() {
        let db = db();
        let events: Arc<Mutex<Vec<InvalidationEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&events);
        assert!(db.set_invalidation_sink(Arc::new(move |event| {
            captured
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(event);
        })));

        let result = db.with_write_txn(|_tx| Err::<(), _>(DbError::Msg("nope".to_string())));
        assert!(result.is_err());

        std::thread::sleep(std::time::Duration::from_millis(150));
        let events = events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        assert!(events.is_empty(), "rollback must not emit: {events:?}");
        assert_eq!(db.current_revision().unwrap(), 0);
    }

    #[test]
    fn invalidation_sink_runs_after_connection_lock_is_released() {
        let db = Arc::new(db());
        let weak = Arc::downgrade(&db);
        let observed: Arc<Mutex<Vec<_>>> = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&observed);
        assert!(db.set_invalidation_sink(Arc::new(move |event| {
            // Re-locking the same Database from inside the sink would deadlock
            // if the hook ran while the write transaction still held the
            // connection mutex.
            let revision = match weak.upgrade() {
                Some(db) => db.current_revision().map_err(|error| error.to_string()),
                None => Err("database dropped".to_string()),
            };
            captured
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((event, revision));
        })));

        db.with_write_txn(|_tx| Ok::<_, DbError>(())).unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let snapshot = observed
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone();
            if let Some((event, revision)) = snapshot.first() {
                assert_eq!(event.revision, 1);
                assert_eq!(revision, &Ok(1));
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "sink did not observe the commit outside the lock"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn rapid_commits_coalesce_into_single_invalidation_with_latest_revision() {
        let db = db();
        let events: Arc<Mutex<Vec<InvalidationEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&events);
        assert!(db.set_invalidation_sink_with_window(
            Arc::new(move |event| {
                captured
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(event);
            }),
            std::time::Duration::from_millis(80),
        ));

        for _ in 0..3 {
            db.with_write_txn(|_tx| Ok::<_, DbError>(())).unwrap();
        }

        let emitted = wait_events(&events, 1, std::time::Duration::from_secs(2));
        assert_eq!(emitted.len(), 1, "coalesced within window: {emitted:?}");
        assert_eq!(emitted[0].revision, 3);
        assert_eq!(emitted[0].scopes, vec!["global".to_string()]);

        // The window drains completely: no stale duplicate event follows.
        std::thread::sleep(std::time::Duration::from_millis(200));
        let emitted = events
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        assert_eq!(emitted.len(), 1, "no trailing duplicate: {emitted:?}");
    }
}

// Plan 0.6 suite (settings defaults, policy columns, restricted read-only
// query API) — split into its own file under `db/`; still part of
// `infrastructure::db` so the same cargo test filter covers both.
#[cfg(test)]
#[path = "db/settings_tests.rs"]
mod settings_tests;
