-- 0001_initial_schema.sql — initial schema (doc/02 §13.1, doc/01 §9).
--
-- Forward-only: there are no down migrations; every structural change
-- ships as a new file applied after this one. Applied files are recorded
-- in schema_migrations by the migration executor (one transaction per
-- file).
--
-- Conventions:
--   * timestamps  — RFC 3339 UTC strings, e.g. 2026-11-12T04:00:00.000Z
--   * booleans    — INTEGER 0/1 with CHECK
--   * state       — TEXT with CHECK over the domain enum's snake_case
--                   string values (src-tauri/src/domain/types.rs,
--                   domain/service_state.rs); tests assert the CHECK sets
--                   equal the serde-serialized enum variants
--   * log/artifact data — paths and summaries only, never file contents
--                         (doc/02 §13.1: 数据库只保存日志路径和摘要)

-- ---------------------------------------------------------------------------
-- Migration ledger (also bootstrapped by the executor with IF NOT EXISTS).
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS schema_migrations (
    version    TEXT PRIMARY KEY,
    applied_at TEXT NOT NULL
);

-- ---------------------------------------------------------------------------
-- Global read-model revision: exactly one row (id = 1). Every write
-- transaction bumps it via bump_revision() in the same transaction
-- (doc/02 §13.1: 每次写事务递增全局 read-model revision).
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS read_model_revisions (
    id       INTEGER PRIMARY KEY CHECK (id = 1),
    revision INTEGER NOT NULL DEFAULT 0
);
INSERT OR IGNORE INTO read_model_revisions (id, revision) VALUES (1, 0);

-- ---------------------------------------------------------------------------
-- Script registrations (doc/01 §5.2, §6.1).
-- path holds the normalized/absolute form and is unique; manifest id is
-- unique; kind is task|service; available marks a lost directory; removed_at
-- is the soft delete (doc/01 §7).
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS registered_scripts (
    id               TEXT PRIMARY KEY,
    path             TEXT NOT NULL UNIQUE,
    manifest_id      TEXT NOT NULL UNIQUE,
    name             TEXT NOT NULL,
    version          TEXT,
    kind             TEXT NOT NULL CHECK (kind IN ('task', 'service')),
    protocol_version INTEGER,
    manifest_json    TEXT,
    trusted          INTEGER NOT NULL DEFAULT 0 CHECK (trusted IN (0, 1)),
    auto_start       INTEGER NOT NULL DEFAULT 0 CHECK (auto_start IN (0, 1)),
    available        INTEGER NOT NULL DEFAULT 1 CHECK (available IN (0, 1)),
    removed_at       TEXT,
    created_at       TEXT NOT NULL,
    updated_at       TEXT NOT NULL
);

