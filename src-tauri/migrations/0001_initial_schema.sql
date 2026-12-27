-- 0001_initial_schema.sql — initial schema (doc/02 §13.1, doc/01 §9,
-- v1.3 request layer per doc/03 §28–30).
--
-- Forward-only: there are no down migrations; every structural change
-- ships as a new file applied after this one. Applied files are recorded
-- in schema_migrations by the migration executor (one transaction per
-- file). The product has not shipped yet, so the v1.3 request/registration
-- storage lives in this first schema directly — there is no upgrade
-- script and no backfill; only fresh databases are initialized.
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
-- path holds the normalized/absolute form; manifest_id is the package ID;
-- kind is task|service|plugin; available marks a lost directory; removed_at
-- is the soft delete (doc/01 §7). v1.3 (doc/02 §13.1): the committed package
-- generation, content fingerprint, protocol negotiation digest, grant
-- revision and plugin KV structure version are stored with the registration;
-- path and manifest id are unique only among live rows (partial unique
-- indexes below) so an archived registration never blocks re-registration
-- of the same path or ID (doc/01 §6.1).
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS registered_scripts (
    id                    TEXT PRIMARY KEY,
    path                  TEXT NOT NULL,
    manifest_id           TEXT NOT NULL,
    name                  TEXT NOT NULL,
    version               TEXT,
    kind                  TEXT NOT NULL CHECK (kind IN ('task', 'service', 'plugin')),
    protocol_version      INTEGER,
    manifest_json         TEXT,
    trusted               INTEGER NOT NULL DEFAULT 0 CHECK (trusted IN (0, 1)),
    auto_start            INTEGER NOT NULL DEFAULT 0 CHECK (auto_start IN (0, 1)),
    available             INTEGER NOT NULL DEFAULT 1 CHECK (available IN (0, 1)),
    package_generation    INTEGER NOT NULL DEFAULT 0
        CHECK (package_generation >= 0),
    package_fingerprint   TEXT,
    negotiation_summary   TEXT
        CHECK (negotiation_summary IS NULL OR json_valid(negotiation_summary)),
    authorization_revision INTEGER NOT NULL DEFAULT 0
        CHECK (authorization_revision >= 0),
    kv_version            INTEGER NOT NULL DEFAULT 1
        CHECK (kv_version BETWEEN 1 AND 65535),
    contributions_json    TEXT
        CHECK (contributions_json IS NULL OR json_valid(contributions_json)),
    permissions_json      TEXT
        CHECK (permissions_json IS NULL OR json_valid(permissions_json)),
    enabled_slots_json    TEXT
        CHECK (enabled_slots_json IS NULL OR json_valid(enabled_slots_json)),
    widget_order_json     TEXT
        CHECK (widget_order_json IS NULL OR json_valid(widget_order_json)),
    authorized_targets_json TEXT
        CHECK (authorized_targets_json IS NULL OR json_valid(authorized_targets_json)),
    allowed_media_roots_json TEXT
        CHECK (allowed_media_roots_json IS NULL OR json_valid(allowed_media_roots_json)),
    dev_ui_url            TEXT,
    action_concurrency_limit INTEGER
        CHECK (action_concurrency_limit IS NULL
               OR action_concurrency_limit BETWEEN 1 AND 8),
    removed_at            TEXT,
    created_at            TEXT NOT NULL,
    updated_at            TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS ux_registered_scripts_path_active
    ON registered_scripts (path) WHERE removed_at IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS ux_registered_scripts_manifest_id_active
    ON registered_scripts (manifest_id) WHERE removed_at IS NULL;

-- ---------------------------------------------------------------------------
-- Task definitions with explicit policy columns (doc/01 §6.2):
-- timeoutSeconds 1..604800 or NULL (default: no timeout),
-- maxRetries 0..10 (default 0 = retries off),
-- retryIntervalSeconds 1..86400,
-- stopGraceSeconds 1..300 (default 10, doc/01 §11),
-- overlapPolicy skip|queue_one|parallel (default skip, doc/01 §6.2),
-- maxParallelExecutions 1..16 (default 4, doc/01 §6.2 — the cap applied when
-- the overlap policy is `parallel`; reaching it skips the new trigger as
-- 并发受限 and records the history).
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
    max_parallel_executions INTEGER NOT NULL DEFAULT 4
        CHECK (typeof(max_parallel_executions) = 'integer'
               AND max_parallel_executions BETWEEN 1 AND 16),
    -- doc/01 §6.2.2: last manual run values for one-click refill. Secret
    -- inputs are never written here.
    last_manual_inputs_json TEXT
        CHECK (last_manual_inputs_json IS NULL OR json_valid(last_manual_inputs_json)),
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
    -- doc/02 §13.1 v1.3: high-water mark of the last accepted scheduled
    -- trigger (UTC). Survives history cleanup so a clock rollback or a
    -- cleaned-up request row can never re-fire a past occurrence
    -- (doc/01 §6.2.1: 系统时钟回拨不得重复触发).
    last_scheduled_at   TEXT,
    -- doc/01 §6.2.2: non-sensitive preset applied to scheduled triggers.
    -- Secret inputs are rejected by the application layer.
    scheduled_inputs_json TEXT
        CHECK (scheduled_inputs_json IS NULL OR json_valid(scheduled_inputs_json)),
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_schedules_next_occurrence
    ON schedules (next_occurrence_utc);

-- ---------------------------------------------------------------------------
-- Task requests (doc/02 §6.4/§13.1, doc/03 §28.1–28.2): one row per
-- accepted intent. requestId is the opaque host-generated ID; the target is
-- the registration UUID; package_generation snapshots the package
-- generation the request was accepted against (re-checked when a queued
-- request dequeues); trigger_type is the real source (doc/03 §7.1);
-- principal_type/principal_id form the immutable subject key; scheduled_at
-- is the plan occurrence for schedule-dedup; inputs_digest is the redacted
-- parameter summary (never raw values); outcome is the immutable initial
-- receipt, status the current five-value state (doc/03 §28.1); reason is
-- the skip/cancel cause; execution_id is set only for 'started' and is the
-- reverse of executions.request_id (1:1).
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS task_requests (
    id                 TEXT PRIMARY KEY,
    registration_id    TEXT NOT NULL
        REFERENCES registered_scripts (id) ON DELETE CASCADE,
    trigger_type       TEXT NOT NULL
        CHECK (trigger_type IN ('manual', 'schedule', 'api', 'mcp', 'plugin')),
    principal_type     TEXT NOT NULL
        CHECK (principal_type IN ('user', 'system', 'external_caller', 'plugin')),
    principal_id       TEXT NOT NULL,
    package_generation INTEGER NOT NULL DEFAULT 0
        CHECK (package_generation >= 0),
    scheduled_at       TEXT,
    inputs_digest      TEXT,
    outcome            TEXT NOT NULL
        CHECK (outcome IN ('started', 'queued', 'skipped')),
    status             TEXT NOT NULL
        CHECK (status IN ('queued', 'started', 'replaced', 'cancelled', 'skipped')),
    reason             TEXT
        CHECK (reason IS NULL OR reason IN ('overlap', 'parallel_limit',
               'user', 'shutdown', 'recovery', 'authorization_changed',
                'package_changed', 'validation_failed')),
    execution_id       TEXT UNIQUE REFERENCES executions (id) ON DELETE SET NULL,
    created_at         TEXT NOT NULL,
    updated_at         TEXT NOT NULL,
    -- receipt/status consistency (doc/03 §28.1): a `started` receipt never
    -- un-starts (but a `queued` receipt may dequeue to `started`);
    -- `skipped` is receipt AND status together — a skip happens at
    -- admission, never afterwards, and a queued receipt is never skipped.
    CHECK (outcome <> 'started' OR status = 'started'),
    CHECK ((outcome = 'skipped') = (status = 'skipped')),
    -- only a `started` request owns an Execution (doc/03 §28.1: 仅 started
    -- 带 executionId) — skipped/replaced/cancelled/queued stay NULL forever.
    CHECK (execution_id IS NULL OR status = 'started')
);
-- The initial receipt is immutable (doc/03 §28.1: outcome 是初始回执，
-- 不随后续状态改变): status may move on, outcome never does.
CREATE TRIGGER IF NOT EXISTS trg_task_requests_outcome_immutable
BEFORE UPDATE OF outcome ON task_requests
WHEN NEW.outcome <> OLD.outcome
BEGIN
    SELECT RAISE(ABORT, 'task_requests.outcome is the immutable initial receipt');
END;
-- Queue slot: at most one 'queued' request per target registration —
-- this replaces the retired task_queue_markers table (queue_one, doc/01 §6.2,
-- doc/03 §28.1); 'replaced' history rows are never reused or limited.
CREATE UNIQUE INDEX IF NOT EXISTS ux_task_requests_queued
    ON task_requests (registration_id) WHERE status = 'queued';
-- Schedule dedup: one request per registration + plan occurrence
-- (doc/01 §6.2.1: registrationId + scheduledAt 去重), independent of
-- whether an Execution was created.
CREATE UNIQUE INDEX IF NOT EXISTS ux_task_requests_schedule
    ON task_requests (registration_id, scheduled_at)
    WHERE scheduled_at IS NOT NULL;

-- ---------------------------------------------------------------------------
-- Idempotency replay window (doc/03 §28.2): scope
-- (principal_type, principal_id, registration_id, idempotency_key) is
-- unique; a submitted key is valid for 24 h including restarts; input_hmac
-- is the HMAC-SHA256 fingerprint of the RFC 8785-normalized inputs under a
-- per-user protected key (never the raw inputs); receipt_json keeps the
-- original {requestId, outcome} receipt so the row doubles as the minimal
-- tombstone retained after request history cleanup.
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS request_dedup (
    id              TEXT PRIMARY KEY,
    principal_type  TEXT NOT NULL
        CHECK (principal_type IN ('user', 'system', 'external_caller', 'plugin')),
    principal_id    TEXT NOT NULL,
    registration_id TEXT NOT NULL
        REFERENCES registered_scripts (id) ON DELETE CASCADE,
    idempotency_key TEXT NOT NULL
        CHECK (length(idempotency_key) BETWEEN 1 AND 64
               AND idempotency_key NOT GLOB '*[^A-Za-z0-9_-]*'),
    input_hmac      TEXT NOT NULL,
    receipt_json    TEXT NOT NULL CHECK (json_valid(receipt_json)),
    request_id      TEXT REFERENCES task_requests (id) ON DELETE SET NULL,
    created_at      TEXT NOT NULL,
    expires_at      TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS ux_request_dedup_scope
    ON request_dedup (principal_type, principal_id, registration_id, idempotency_key);
CREATE INDEX IF NOT EXISTS ix_request_dedup_expires
    ON request_dedup (expires_at);

-- ---------------------------------------------------------------------------
-- Service definitions with explicit policy columns (doc/01 §6.3, §6.4):
-- readyTimeoutSeconds 1..3600 (default 60), maxRestarts 0..10 (default 3),
-- restartBackoffSeconds[] as JSON (default [5,15,30]),
-- stableResetSeconds 60..86400 (default 300), stopGraceSeconds 1..300
-- (default 10) — defaults per doc/01 §11.
-- autoRestartEnabled is the independent on/off switch for the optional
-- auto-restart (doc/01 §6.3 支持可选自动重启，默认关闭): it defaults to 0 and
-- is deliberately NOT coupled to max_restarts — the switch and the budget
-- are two separate policy fields.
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
    auto_restart_enabled         INTEGER NOT NULL DEFAULT 0
        CHECK (auto_restart_enabled IN (0, 1)),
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
-- Executions (doc/01 §5.5, §8.2, doc/03 §28.1/§28.3). One execution per
-- accepted request: request_id is NOT NULL and unique (doc/02 §13.1
-- v1.3: executions.request_id 非空唯一; the schedule-dedup and source
-- fields moved to task_requests). attempt_count tracks attempts created
-- for this execution; exit info + summary replace any log content (logs
-- live on disk).
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS executions (
    id               TEXT PRIMARY KEY,
    task_id          TEXT NOT NULL
        REFERENCES task_definitions (id) ON DELETE CASCADE,
    request_id       TEXT NOT NULL
        REFERENCES task_requests (id),
    state            TEXT NOT NULL
        CHECK (state IN ('starting', 'running', 'waiting_retry', 'stopping',
                         'succeeded', 'failed', 'timed_out', 'cancelled',
                         'interrupted')),
    attempt_count    INTEGER NOT NULL DEFAULT 0,
    started_at       TEXT,
    finished_at      TEXT,
    next_retry_at    TEXT,
    exit_code        INTEGER,
    failure_reason   TEXT
        CHECK (failure_reason IS NULL OR failure_reason IN ('non_zero_exit',
               'spawn_failed', 'timed_out', 'user_cancelled',
               'client_interrupted')),
    summary          TEXT,
    created_at       TEXT NOT NULL,
    updated_at       TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS ux_executions_request
    ON executions (request_id);
CREATE INDEX IF NOT EXISTS ix_executions_task_started
    ON executions (task_id, started_at);
CREATE INDEX IF NOT EXISTS ix_executions_state
    ON executions (state);
-- The FK + UNIQUE above only pin the *identity* of the referenced request;
-- this pair gates its *status*: an Execution may only ever reference a
-- request whose current status is 'started' — skipped / replaced /
-- queued / cancelled requests never own one (doc/03 §28.1). Both the
-- initial INSERT and re-pointing `request_id` go through here (SQLite
-- cannot combine INSERT with UPDATE OF column in one trigger).
CREATE TRIGGER IF NOT EXISTS trg_executions_request_insert_started
BEFORE INSERT ON executions
WHEN NOT EXISTS (
    SELECT 1 FROM task_requests r
    JOIN task_definitions t ON t.registration_id = r.registration_id
    WHERE r.id = NEW.request_id AND r.status = 'started' AND t.id = NEW.task_id
)
BEGIN
    SELECT RAISE(ABORT, 'executions.request_id must reference a started request');
END;
CREATE TRIGGER IF NOT EXISTS trg_executions_owner_immutable
BEFORE UPDATE OF request_id, task_id ON executions
WHEN NEW.request_id IS NOT OLD.request_id OR NEW.task_id IS NOT OLD.task_id
BEGIN
    SELECT RAISE(ABORT, 'execution ownership is immutable');
END;
-- The request is created first. Only its own execution can be linked back.
CREATE TRIGGER IF NOT EXISTS trg_request_link_matches_owner
BEFORE UPDATE OF execution_id ON task_requests
WHEN NEW.execution_id IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM executions WHERE id = NEW.execution_id AND request_id = NEW.id
)
BEGIN
    SELECT RAISE(ABORT, 'execution belongs to another request');
END;
CREATE TRIGGER IF NOT EXISTS trg_request_initial_link
BEFORE INSERT ON task_requests WHEN NEW.execution_id IS NOT NULL
BEGIN
    SELECT RAISE(ABORT, 'create the request before its execution');
END;
-- Only queued requests can change status, even after history cleanup.
CREATE TRIGGER IF NOT EXISTS trg_task_requests_status_transition
BEFORE UPDATE OF status ON task_requests
WHEN NEW.status <> OLD.status AND NOT (
    OLD.status = 'queued' AND NEW.status IN ('started', 'replaced', 'cancelled')
)
BEGIN
    SELECT RAISE(ABORT, 'invalid request status transition');
END;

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
        CHECK (failure_reason IS NULL OR failure_reason IN ('non_zero_exit',
               'spawn_failed', 'timed_out', 'user_cancelled',
               'client_interrupted')),
    started_at     TEXT,
    finished_at    TEXT,
    log_path       TEXT,
    summary        TEXT,
    -- doc/02 §13.1 v1.3 持久化各类结果截断位: the result/link category of
    -- this run's retained output is incomplete (doc/03 §28.4 `truncated`);
    -- the artifact category bit lives on artifacts.truncated.
    results_truncated INTEGER NOT NULL DEFAULT 0
        CHECK (results_truncated IN (0, 1)),
    created_at     TEXT NOT NULL,
    updated_at     TEXT NOT NULL,
    UNIQUE (execution_id, attempt_no)
);
CREATE INDEX IF NOT EXISTS ix_attempts_state ON attempts (state);

-- ---------------------------------------------------------------------------
-- Service sessions (doc/01 §5.5, §8.4, doc/02 §6.5): every service process
-- start forms a session, linked to its recovery chain; trigger_type is the
-- real source (doc/03 §7.1) and caller_id the optional external/plugin
-- subject identity recorded by the host; ready_addresses_json holds the
-- service.ready address list; log_path/summary only, never log content.
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS service_sessions (
    id                   TEXT PRIMARY KEY,
    service_id           TEXT NOT NULL
        REFERENCES service_definitions (id) ON DELETE CASCADE,
    recovery_chain_id    TEXT REFERENCES recovery_chains (id) ON DELETE SET NULL,
    trigger_type         TEXT NOT NULL
        CHECK (trigger_type IN ('manual', 'auto-start', 'restart',
                                'api', 'mcp', 'plugin')),
    caller_id            TEXT,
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
-- Service bindings (doc/02 §6.11/§13.1, doc/03 §29): a plugin registration
-- bound to a confirmed service registration UUID. declared_fingerprint is
-- the confirmed declaration fingerprint; min/max version are the optional
-- doc/03 §29 version bounds. Both directions are indexed by registration
-- UUID: the named unique pair index leads with plugin_registration_id
-- (forward lookups) and ix_service_bindings_service covers the reverse
-- lookups used to confirm shared stop/restart. Removing either side
-- unbinds both directions (ON DELETE CASCADE).
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS service_bindings (
    id                      TEXT PRIMARY KEY,
    plugin_registration_id  TEXT NOT NULL
        REFERENCES registered_scripts (id) ON DELETE CASCADE,
    service_registration_id TEXT NOT NULL
        REFERENCES registered_scripts (id) ON DELETE CASCADE,
    service_manifest_id     TEXT NOT NULL,
    declared_fingerprint    TEXT,
    min_version             TEXT,
    max_version_exclusive   TEXT,
    created_at              TEXT NOT NULL,
    updated_at              TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS ux_service_bindings_pair
    ON service_bindings (plugin_registration_id, service_registration_id);
CREATE INDEX IF NOT EXISTS ix_service_bindings_service
    ON service_bindings (service_registration_id);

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
-- Artifacts (doc/01 §6.5, doc/02 §13.1 v1.3, doc/03 §28.4): opaque
-- artifact IDs referencing user files produced by a run — path only, the
-- client never stores or deletes the file contents. run_id attributes the
-- artifact to the attempt (run) that produced it and is cleared when that
-- run is pruned; available marks a missing file; truncated is the
-- artifact-category result truncation bit (doc/03 §28.4 `truncated`);
-- subscription and media URLs are never persisted.
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS artifacts (
    id           TEXT PRIMARY KEY,
    execution_id TEXT NOT NULL
        REFERENCES executions (id) ON DELETE CASCADE,
    run_id       TEXT REFERENCES attempts (id) ON DELETE SET NULL,
    kind         TEXT NOT NULL CHECK (kind IN ('file', 'directory')),
    path         TEXT NOT NULL,
    label        TEXT,
    description  TEXT,
    available    INTEGER NOT NULL DEFAULT 1 CHECK (available IN (0, 1)),
    truncated    INTEGER NOT NULL DEFAULT 0 CHECK (truncated IN (0, 1)),
    created_at   TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_artifacts_execution
    ON artifacts (execution_id);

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
-- Per-notification read state (doc/02 §15, doc/04 §7.3): the notification
-- centre marks arbitrary notification activities read individually. Rows only
-- exist for notification activities (`notify` / `notification`), cascade with
-- activity history cleanup, and combine with the monotonic read-through cursor
-- in `settings` (mark-all / mark-through). A notification is read when its id
-- is at or below the cursor OR it has a row here.
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS notification_reads (
    activity_id INTEGER PRIMARY KEY
        REFERENCES activities (id) ON DELETE CASCADE,
    read_at     TEXT NOT NULL
);

-- ---------------------------------------------------------------------------
-- Notification channels (doc/01 §6.6.1, doc/02 §6.7, §13.1 v1.1, §15):
-- one row per delivery outlet. Built-in `windows_native` is a singleton
-- (partial unique index below) seeded enabled so the default fallback route
-- works out of the box. Non-sensitive parameters live in params_json;
-- credentials (Token / Secret / device key) are NEVER stored in plaintext —
-- only the DPAPI-protected ciphertext BLOB is persisted. Per-channel timeout
-- (1..=300s, default 10), minute rate limit (default 20) and quiet-hours
-- opt-in are stored with the channel.
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS notification_channels (
    id                    TEXT PRIMARY KEY,
    name                  TEXT NOT NULL,
    channel_type          TEXT NOT NULL
        CHECK (channel_type IN ('windows_native', 'webhook', 'onebot_v11',
                                'bark', 'feishu_bot', 'dingtalk_bot')),
    enabled               INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    params_json           TEXT NOT NULL DEFAULT '{}'
        CHECK (json_valid(params_json)),
    credential_ciphertext BLOB
        CHECK (credential_ciphertext IS NULL OR length(credential_ciphertext) > 0),
    timeout_seconds       INTEGER NOT NULL DEFAULT 10
        CHECK (typeof(timeout_seconds) = 'integer'
               AND timeout_seconds BETWEEN 1 AND 300),
    rate_limit_per_minute INTEGER NOT NULL DEFAULT 20
        CHECK (typeof(rate_limit_per_minute) = 'integer'
               AND rate_limit_per_minute BETWEEN 1 AND 1000),
    follow_quiet_hours    INTEGER NOT NULL DEFAULT 1
        CHECK (follow_quiet_hours IN (0, 1)),
    built_in              INTEGER NOT NULL DEFAULT 0
        CHECK (built_in IN (0, 1)),
    created_at            TEXT NOT NULL,
    updated_at            TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS ux_notification_channels_windows_native
    ON notification_channels (channel_type) WHERE channel_type = 'windows_native';
CREATE INDEX IF NOT EXISTS ix_notification_channels_type
    ON notification_channels (channel_type);

-- ---------------------------------------------------------------------------
-- Notification routes (doc/01 §6.6.1, doc/02 §6.7): ordered matching rules
-- (sort_order ascending) combining a source scope filter (all / tasks /
-- services / gateway_system / an explicit registration id list), a minimum
-- level (info | warning | error) and an ordered set of target channel ids.
-- The seeded fallback route routes every source at info+ to windows_native.
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS notification_routes (
    id                              TEXT PRIMARY KEY,
    name                            TEXT NOT NULL,
    enabled                         INTEGER NOT NULL DEFAULT 1
        CHECK (enabled IN (0, 1)),
    sort_order                      INTEGER NOT NULL DEFAULT 0
        CHECK (typeof(sort_order) = 'integer'),
    source_scope                    TEXT NOT NULL DEFAULT 'all'
        CHECK (source_scope IN ('all', 'tasks', 'services',
                                'gateway_system', 'registrations')),
    source_registration_ids_json    TEXT NOT NULL DEFAULT '[]'
        CHECK (json_valid(source_registration_ids_json)
               AND json_type(source_registration_ids_json) = 'array'),
    min_level                       TEXT NOT NULL DEFAULT 'info'
        CHECK (min_level IN ('info', 'warning', 'error')),
    target_channel_ids_json         TEXT NOT NULL
        CHECK (json_valid(target_channel_ids_json)
               AND json_type(target_channel_ids_json) = 'array'),
    built_in                        INTEGER NOT NULL DEFAULT 0
        CHECK (built_in IN (0, 1)),
    created_at                      TEXT NOT NULL,
    updated_at                      TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_notification_routes_order
    ON notification_routes (sort_order, created_at, id);

-- ---------------------------------------------------------------------------
-- Notification deliveries (doc/01 §6.6.1, doc/02 §13.1 v1.1, §15): recent
-- external-channel delivery outcomes with diagnostic error summaries
-- (401..599 / transport failures / rate-limited / quiet-hours suppressed).
-- Delivery history is intentionally decoupled from channel deletion (no FK)
-- so recent diagnostics survive channel removal. Only summaries are stored:
-- never credentials or request URLs carrying tokens.
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS notification_deliveries (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    channel_id    TEXT NOT NULL,
    channel_type  TEXT NOT NULL
        CHECK (channel_type IN ('windows_native', 'webhook', 'onebot_v11',
                                'bark', 'feishu_bot', 'dingtalk_bot')),
    source_key    TEXT NOT NULL,
    level         TEXT NOT NULL CHECK (level IN ('info', 'warning', 'error')),
    title         TEXT NOT NULL,
    status        TEXT NOT NULL
        CHECK (status IN ('delivered', 'failed', 'rate_limited',
                          'suppressed_quiet_hours', 'skipped')),
    attempts      INTEGER NOT NULL DEFAULT 0
        CHECK (typeof(attempts) = 'integer' AND attempts BETWEEN 0 AND 10),
    http_status   INTEGER
        CHECK (http_status IS NULL
               OR (typeof(http_status) = 'integer' AND http_status BETWEEN 100 AND 599)),
    error_summary TEXT
        CHECK (error_summary IS NULL OR length(error_summary) <= 2000),
    started_at    TEXT NOT NULL,
    finished_at   TEXT,
    duration_ms   INTEGER
        CHECK (duration_ms IS NULL
               OR (typeof(duration_ms) = 'integer' AND duration_ms >= 0))
);
CREATE INDEX IF NOT EXISTS ix_notification_deliveries_channel
    ON notification_deliveries (channel_id, id DESC);
CREATE INDEX IF NOT EXISTS ix_notification_deliveries_started
    ON notification_deliveries (started_at);

-- Built-in Windows desktop channel (singleton) and fallback route. Seeded
-- with OR IGNORE so a fresh database is usable immediately and a re-run
-- never overwrites user configuration.
INSERT OR IGNORE INTO notification_channels
    (id, name, channel_type, enabled, params_json, credential_ciphertext,
     timeout_seconds, rate_limit_per_minute, follow_quiet_hours, built_in,
     created_at, updated_at)
VALUES
    ('windows_native', 'Windows desktop notifications', 'windows_native', 1,
     '{}', NULL, 10, 20, 1, 1,
     '1970-01-01T00:00:00.000Z', '1970-01-01T00:00:00.000Z');
INSERT OR IGNORE INTO notification_routes
    (id, name, enabled, sort_order, source_scope,
     source_registration_ids_json, min_level, target_channel_ids_json,
     built_in, created_at, updated_at)
VALUES
    ('default_desktop_route', 'Default desktop notifications', 1, 0, 'all',
     '[]', 'info', '["windows_native"]', 1,
     '1970-01-01T00:00:00.000Z', '1970-01-01T00:00:00.000Z');

-- ---------------------------------------------------------------------------
-- AI gateway domain tables (doc/01 §6.11/§6.12, doc/02 §6.8/§6.9, §13.1 v1.1,
-- §19.3). Credentials are never stored in plaintext: provider API keys live
-- only as DPAPI-protected BLOB ciphertext; external caller Bearer Tokens are
-- stored only as SHA-256 hashes plus a short display prefix.
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS ai_providers (
    id                 TEXT PRIMARY KEY,
    name               TEXT NOT NULL,
    base_url           TEXT NOT NULL,
    api_key_ciphertext BLOB
        CHECK (api_key_ciphertext IS NULL OR length(api_key_ciphertext) > 0),
    timeout_seconds    INTEGER NOT NULL DEFAULT 60
        CHECK (typeof(timeout_seconds) = 'integer'
               AND timeout_seconds BETWEEN 1 AND 300),
    enabled            INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    models_json        TEXT NOT NULL DEFAULT '[]'
        CHECK (json_valid(models_json) AND json_type(models_json) = 'array'),
    created_at         TEXT NOT NULL,
    updated_at         TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS ix_ai_providers_name ON ai_providers (name);

CREATE TABLE IF NOT EXISTS ai_model_routes (
    id           TEXT PRIMARY KEY,
    alias        TEXT NOT NULL,
    targets_json TEXT NOT NULL
        CHECK (json_valid(targets_json) AND json_type(targets_json) = 'array'),
    enabled      INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    created_at   TEXT NOT NULL,
    updated_at   TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS ux_ai_model_routes_alias
    ON ai_model_routes (alias);

CREATE TABLE IF NOT EXISTS script_ai_policies (
    registration_id         TEXT PRIMARY KEY
        REFERENCES registered_scripts (id) ON DELETE CASCADE,
    enabled                 INTEGER NOT NULL DEFAULT 0 CHECK (enabled IN (0, 1)),
    default_model           TEXT,
    allowed_models_json     TEXT NOT NULL DEFAULT '[]'
        CHECK (json_valid(allowed_models_json)
               AND json_type(allowed_models_json) = 'array'),
    max_concurrent_streams  INTEGER NOT NULL DEFAULT 4
        CHECK (typeof(max_concurrent_streams) = 'integer'
               AND max_concurrent_streams BETWEEN 1 AND 64),
    rpm_limit               INTEGER NOT NULL DEFAULT 0
        CHECK (typeof(rpm_limit) = 'integer' AND rpm_limit BETWEEN 0 AND 1000000),
    daily_request_limit     INTEGER NOT NULL DEFAULT 0
        CHECK (typeof(daily_request_limit) = 'integer'
               AND daily_request_limit >= 0),
    daily_token_limit       INTEGER NOT NULL DEFAULT 0
        CHECK (typeof(daily_token_limit) = 'integer' AND daily_token_limit >= 0),
    max_tokens_per_request  INTEGER NOT NULL DEFAULT 4096
        CHECK (typeof(max_tokens_per_request) = 'integer'
               AND max_tokens_per_request BETWEEN 1 AND 1000000),
    created_at              TEXT NOT NULL,
    updated_at              TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS external_callers (
    id                      TEXT PRIMARY KEY,
    name                    TEXT NOT NULL,
    enabled                 INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    token_hash              TEXT,
    token_prefix            TEXT NOT NULL DEFAULT '',
    control_rpm_limit       INTEGER NOT NULL DEFAULT 60
        CHECK (typeof(control_rpm_limit) = 'integer'
               AND control_rpm_limit BETWEEN 1 AND 1000000),
    default_model           TEXT,
    allowed_models_json     TEXT NOT NULL DEFAULT '[]'
        CHECK (json_valid(allowed_models_json)
               AND json_type(allowed_models_json) = 'array'),
    max_concurrent_streams  INTEGER NOT NULL DEFAULT 4
        CHECK (typeof(max_concurrent_streams) = 'integer'
               AND max_concurrent_streams BETWEEN 1 AND 64),
    rpm_limit               INTEGER NOT NULL DEFAULT 0
        CHECK (typeof(rpm_limit) = 'integer' AND rpm_limit BETWEEN 0 AND 1000000),
    daily_request_limit     INTEGER NOT NULL DEFAULT 0
        CHECK (typeof(daily_request_limit) = 'integer'
               AND daily_request_limit >= 0),
    daily_token_limit       INTEGER NOT NULL DEFAULT 0
        CHECK (typeof(daily_token_limit) = 'integer' AND daily_token_limit >= 0),
    max_tokens_per_request  INTEGER NOT NULL DEFAULT 4096
        CHECK (typeof(max_tokens_per_request) = 'integer'
               AND max_tokens_per_request BETWEEN 1 AND 1000000),
    last_active_at          TEXT,
    created_at              TEXT NOT NULL,
    updated_at              TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS ux_external_callers_token_hash
    ON external_callers (token_hash) WHERE token_hash IS NOT NULL;
CREATE INDEX IF NOT EXISTS ix_external_callers_name ON external_callers (name);

CREATE TABLE IF NOT EXISTS caller_script_permissions (
    principal_type  TEXT NOT NULL
        CHECK (principal_type IN ('external_caller', 'plugin')),
    principal_id    TEXT NOT NULL,
    registration_id TEXT NOT NULL
        REFERENCES registered_scripts (id) ON DELETE CASCADE,
    can_read        INTEGER NOT NULL DEFAULT 0 CHECK (can_read IN (0, 1)),
    can_trigger     INTEGER NOT NULL DEFAULT 0 CHECK (can_trigger IN (0, 1)),
    can_stop        INTEGER NOT NULL DEFAULT 0 CHECK (can_stop IN (0, 1)),
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL,
    PRIMARY KEY (principal_type, principal_id, registration_id)
);
CREATE INDEX IF NOT EXISTS ix_caller_script_permissions_registration
    ON caller_script_permissions (registration_id);

-- Unified gateway audit ledger (doc/01 §6.11/§6.12, doc/02 §13.1/§19.3).
-- Summaries only: never conversation prompts/completions, request bodies,
-- masked/plain credentials or tokens. `error_code` is a bounded machine code,
-- not free-form upstream text.
CREATE TABLE IF NOT EXISTS gateway_audit_ledger (
    id                     INTEGER PRIMARY KEY AUTOINCREMENT,
    created_at             TEXT NOT NULL,
    principal_type         TEXT NOT NULL
        CHECK (principal_type IN ('run_scoped_script', 'external_caller',
                                  'plugin', 'system')),
    principal_id           TEXT NOT NULL,
    entry_type             TEXT NOT NULL
        CHECK (entry_type IN ('ai_proxy', 'http_api', 'mcp', 'plugin_bridge')),
    action                 TEXT NOT NULL CHECK (length(action) BETWEEN 1 AND 100),
    target_model           TEXT,
    target_registration_id TEXT,
    upstream_provider      TEXT,
    upstream_model         TEXT,
    duration_ms            INTEGER
        CHECK (duration_ms IS NULL
               OR (typeof(duration_ms) = 'integer' AND duration_ms >= 0)),
    input_tokens           INTEGER
        CHECK (input_tokens IS NULL
               OR (typeof(input_tokens) = 'integer' AND input_tokens >= 0)),
    output_tokens          INTEGER
        CHECK (output_tokens IS NULL
               OR (typeof(output_tokens) = 'integer' AND output_tokens >= 0)),
    status_code            INTEGER NOT NULL
        CHECK (typeof(status_code) = 'integer' AND status_code BETWEEN 100 AND 599),
    error_code             TEXT CHECK (error_code IS NULL OR length(error_code) <= 100)
);
CREATE INDEX IF NOT EXISTS ix_gateway_audit_created_at
    ON gateway_audit_ledger (created_at);
CREATE INDEX IF NOT EXISTS ix_gateway_audit_principal
    ON gateway_audit_ledger (principal_type, principal_id, created_at);
CREATE INDEX IF NOT EXISTS ix_gateway_audit_entry
    ON gateway_audit_ledger (entry_type, created_at);

-- ---------------------------------------------------------------------------
-- Plugin KV storage (doc/02 §6.10/§13.1, protocol §6.6): per-registration
-- isolated persistent keyspace, 10 MiB total cap enforced by the application
-- (byte_size = UTF-8 bytes of key + JSON value text). Rows are deleted on
-- explicit clear/archive-with-clear, never by mere permission revocation or
-- package removal; a re-registered manifest ID gets a fresh UUID and fresh
-- keyspace.
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS plugin_kv_storage (
    registration_id TEXT NOT NULL
        REFERENCES registered_scripts (id) ON DELETE CASCADE,
    key             TEXT NOT NULL
        CHECK (length(key) BETWEEN 1 AND 128),
    value_json      TEXT NOT NULL
        CHECK (json_valid(value_json)),
    byte_size       INTEGER NOT NULL
        CHECK (typeof(byte_size) = 'integer' AND byte_size >= 0),
    updated_at      TEXT NOT NULL,
    PRIMARY KEY (registration_id, key)
);
CREATE INDEX IF NOT EXISTS ix_plugin_kv_storage_registration
    ON plugin_kv_storage (registration_id);

-- ---------------------------------------------------------------------------
-- Plugin on-demand action runs (doc/02 §6.10/§13.1, protocol §4): execution
-- summary, slot, timing, exit code and log path. Secret form values and raw
-- action payloads are never persisted in clear text; payload_summary_json
-- carries at most the payload object's key names.
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS plugin_action_runs (
    id                      TEXT PRIMARY KEY,
    registration_id         TEXT NOT NULL
        REFERENCES registered_scripts (id) ON DELETE CASCADE,
    action_id               TEXT NOT NULL,
    slot                    TEXT NOT NULL,
    target_registration_id  TEXT,
    payload_summary_json    TEXT
        CHECK (payload_summary_json IS NULL OR json_valid(payload_summary_json)),
    package_generation      INTEGER NOT NULL DEFAULT 0
        CHECK (package_generation >= 0),
    state                   TEXT NOT NULL
        CHECK (state IN ('running', 'succeeded', 'failed', 'timed_out',
                         'cancelled', 'interrupted')),
    exit_code               INTEGER,
    timed_out               INTEGER NOT NULL DEFAULT 0
        CHECK (timed_out IN (0, 1)),
    cancelled               INTEGER NOT NULL DEFAULT 0
        CHECK (cancelled IN (0, 1)),
    result_json             TEXT
        CHECK (result_json IS NULL OR json_valid(result_json)),
    log_path                TEXT,
    started_at              TEXT NOT NULL,
    finished_at             TEXT,
    duration_ms             INTEGER
        CHECK (duration_ms IS NULL OR duration_ms >= 0)
);
CREATE INDEX IF NOT EXISTS ix_plugin_action_runs_registration
    ON plugin_action_runs (registration_id, started_at);
CREATE INDEX IF NOT EXISTS ix_plugin_action_runs_active
    ON plugin_action_runs (registration_id) WHERE state = 'running';

-- ---------------------------------------------------------------------------
-- Application settings (doc/01 §6.10, doc/02 §13.1): key → JSON value;
-- export treats this table separately from registrations (doc/01 §6.9).
--
-- The appearance keys are constrained to their doc/02 §13.1 legal value
-- sets, every other key keeps the generic JSON KV behaviour. Legacy
-- prototype values (theme `tokyo-night`) are converted during config
-- import only (plan 4.1 owns that conversion) — the storage layer never
-- receives them raw.
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS settings (
    key        TEXT PRIMARY KEY,
    value_json TEXT NOT NULL
        CHECK (json_valid(value_json)),
    -- theme: system | built-in pair | plugin:<manifestId>:<themeId>
    CHECK (key <> 'theme'
           OR value_json IN ('"system"', '"notion-linear"', '"cyberpunk-2077"')
           OR value_json GLOB '"plugin:*"'),
    -- preferred light/dark theme: built-in pair or plugin theme — a
    -- concrete theme, never `system` (doc/04 §3/§15.1 下拉项)
    CHECK ((key <> 'preferred_light_theme' AND key <> 'preferred_dark_theme')
           OR value_json IN ('"notion-linear"', '"cyberpunk-2077"')
           OR value_json GLOB '"plugin:*"'),
    -- density: comfortable | compact (doc/04 §15.1: :root[data-density])
    CHECK (key <> 'density'
           OR value_json IN ('"comfortable"', '"compact"'))
);

-- First-start defaults (doc/02 §13.1 首启缺省, doc/04 §3): a fresh database
-- resolves theme / preferred themes / density with no application-side
-- fallback, and re-running the migration never overwrites stored choices.
INSERT OR IGNORE INTO settings (key, value_json) VALUES
    ('theme',                 '"system"'),
    ('preferred_light_theme', '"notion-linear"'),
    ('preferred_dark_theme',  '"cyberpunk-2077"'),
    ('density',               '"comfortable"');
