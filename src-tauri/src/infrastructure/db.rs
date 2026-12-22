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
//!
//! The database stores log paths and summaries only — never log or
//! artifact file contents.
#![allow(dead_code)]

use rusqlite::{Connection, Transaction, TransactionBehavior};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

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

/// Application database handle: one SQLite connection behind a mutex.
pub struct Database {
    conn: Mutex<Connection>,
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
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// [`Self::open_file`] with an explicit migrations **directory**
    /// (dev/tests — the directory must exist at runtime).
    pub fn open_file_with_migrations(path: &Path, migrations_dir: &Path) -> Result<Self, DbError> {
        let conn = open_file_connection(path)?;
        migrate(&conn, migrations_dir)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// In-memory database (tests): PRAGMAs + **embedded** migrations, no WAL.
    pub fn open_in_memory() -> Result<Self, DbError> {
        let conn = open_memory_connection()?;
        migrate_embedded(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// [`Self::open_in_memory`] with an explicit migrations directory.
    pub fn open_in_memory_with_migrations(migrations_dir: &Path) -> Result<Self, DbError> {
        let conn = open_memory_connection()?;
        migrate(&conn, migrations_dir)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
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
    pub fn with_write_txn<F, T>(&self, f: F) -> Result<T, DbError>
    where
        F: FnOnce(&Transaction<'_>) -> Result<T, DbError>,
    {
        self.with_write_txn_inner(|tx| {
            let value = f(tx)?;
            bump_revision(tx)?;
            Ok(value)
        })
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
    use crate::domain::service_state::ServiceState;
    use crate::domain::types::{AttemptState, ExecutionState, OverlapPolicy};
    use rusqlite::params;
    use serde::Serialize;
    use std::collections::HashSet;

    const TS: &str = "2026-01-01T00:00:00.000Z";

    /// All 15 tables required by doc/02 §13.1 + read_model_revisions.
    const ALL_TABLES: [&str; 15] = [
        "schema_migrations",
        "registered_scripts",
        "task_definitions",
        "schedules",
        "task_queue_markers",
        "service_definitions",
        "executions",
        "attempts",
        "service_sessions",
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
        schedule_id: Option<&str>,
        trigger: &str,
        scheduled_at: Option<&str>,
        state: &str,
    ) -> Result<(), DbError> {
        conn.execute(
            "INSERT INTO executions
                 (id, task_id, schedule_id, trigger, scheduled_at_utc, state,
                  created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            params![id, task_id, schedule_id, trigger, scheduled_at, state, TS],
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
                 (id, service_id, recovery_chain_id, trigger, state, created_at, updated_at)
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
    fn all_fifteen_tables_exist_with_path_only_columns() {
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
    fn schedule_occurrence_dedup_key_unique() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        insert_task(&conn, "t1", "s1").unwrap();
        insert_schedule(&conn, "sc1", "t1").unwrap();

        let at = "2026-11-12T04:00:00Z";
        insert_execution(&conn, "e1", "t1", Some("sc1"), "schedule", Some(at), "starting")
            .unwrap();
        let dup = insert_execution(&conn, "e2", "t1", Some("sc1"), "schedule", Some(at), "starting");
        assert!(
            dup.is_err(),
            "duplicate (schedule_id, scheduled_at_utc) must be rejected"
        );
        // different occurrence is fine
        insert_execution(
            &conn,
            "e3",
            "t1",
            Some("sc1"),
            "schedule",
            Some("2026-11-13T04:00:00Z"),
            "starting",
        )
        .unwrap();
        // manual executions carry NULL in both columns — multiple allowed
        insert_execution(&conn, "e4", "t1", None, "manual", None, "starting").unwrap();
        insert_execution(&conn, "e5", "t1", None, "manual", None, "starting").unwrap();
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
            ExecutionState::Skipped,
            ExecutionState::Interrupted,
        ];
        let db = db();
        let conn = db.lock().unwrap();
        let expected = serde_strings(&all);
        assert_eq!(check_in_values(&conn, "executions", "state"), expected);
        // every domain variant is accepted by the DB
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        insert_task(&conn, "t1", "s1").unwrap();
        for (i, state) in expected.iter().enumerate() {
            insert_execution(
                &conn,
                &format!("e{i}"),
                "t1",
                None,
                "manual",
                None,
                state,
            )
            .unwrap_or_else(|e| panic!("state {state} must be accepted: {e}"));
        }
        // an unknown state string is rejected
        let bad = insert_execution(&conn, "ebad", "t1", None, "manual", None, "exploded");
        assert!(bad.is_err(), "bogus execution state must be rejected");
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
        insert_execution(&conn, "e1", "t1", None, "manual", None, "running").unwrap();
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
        let bad = insert_script_kind(&conn, "s3", "C:\\Scripts\\job", "home.example.job", "job");
        assert!(bad.is_err(), "bogus registration kind must be rejected");
    }

    // -- foreign keys --------------------------------------------------------

    #[test]
    fn fk_rejects_execution_with_unknown_task() {
        let db = db();
        let conn = db.lock().unwrap();
        let fk: i64 = conn.query_row("PRAGMA foreign_keys", [], |row| row.get(0)).unwrap();
        assert_eq!(fk, 1);
        let bad = insert_execution(&conn, "e1", "no-such-task", None, "manual", None, "starting");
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
        insert_execution(&conn, "e1", "t1", None, "manual", None, "running").unwrap();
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
                "INSERT INTO settings (key, value_json) VALUES ('theme', ?1)",
                ["\"dark\""],
            )?;
            Err(DbError::Msg("boom".into()))
        });
        assert!(res.is_err());
        let conn = db.lock().unwrap();
        let settings: i64 = conn
            .query_row("SELECT COUNT(*) FROM settings", [], |row| row.get(0))
            .unwrap();
        assert_eq!(settings, 0, "settings insert must be rolled back");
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
            "ix_activities_created_at",
            "ix_executions_task_started",
            "ix_artifacts_execution",
            "ux_executions_schedule_occurrence",
            "ix_attempts_state",
            "ix_service_sessions_service",
        ] {
            assert!(index_exists(&conn, name), "missing index {name}");
        }
    }

    #[test]
    fn attempt_no_unique_per_execution() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        insert_task(&conn, "t1", "s1").unwrap();
        insert_execution(&conn, "e1", "t1", None, "manual", None, "running").unwrap();
        insert_attempt(&conn, "a1", "e1", 1, "created").unwrap();
        let dup = insert_attempt(&conn, "a2", "e1", 1, "created");
        assert!(dup.is_err(), "duplicate attempt_no per execution must be rejected");
        insert_attempt(&conn, "a3", "e1", 2, "created").unwrap();
    }

    #[test]
    fn queue_marker_one_per_task() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        insert_task(&conn, "t1", "s1").unwrap();
        conn.execute(
            "INSERT INTO task_queue_markers (task_id, created_at) VALUES ('t1', ?1)",
            [TS],
        )
        .unwrap();
        let dup = conn.execute(
            "INSERT INTO task_queue_markers (task_id, created_at) VALUES ('t1', ?1)",
            [TS],
        );
        assert!(dup.is_err(), "second queue marker for one task must be rejected");
    }

    #[test]
    fn structured_events_owner_seq_and_payload_cap() {
        let db = db();
        let conn = db.lock().unwrap();
        insert_script(&conn, "s1", "C:\\Scripts\\backup", "home.example.backup").unwrap();
        insert_task(&conn, "t1", "s1").unwrap();
        insert_execution(&conn, "e1", "t1", None, "manual", None, "running").unwrap();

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
}