-- ---------------------------------------------------------------------------
-- Task definitions with explicit policy columns (doc/01 §6.2):
-- timeoutSeconds 1..604800 or NULL (default: no timeout),
-- maxRetries 0..10 (default 0 = retries off),
-- retryIntervalSeconds 1..86400,
-- stopGraceSeconds 1..300 (default 10, doc/01 §11),
-- overlapPolicy skip|queue_one|parallel (default skip, doc/01 §6.2).
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS task_definitions (
    id                      TEXT PRIMARY KEY,
    registration_id         TEXT NOT NULL
        REFERENCES registered_scripts (id) ON DELETE CASCADE,
    display_name            TEXT NOT NULL,
    timeout_seconds         INTEGER
        CHECK (timeout_seconds IS NULL OR timeout_seconds BETWEEN 1 AND 604800),
    max_retries             INTEGER NOT NULL DEFAULT 0
        CHECK (max_retries BETWEEN 0 AND 10),
    retry_interval_seconds  INTEGER NOT NULL DEFAULT 30
        CHECK (retry_interval_seconds BETWEEN 1 AND 86400),
    stop_grace_seconds      INTEGER NOT NULL DEFAULT 10
        CHECK (stop_grace_seconds BETWEEN 1 AND 300),
    overlap_policy          TEXT NOT NULL DEFAULT 'skip'
        CHECK (overlap_policy IN ('skip', 'queue_one', 'parallel')),
    created_at              TEXT NOT NULL,
    updated_at              TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_task_definitions_registration
    ON task_definitions (registration_id);

-- ---------------------------------------------------------------------------
-- Schedules (doc/01 §6.2.1): one schedule per task (每个任务最多绑定一条
--计划); spec_json holds the ScheduleSpec (daily|weekly|interval|cron) with
-- its IANA time zone; occurrences are tracked as last/next UTC instants.
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS schedules (
    id                  TEXT PRIMARY KEY,
    task_id             TEXT NOT NULL UNIQUE
        REFERENCES task_definitions (id) ON DELETE CASCADE,
    spec_json           TEXT NOT NULL,
    enabled             INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    last_occurrence_utc TEXT,
    next_occurrence_utc TEXT,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_schedules_next_occurrence
    ON schedules (next_occurrence_utc);

-- ---------------------------------------------------------------------------
-- Service definitions with explicit policy columns (doc/01 §6.3, §6.4):
-- readyTimeoutSeconds 1..3600 (default 60), maxRestarts 0..10 (default 3),
-- restartBackoffSeconds[] as JSON (default [5,15,30]),
-- stableResetSeconds 60..86400 (default 300), stopGraceSeconds 1..300
-- (default 10) — defaults per doc/01 §11.
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS service_definitions (
    id                           TEXT PRIMARY KEY,
    registration_id              TEXT NOT NULL
        REFERENCES registered_scripts (id) ON DELETE CASCADE,
    display_name                 TEXT NOT NULL,
    ready_timeout_seconds        INTEGER NOT NULL DEFAULT 60
        CHECK (ready_timeout_seconds BETWEEN 1 AND 3600),
    max_restarts                 INTEGER NOT NULL DEFAULT 3
        CHECK (max_restarts BETWEEN 0 AND 10),
    restart_backoff_seconds_json TEXT NOT NULL DEFAULT '[5,15,30]'
        CHECK (json_valid(restart_backoff_seconds_json)),
    stable_reset_seconds         INTEGER NOT NULL DEFAULT 300
        CHECK (stable_reset_seconds BETWEEN 60 AND 86400),
    stop_grace_seconds           INTEGER NOT NULL DEFAULT 10
        CHECK (stop_grace_seconds BETWEEN 1 AND 300),
    created_at                   TEXT NOT NULL,
    updated_at                   TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_service_definitions_registration
    ON service_definitions (registration_id);

-- ---------------------------------------------------------------------------
-- Recovery chains (doc/01 §6.3, doc/02 §11): a manual restart creates a
-- fresh chain; restart_attempt is the monotonic session ordinal inside the
-- chain (initial session = 0); restart_budget_used counts auto-restart
-- sessions created or scheduled since the last stable window.
-- state: active (chain live), waiting_restart (backoff pending),
-- restart_failed (budget exhausted), cancelled (user cancelled recovery).
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS recovery_chains (
    id                  TEXT PRIMARY KEY,
    service_id          TEXT NOT NULL
        REFERENCES service_definitions (id) ON DELETE CASCADE,
    restart_attempt     INTEGER NOT NULL DEFAULT 0,
    restart_budget_used INTEGER NOT NULL DEFAULT 0,
    next_restart_at     TEXT,
    state               TEXT NOT NULL DEFAULT 'active'
        CHECK (state IN ('active', 'waiting_restart', 'restart_failed', 'cancelled')),
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_recovery_chains_service
    ON recovery_chains (service_id);

-- ---------------------------------------------------------------------------
-- Executions (doc/01 §5.5, §8.2). trigger is manual|schedule (doc/03 §7.1).
-- (schedule_id, scheduled_at_utc) is the schedule occurrence dedup key
-- (doc/01 §6.2.1: scheduleId + scheduledAt 去重) — unique, and NULL for
-- manual runs. attempt_count tracks attempts created for this execution;
-- exit info + summary replace any log content (logs live on disk).
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS executions (
    id               TEXT PRIMARY KEY,
    task_id          TEXT NOT NULL
        REFERENCES task_definitions (id) ON DELETE CASCADE,
    schedule_id      TEXT REFERENCES schedules (id) ON DELETE SET NULL,
    trigger          TEXT NOT NULL CHECK (trigger IN ('manual', 'schedule')),
    scheduled_at_utc TEXT,
    state            TEXT NOT NULL
        CHECK (state IN ('starting', 'running', 'waiting_retry', 'stopping',
                         'succeeded', 'failed', 'timed_out', 'cancelled',
                         'skipped', 'interrupted')),
    attempt_count    INTEGER NOT NULL DEFAULT 0,
    started_at       TEXT,
    finished_at      TEXT,
    next_retry_at    TEXT,
    exit_code        INTEGER,
    failure_reason   TEXT
        CHECK (failure_reason IS NULL OR failure_reason IN
               ('non_zero_exit', 'spawn_failed', 'timed_out', 'user_cancelled',
                'missed_schedule', 'overlap_skipped', 'client_interrupted')),
    summary          TEXT,
    created_at       TEXT NOT NULL,
    updated_at       TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS ux_executions_schedule_occurrence
    ON executions (schedule_id, scheduled_at_utc);
CREATE INDEX IF NOT EXISTS ix_executions_task_started
    ON executions (task_id, started_at);
CREATE INDEX IF NOT EXISTS ix_executions_state
    ON executions (state);

-- ---------------------------------------------------------------------------
-- Attempts (doc/01 §5.5, §8.3): one row per OS process of an execution;
-- log_path points at the per-attempt log file, summary holds the digest.
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS attempts (
    id             TEXT PRIMARY KEY,
    execution_id   TEXT NOT NULL
        REFERENCES executions (id) ON DELETE CASCADE,
    attempt_no     INTEGER NOT NULL CHECK (attempt_no >= 1),
    state          TEXT NOT NULL
        CHECK (state IN ('created', 'starting', 'running', 'stopping',
                         'succeeded', 'failed', 'timed_out', 'cancelled',
                         'interrupted')),
    exit_code      INTEGER,
    failure_reason TEXT
        CHECK (failure_reason IS NULL OR failure_reason IN
               ('non_zero_exit', 'spawn_failed', 'timed_out', 'user_cancelled',
                'missed_schedule', 'overlap_skipped', 'client_interrupted')),
    started_at     TEXT,
    finished_at    TEXT,
    log_path       TEXT,
    summary        TEXT,
    created_at     TEXT NOT NULL,
    updated_at     TEXT NOT NULL,
    UNIQUE (execution_id, attempt_no)
);
CREATE INDEX IF NOT EXISTS ix_attempts_state ON attempts (state);

-- ---------------------------------------------------------------------------
-- Service sessions (doc/01 §5.5, §8.4): every service process start forms a
-- session, linked to its recovery chain; ready_addresses_json holds the
-- service.ready address list; log_path/summary only, never log content.
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS service_sessions (
    id                   TEXT PRIMARY KEY,
    service_id           TEXT NOT NULL
        REFERENCES service_definitions (id) ON DELETE CASCADE,
    recovery_chain_id    TEXT REFERENCES recovery_chains (id) ON DELETE SET NULL,
    trigger              TEXT NOT NULL
        CHECK (trigger IN ('manual', 'auto-start', 'restart')),
    state                TEXT NOT NULL
        CHECK (state IN ('stopped', 'starting', 'ready', 'running_not_ready',
                         'start_failed', 'crashed', 'waiting_restart',
                         'stopping', 'restart_failed')),
    pid                  INTEGER,
    started_at           TEXT,
    ready_at             TEXT,
    finished_at          TEXT,
    exit_code            INTEGER,
    ready_addresses_json TEXT
        CHECK (ready_addresses_json IS NULL OR json_valid(ready_addresses_json)),
    log_path             TEXT,
    summary              TEXT,
    created_at           TEXT NOT NULL,
    updated_at           TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_service_sessions_service
    ON service_sessions (service_id, started_at);
CREATE INDEX IF NOT EXISTS ix_service_sessions_chain
    ON service_sessions (recovery_chain_id);
CREATE INDEX IF NOT EXISTS ix_service_sessions_state
    ON service_sessions (state);

-- ---------------------------------------------------------------------------
-- Structured events (doc/01 §6.7, §10.3): an indexed digest of protocol
-- events — payload JSON capped at 64 KiB, per-owner monotonic seq. Exactly
-- one of execution_id / session_id must be set; seq is unique per owner.
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS structured_events (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    execution_id TEXT REFERENCES executions (id) ON DELETE CASCADE,
    session_id   TEXT REFERENCES service_sessions (id) ON DELETE CASCADE,
    event_type   TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    seq          INTEGER NOT NULL,
    created_at   TEXT NOT NULL,
    CHECK (execution_id IS NOT NULL OR session_id IS NOT NULL),
    CHECK (length(CAST(payload_json AS BLOB)) <= 65536)
);
CREATE UNIQUE INDEX IF NOT EXISTS ux_structured_events_execution_seq
    ON structured_events (execution_id, seq) WHERE execution_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS ux_structured_events_session_seq
    ON structured_events (session_id, seq) WHERE session_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS ix_structured_events_execution
    ON structured_events (execution_id);
CREATE INDEX IF NOT EXISTS ix_structured_events_session
    ON structured_events (session_id);

-- ---------------------------------------------------------------------------
-- Artifacts (doc/01 §6.5): references to user files produced by a run —
-- path only, the client never stores or deletes the file contents.
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS artifacts (
    id           TEXT PRIMARY KEY,
    execution_id TEXT NOT NULL
        REFERENCES executions (id) ON DELETE CASCADE,
    kind         TEXT NOT NULL CHECK (kind IN ('file', 'directory')),
    path         TEXT NOT NULL,
    label        TEXT,
    created_at   TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_artifacts_execution
    ON artifacts (execution_id);

-- ---------------------------------------------------------------------------
-- Queue-one marker (doc/01 §6.2, doc/02 §9): at most one pending queued
-- run per task; cleared when consumed or cancelled. execution_id is set
-- only if the queued run already produced an execution.
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS task_queue_markers (
    task_id      TEXT PRIMARY KEY
        REFERENCES task_definitions (id) ON DELETE CASCADE,
    execution_id TEXT REFERENCES executions (id) ON DELETE SET NULL,
    created_at   TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_task_queue_markers_execution
    ON task_queue_markers (execution_id);

-- ---------------------------------------------------------------------------
-- Global activity timeline (doc/01 §6.8): entity-scoped projections that
-- must commit in the same transaction as the state change they describe.
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS activities (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    entity_type  TEXT NOT NULL,
    entity_id    TEXT NOT NULL,
    kind         TEXT NOT NULL,
    message      TEXT NOT NULL,
    payload_json TEXT,
    created_at   TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_activities_created_at
    ON activities (created_at);
CREATE INDEX IF NOT EXISTS ix_activities_entity
    ON activities (entity_type, entity_id);

-- ---------------------------------------------------------------------------
-- Application settings (doc/01 §6.10): key → JSON value; export treats this
-- table separately from registrations (doc/01 §6.9).
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS settings (
    key        TEXT PRIMARY KEY,
    value_json TEXT NOT NULL
);
