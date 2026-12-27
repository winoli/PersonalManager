//! Plan 0.6 — first-start settings (theme / preferred themes / density),
//! task & service policy columns and the restricted read-only query entry
//! point (doc/02 §13.1, doc/01 §6.2/§6.3, doc/04 §3/§15).
//!
//! Split out of `db.rs` to keep that file readable; the tests still live
//! under `infrastructure::db::` so
//! `cargo test --manifest-path src-tauri/Cargo.toml infrastructure::db::`
//! runs them together with the rest of the storage suite.

use super::*;
use rusqlite::params;

const TS: &str = "2026-01-01T00:00:00.000Z";

fn db() -> Database {
    Database::open_in_memory().expect("in-memory database with migrations")
}

/// One live registration row (`kind` = `task` | `service`).
fn insert_script(conn: &Connection, id: &str, kind: &str) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO registered_scripts
             (id, path, manifest_id, name, kind, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?1, ?4, ?5, ?5)",
        params![id, format!("C:\\Scripts\\{id}"), format!("home.example.{id}"), kind, TS],
    )?;
    Ok(())
}

/// Write a settings row through the generic KV surface (the schema-level
/// CHECK constraints apply to every writer, including config import).
fn set_setting(conn: &Connection, key: &str, value_json: &str) -> Result<(), DbError> {
    conn.execute(
        "INSERT INTO settings (key, value_json) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
        params![key, value_json],
    )?;
    Ok(())
}

// -- first-start settings defaults (doc/02 §13.1, doc/04 §3/§15) -----------

#[test]
fn fresh_database_seeds_theme_and_density_defaults() {
    let db = db();
    let conn = db.lock().unwrap();
    let defaults: std::collections::BTreeMap<String, String> = conn
        .prepare("SELECT key, value_json FROM settings")
        .expect("settings table")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("map settings")
        .collect::<Result<_, _>>()
        .expect("settings rows");
    assert_eq!(
        defaults.len(),
        4,
        "exactly the four first-start defaults must be seeded: {defaults:?}"
    );
    assert_eq!(defaults["theme"], r#""system""#, "主题首启缺省 system");
    assert_eq!(
        defaults["preferred_light_theme"],
        r#""notion-linear""#,
        "浅色模式首选主题缺省 notion-linear"
    );
    assert_eq!(
        defaults["preferred_dark_theme"],
        r#""cyberpunk-2077""#,
        "深色模式首选主题缺省 cyberpunk-2077"
    );
    assert_eq!(defaults["density"], r#""comfortable""#, "界面密度缺省 comfortable");
}

#[test]
fn settings_theme_and_density_legal_values_and_legacy_conversion_boundary() {
    let db = db();
    let conn = db.lock().unwrap();

    // density: comfortable | compact (doc/02 §13.1, doc/04 §15.1)
    set_setting(&conn, "density", r#""compact""#).expect("compact density");
    assert!(
        set_setting(&conn, "density", r#""spacious""#).is_err(),
        "unknown density must be rejected"
    );
    set_setting(&conn, "density", r#""comfortable""#).expect("comfortable density");

    // theme: system | built-in pair | plugin:<manifestId>:<themeId>
    for theme in [
        r#""system""#,
        r#""notion-linear""#,
        r#""cyberpunk-2077""#,
        r#""plugin:home.example.media-studio:neon""#,
    ] {
        set_setting(&conn, "theme", theme).unwrap_or_else(|e| panic!("theme {theme} must be accepted: {e}"));
    }
    // The legacy prototype value is converted during config import only
    // (plan 4.1 keeps that conversion); the database never stores it.
    assert!(
        set_setting(&conn, "theme", r#""tokyo-night""#).is_err(),
        "legacy tokyo-night must not reach storage before conversion"
    );
    assert!(
        set_setting(&conn, "theme", r#""dark""#).is_err(),
        "unknown theme must be rejected"
    );
    assert!(
        set_setting(&conn, "theme", "system").is_err(),
        "theme value must be JSON-encoded"
    );
    set_setting(&conn, "theme", r#""system""#).expect("restore theme default");

    // preferred light/dark themes share the theme value space minus `system`
    set_setting(&conn, "preferred_light_theme", r#""cyberpunk-2077""#).expect("light preference");
    set_setting(&conn, "preferred_dark_theme", r#""plugin:home.example.media-studio:neon""#)
        .expect("dark preference");
    assert!(
        set_setting(&conn, "preferred_light_theme", r#""system""#).is_err(),
        "preferred themes must resolve to a concrete built-in or plugin theme"
    );
    assert!(
        set_setting(&conn, "preferred_dark_theme", r#""tokyo-night""#).is_err(),
        "legacy values must not be stored as preferred themes either"
    );

    // the table stays a generic JSON KV store for every other key
    set_setting(&conn, "logRetentionDays", "30").expect("generic JSON KV value");
    assert!(
        set_setting(&conn, "broken", "{not json").is_err(),
        "value_json must stay valid JSON for every key"
    );
}

// -- max_parallel_executions (doc/01 §6.2) ---------------------------------

#[test]
fn task_max_parallel_executions_is_integer_1_to_16_default_4() {
    let db = db();
    let conn = db.lock().unwrap();
    insert_script(&conn, "s1", "task").expect("registration");

    // default row: the column is not written at all
    conn.execute(
        "INSERT INTO task_definitions
             (id, registration_id, display_name, created_at, updated_at)
         VALUES ('t-default', 's1', 't-default', ?1, ?1)",
        [TS],
    )
    .expect("task with default policy");
    let default: i64 = conn
        .query_row(
            "SELECT max_parallel_executions FROM task_definitions WHERE id = 't-default'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(default, 4, "maxParallelExecutions 缺省 4 (doc/01 §6.2)");

    let insert = |id: &str, max_parallel: i64| -> Result<(), DbError> {
        conn.execute(
            "INSERT INTO task_definitions
                 (id, registration_id, display_name, max_parallel_executions,
                  created_at, updated_at)
             VALUES (?1, 's1', ?1, ?2, ?3, ?3)",
            params![id, max_parallel, TS],
        )?;
        Ok(())
    };
    insert("t-min", 1).expect("1 must be accepted");
    insert("t-max", 16).expect("16 must be accepted");
    assert!(insert("t-zero", 0).is_err(), "0 must be rejected (1..16)");
    assert!(insert("t-17", 17).is_err(), "17 must be rejected (1..16)");
    assert!(insert("t-neg", -1).is_err(), "negative must be rejected");

    // the column must hold a plain INTEGER: a fractional or non-numeric
    // value is rejected by the typeof part of the CHECK (SQLite's INTEGER
    // affinity still normalises the numeric string '4' to the integer 4)
    assert!(
        conn.execute(
            "UPDATE task_definitions SET max_parallel_executions = 4.5 WHERE id = 't-default'",
            [],
        )
        .is_err(),
        "max_parallel_executions must be an integer"
    );
    assert!(
        conn.execute(
            "UPDATE task_definitions SET max_parallel_executions = 'many' WHERE id = 't-default'",
            [],
        )
        .is_err(),
        "max_parallel_executions must not accept text"
    );
    conn.execute(
        "UPDATE task_definitions SET max_parallel_executions = '8' WHERE id = 't-default'",
        [],
    )
    .expect("numeric text is normalised to an integer by SQLite affinity");
    let normalized: i64 = conn
        .query_row(
            "SELECT max_parallel_executions FROM task_definitions WHERE id = 't-default'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(normalized, 8, "the stored value must be an integer");
}

// -- auto_restart_enabled (doc/01 §6.3) ------------------------------------

#[test]
fn service_auto_restart_defaults_off_and_is_independent_of_max_restarts() {
    let db = db();
    let conn = db.lock().unwrap();
    insert_script(&conn, "s1", "service").expect("registration");

    conn.execute(
        "INSERT INTO service_definitions
             (id, registration_id, display_name, created_at, updated_at)
         VALUES ('d-default', 's1', 'd-default', ?1, ?1)",
        [TS],
    )
    .expect("service with default policy");
    let (auto_restart, max_restarts): (i64, i64) = conn
        .query_row(
            "SELECT auto_restart_enabled, max_restarts
             FROM service_definitions WHERE id = 'd-default'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(auto_restart, 0, "可选自动重启默认关闭 (doc/01 §6.3)");
    assert_eq!(max_restarts, 3, "max_restarts default stays 3 (doc/01 §11)");

    // turning auto-restart on must not touch the restart budget …
    conn.execute(
        "UPDATE service_definitions SET auto_restart_enabled = 1 WHERE id = 'd-default'",
        [],
    )
    .expect("enable auto restart");
    let (auto_restart, max_restarts): (i64, i64) = conn
        .query_row(
            "SELECT auto_restart_enabled, max_restarts
             FROM service_definitions WHERE id = 'd-default'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!((auto_restart, max_restarts), (1, 3), "independent columns");

    // … and changing the budget must not flip the switch: a service may keep
    // auto-restart enabled with a budget of 0 (doc/01 §6.3: 关闭自动重启时 …
    // 开启时 … 仅在已使用数量小于上限时) or disabled with a budget of 10
    conn.execute(
        "UPDATE service_definitions SET max_restarts = 0 WHERE id = 'd-default'",
        [],
    )
    .expect("zero restart budget with auto-restart on");
    let (auto_restart, max_restarts): (i64, i64) = conn
        .query_row(
            "SELECT auto_restart_enabled, max_restarts
             FROM service_definitions WHERE id = 'd-default'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        (auto_restart, max_restarts),
        (1, 0),
        "auto_restart_enabled and max_restarts must stay independent"
    );
    conn.execute(
        "UPDATE service_definitions SET max_restarts = 10, auto_restart_enabled = 0
         WHERE id = 'd-default'",
        [],
    )
    .expect("budget 10 with auto-restart off");

    // the switch is a 0/1 bit
    assert!(
        conn.execute(
            "UPDATE service_definitions SET auto_restart_enabled = 2 WHERE id = 'd-default'",
            [],
        )
        .is_err(),
        "auto_restart_enabled must be a 0/1 bit"
    );
    assert!(
        conn.execute(
            "UPDATE service_definitions SET auto_restart_enabled = -1 WHERE id = 'd-default'",
            [],
        )
        .is_err(),
        "auto_restart_enabled must be a 0/1 bit"
    );

    // every fresh service row starts with the switch off, whatever the budget
    conn.execute(
        "INSERT INTO service_definitions
             (id, registration_id, display_name, max_restarts, created_at, updated_at)
         VALUES ('d-budget0', 's1', 'd-budget0', 0, ?1, ?1)",
        [TS],
    )
    .expect("service with budget 0");
    let off: i64 = conn
        .query_row(
            "SELECT auto_restart_enabled FROM service_definitions WHERE id = 'd-budget0'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(off, 0, "a zero budget must not imply auto-restart");
}

// -- restricted read-only query API (plan 0.6: 不递增 revision 的受限入口) --

#[test]
fn read_api_returns_json_rows_and_never_bumps_revision() {
    let db = db();
    assert_eq!(db.current_revision().unwrap(), 0, "no writes yet");

    let rows = db
        .read_json("SELECT key, value_json FROM settings ORDER BY key", &[])
        .expect("plain SELECT must be allowed");
    assert_eq!(rows.len(), 4, "the seeded defaults must be readable");
    assert_eq!(rows[0].get("key").and_then(|v| v.as_str()), Some("density"));
    assert_eq!(
        rows[0].get("value_json").and_then(|v| v.as_str()),
        Some(r#""comfortable""#),
        "rows must arrive as JSON values"
    );

    // bound parameters — callers never interpolate values into SQL
    let rows = db
        .read_json("SELECT value_json FROM settings WHERE key = ?1", &[&"theme"])
        .expect("parameterised read");
    assert_eq!(rows.len(), 1);
    // the column stores the JSON text, so the string carries its quotes
    assert_eq!(
        rows[0].get("value_json").and_then(|v| v.as_str()),
        Some(r#""system""#)
    );
    assert!(db
        .read_json("SELECT value_json FROM settings WHERE key = ?1", &[&"nope"])
        .unwrap()
        .is_empty());

    // typed mapping: INTEGER → JSON number, NULL → null, TEXT → string
    let rows = db
        .read_json(
            "SELECT (SELECT revision FROM read_model_revisions WHERE id = 1) AS revision,
                    (SELECT value_json FROM settings WHERE key = 'density') AS density,
                    NULL AS null_value",
            &[],
        )
        .unwrap();
    assert_eq!(rows[0].get("revision"), Some(&serde_json::json!(0)));
    assert_eq!(
        rows[0].get("density").and_then(|v| v.as_str()),
        Some(r#""comfortable""#),
        "TEXT columns come back as strings (JSON text included)"
    );
    assert_eq!(rows[0].get("null_value"), Some(&serde_json::Value::Null));

    assert_eq!(
        db.current_revision().unwrap(),
        0,
        "a read must never increment the read-model revision"
    );
}

#[test]
fn read_api_rejects_writes_update_returning_pragma_changes_and_multi_statements() {
    let db = db();
    let reject = |sql: &str, why: &str| {
        let err = match db.read_json(sql, &[]) {
            Err(err) => err,
            Ok(rows) => panic!("{why} must be rejected, got {} row(s)", rows.len()),
        };
        assert!(
            matches!(&err, DbError::Msg(_)),
            "expected a validation Msg for {why}, got {err:?}"
        );
    };

    // writes — including the write-disguised-as-read RETURNING form
    reject(
        "UPDATE settings SET value_json = '\"system\"' WHERE key = 'theme' RETURNING key",
        "UPDATE … RETURNING",
    );
    reject("DELETE FROM settings", "DELETE");
    reject("INSERT INTO settings (key, value_json) VALUES ('x', '1')", "INSERT");
    reject("REPLACE INTO settings (key, value_json) VALUES ('x', '1')", "REPLACE");
    reject("CREATE TABLE evil (x)", "CREATE");
    reject("DROP TABLE settings", "DROP");
    reject("ALTER TABLE settings RENAME TO x", "ALTER");
    reject("WITH t AS (SELECT 1) DELETE FROM settings", "WITH … DELETE");
    reject("VACUUM", "VACUUM");
    reject("ATTACH DATABASE 'evil.db' AS evil", "ATTACH");
    reject("ANALYZE", "ANALYZE");

    // PRAGMA modifications (and anything not on the read-only allowlist)
    reject("PRAGMA journal_mode = WAL", "PRAGMA journal_mode write");
    reject("PRAGMA foreign_keys = OFF", "PRAGMA foreign_keys write");
    reject("PRAGMA writable_schema = 1", "PRAGMA writable_schema write");
    reject("PRAGMA user_version = 7", "PRAGMA user_version write");
    reject("PRAGMA optimize", "non-allowlisted PRAGMA");

    // more than one statement, and empty input
    reject("SELECT 1; DROP TABLE settings", "multi-statement");
    reject("SELECT 1 ;; SELECT 2", "two statements");
    reject("", "empty SQL");
    reject("   \n\t ", "blank SQL");

    // dangerous callables are not part of the read surface
    reject("SELECT load_extension('evil')", "load_extension");

    // nothing above reached the database …
    let conn = db.lock().unwrap();
    let settings: i64 = conn
        .query_row("SELECT COUNT(*) FROM settings", [], |row| row.get(0))
        .unwrap();
    assert_eq!(settings, 4, "rejected reads must not touch settings");
    drop(conn);
    assert_eq!(db.current_revision().unwrap(), 0, "rejected reads bump nothing");

    // … while a genuine read-only PRAGMA still works
    let rows = db
        .read_json("PRAGMA table_info(settings)", &[])
        .expect("read-only PRAGMA must be allowed");
    assert_eq!(
        rows.len(),
        2,
        "table_info must describe both settings columns: {rows:?}"
    );
    assert!(
        rows.iter().any(|r| r.get("name").and_then(|v| v.as_str()) == Some("value_json")),
        "table_info must list value_json"
    );
}

#[test]
fn read_api_treats_literals_comments_and_quoted_identifiers_as_data() {
    let db = db();

    // a ';', a keyword and a comment inside a string literal are data
    let rows = db
        .read_json("SELECT '; DROP TABLE settings; DELETE FROM settings --' AS payload", &[])
        .unwrap();
    assert_eq!(
        rows[0].get("payload").and_then(|v| v.as_str()),
        Some("; DROP TABLE settings; DELETE FROM settings --"),
        "the literal must round-trip unchanged"
    );

    // comments are ignored, never parsed as SQL
    let rows = db
        .read_json("SELECT 1 AS n -- ; DROP TABLE settings\n", &[])
        .unwrap();
    assert_eq!(rows[0].get("n"), Some(&serde_json::json!(1)));
    let rows = db
        .read_json("/* ; DROP TABLE settings */ SELECT 2 AS n", &[])
        .unwrap();
    assert_eq!(rows[0].get("n"), Some(&serde_json::json!(2)));

    // replace() is a read function — only the REPLACE *statement* is a write
    let rows = db
        .read_json("SELECT replace('abc', 'a', 'x') AS v", &[])
        .unwrap();
    assert_eq!(rows[0].get("v").and_then(|v| v.as_str()), Some("xbc"));

    // quoted identifiers may collide with keywords
    {
        let conn = db.lock().unwrap();
        conn.execute_batch("CREATE TABLE \"delete\" (\"insert\" TEXT);")
            .unwrap();
        conn.execute(
            "INSERT INTO \"delete\" (\"insert\") VALUES ('kept')",
            [],
        )
        .unwrap();
    }
    let rows = db
        .read_json("SELECT \"insert\" FROM \"delete\"", &[])
        .unwrap();
    assert_eq!(rows[0].get("insert").and_then(|v| v.as_str()), Some("kept"));

    // a trailing semicolon closes the single statement, it is not a second one
    let rows = db
        .read_json("SELECT key FROM settings ORDER BY key;", &[])
        .unwrap();
    assert_eq!(rows.len(), 4);
}

#[test]
fn read_failures_never_disturb_normal_writes() {
    let db = db();

    // runtime failure: the statement is well-formed but the table is missing
    let runtime_err = db
        .read_json("SELECT * FROM no_such_table", &[])
        .unwrap_err();
    assert!(
        matches!(&runtime_err, DbError::Sqlite(_)),
        "expected a Sqlite error, got {runtime_err:?}"
    );
    // validation failure: rejected before touching the connection
    assert!(db
        .read_json("UPDATE settings SET value_json = '1' WHERE key = 'theme'", &[])
        .is_err());

    // the very next normal write transaction must succeed and bump exactly once
    db.with_write_txn(|tx| {
        tx.execute(
            "INSERT INTO activities (entity_type, entity_id, kind, message, created_at)
             VALUES ('task', 't1', 'started', 'ok', ?1)",
            [TS],
        )?;
        Ok(())
    })
    .unwrap_or_else(|e| panic!("a failed read must not poison the next write: {e}"));
    assert_eq!(
        db.current_revision().unwrap(),
        1,
        "the write transaction must bump the revision exactly once"
    );

    // reads still work after the failure …
    let rows = db
        .read_json("SELECT COUNT(*) AS n FROM activities", &[])
        .unwrap();
    assert_eq!(rows[0].get("n"), Some(&serde_json::json!(1)));
    assert_eq!(
        db.current_revision().unwrap(),
        1,
        "the follow-up read must not bump the revision"
    );

    // … and a rejected read in between two writes changes nothing either
    assert!(db.read_json("DELETE FROM activities", &[]).is_err());
    db.with_write_txn(|tx| {
        tx.execute(
            "INSERT INTO activities (entity_type, entity_id, kind, message, created_at)
             VALUES ('task', 't2', 'finished', 'ok', ?1)",
            [TS],
        )?;
        Ok(())
    })
    .expect("second write transaction");
    assert_eq!(db.current_revision().unwrap(), 2);
}

#[test]
fn settings_and_revision_survive_reopen() {
    let dir = std::env::temp_dir().join(format!("pm-settings-{}", uuid::Uuid::new_v4()));
    let path = dir.join("data").join("app.db");
    {
        let db = Database::open_file(&path).expect("fresh database file");
        db.with_write_txn(|tx| {
            for (key, value) in [
                ("theme", r#""notion-linear""#),
                ("preferred_light_theme", r#""plugin:home.example.media-studio:neon""#),
                ("density", r#""compact""#),
            ] {
                tx.execute(
                    "INSERT INTO settings (key, value_json) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json",
                    params![key, value],
                )?;
            }
            Ok(())
        })
        .expect("settings write transaction");
        assert_eq!(db.current_revision().unwrap(), 1);
    } // connection closed

    let db = Database::open_file(&path).expect("reopen");
    let read = |key: &str| -> String {
        let rows = db
            .read_json("SELECT value_json FROM settings WHERE key = ?1", &[&key])
            .unwrap_or_else(|e| panic!("read {key}: {e}"));
        assert_eq!(rows.len(), 1, "setting {key} must survive the reopen");
        rows[0]
            .get("value_json")
            .and_then(|v| v.as_str())
            .expect("text value")
            .to_string()
    };
    // stored choices survive …
    assert_eq!(read("theme"), r#""notion-linear""#);
    assert_eq!(read("preferred_light_theme"), r#""plugin:home.example.media-studio:neon""#);
    assert_eq!(read("density"), r#""compact""#);
    // … and so do the defaults the user never touched
    assert_eq!(read("preferred_dark_theme"), r#""cyberpunk-2077""#);
    assert_eq!(
        db.current_revision().unwrap(),
        1,
        "reopen must not reset or bump the revision"
    );
    drop(db); // close before cleaning the temp dir
    let _ = std::fs::remove_dir_all(&dir);
}

// -- review regression: `WITH … REPLACE` slipped past the keyword filter ----

/// SQLite really accepts `WITH <cte> REPLACE INTO …` (verified: it writes),
/// and `REPLACE` used to be missing from the keyword list because
/// `replace()` is a legitimate read function. The read entry point must
/// refuse it *and* leave data, revision and the next write untouched.
#[test]
fn with_cte_replace_is_rejected_and_data_revision_and_next_write_stay_intact() {
    let db = db();

    // 1. the read is refused
    let err = db.read_json(
        "WITH pad AS (SELECT 1)
         REPLACE INTO settings (key, value_json) VALUES ('evil', '\"system\"')",
        &[],
    );
    assert!(err.is_err(), "WITH … REPLACE must be rejected by read_json");

    // 2. no data changed (checked on the raw connection, not through the API)
    let (count, evil, theme): (i64, i64, String) = {
        let conn = db.lock().unwrap();
        conn.query_row(
            "SELECT (SELECT COUNT(*) FROM settings),
                    (SELECT COUNT(*) FROM settings WHERE key = 'evil'),
                    (SELECT value_json FROM settings WHERE key = 'theme')",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
    };
    assert_eq!(count, 4, "settings rows must be unchanged by the rejected read");
    assert_eq!(evil, 0, "no row may be written through the read API");
    assert_eq!(theme, r#""system""#, "existing settings must be unchanged");

    // 3. the revision is untouched
    assert_eq!(
        db.current_revision().unwrap(),
        0,
        "a rejected read must not bump the revision"
    );

    // 4. a normal write transaction still works afterwards and bumps once
    db.with_write_txn(|tx| {
        tx.execute(
            "INSERT INTO activities (entity_type, entity_id, kind, message, created_at)
             VALUES ('task', 't1', 'started', 'ok', ?1)",
            [TS],
        )?;
        Ok(())
    })
    .unwrap_or_else(|e| panic!("a legitimate write must still work after a rejected read: {e}"));
    assert_eq!(db.current_revision().unwrap(), 1);
}

/// The read surface keeps what it is supposed to keep: parameterised
/// values, an ordinary CTE and the `replace()` read function.
#[test]
fn read_api_keeps_parameterised_queries_plain_ctes_and_replace_function() {
    let db = db();
    let rows = db
        .read_json(
            "WITH preferred AS (
                 SELECT key, value_json FROM settings WHERE value_json = ?1
             )
             SELECT key, replace(value_json, 'lin', 'LIN') AS rewritten
             FROM preferred",
            &[&r#""notion-linear""#],
        )
        .expect("parameterised CTE with replace() must stay allowed");
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].get("key").and_then(|v| v.as_str()),
        Some("preferred_light_theme")
    );
    assert_eq!(
        rows[0].get("rewritten").and_then(|v| v.as_str()),
        Some(r#""notion-LINear""#),
        "the replace() read function must keep working"
    );
    assert_eq!(
        db.current_revision().unwrap(),
        0,
        "these reads must not bump the revision either"
    );
}
