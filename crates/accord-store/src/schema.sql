-- Accord workspace schema v1. Applied by accord-store (embedded; a copy of
-- the Go internal/store/schema.sql plus the Rust port's two new columns,
-- jobs.attempt_base and attempts.token_hash, which accord-store also adds to
-- databases created by the Go build).
-- Journal: WAL. foreign_keys=ON. All writes go through the coordinator in
-- BEGIN IMMEDIATE transactions on a single writer connection.

CREATE TABLE IF NOT EXISTS meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
) STRICT;

-- Current records.
CREATE TABLE IF NOT EXISTS records (
  id           TEXT PRIMARY KEY,
  kind         TEXT NOT NULL,
  objective_id TEXT NOT NULL,
  key          TEXT,                 -- natural key, unique per (objective, kind) when set
  rev          INTEGER NOT NULL,
  state        TEXT NOT NULL,
  data         TEXT NOT NULL,        -- JSON
  created_at   TEXT NOT NULL,        -- RFC3339Nano UTC
  updated_at   TEXT NOT NULL,
  updated_by   TEXT NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS records_obj_kind ON records(objective_id, kind);
CREATE INDEX IF NOT EXISTS records_open_questions ON records(kind, state, objective_id)
    WHERE kind = 'question' AND state = 'open';
CREATE UNIQUE INDEX IF NOT EXISTS records_key ON records(objective_id, kind, key) WHERE key IS NOT NULL;

-- Immutable revisions: one row per (record, rev), including rev 1.
CREATE TABLE IF NOT EXISTS revisions (
  record_id  TEXT NOT NULL REFERENCES records(id),
  rev        INTEGER NOT NULL,
  state      TEXT NOT NULL,
  data       TEXT NOT NULL,
  actor      TEXT NOT NULL,
  request_id TEXT NOT NULL,
  event_seq  INTEGER NOT NULL,
  created_at TEXT NOT NULL,
  PRIMARY KEY (record_id, rev)
) STRICT;
CREATE TRIGGER IF NOT EXISTS revisions_no_update BEFORE UPDATE ON revisions
BEGIN SELECT RAISE(ABORT, 'revisions are immutable'); END;
CREATE TRIGGER IF NOT EXISTS revisions_no_delete BEFORE DELETE ON revisions
BEGIN SELECT RAISE(ABORT, 'revisions are immutable'); END;

-- Append-only application event log (the permanent history).
CREATE TABLE IF NOT EXISTS events (
  seq          INTEGER PRIMARY KEY AUTOINCREMENT,
  objective_id TEXT NOT NULL DEFAULT '',
  type         TEXT NOT NULL,
  record_id    TEXT NOT NULL DEFAULT '',
  record_rev   INTEGER NOT NULL DEFAULT 0,
  actor        TEXT NOT NULL,
  request_id   TEXT NOT NULL DEFAULT '',
  payload      TEXT,                 -- JSON
  at           TEXT NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS events_obj ON events(objective_id, seq);
CREATE TRIGGER IF NOT EXISTS events_no_update BEFORE UPDATE ON events
BEGIN SELECT RAISE(ABORT, 'events are append-only'); END;
CREATE TRIGGER IF NOT EXISTS events_no_delete BEFORE DELETE ON events
BEGIN SELECT RAISE(ABORT, 'events are append-only'); END;

-- Idempotency receipts: one per accepted report.
CREATE TABLE IF NOT EXISTS receipts (
  request_id   TEXT PRIMARY KEY,
  actor        TEXT NOT NULL,
  content_hash TEXT NOT NULL,        -- sha256 over canonical report content (excluding ack fields)
  receipt      TEXT NOT NULL,        -- JSON api.Receipt
  created_at   TEXT NOT NULL
) STRICT;

-- Independent, scoped consumer cursors (one per assignment / app subscription).
CREATE TABLE IF NOT EXISTS cursors (
  consumer     TEXT PRIMARY KEY,
  objective_id TEXT NOT NULL DEFAULT '',   -- '' = all objectives
  last_seq     INTEGER NOT NULL DEFAULT 0,
  updated_at   TEXT NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS assignments (
  id           TEXT PRIMARY KEY,
  objective_id TEXT NOT NULL,
  persona      TEXT NOT NULL,
  subject_id   TEXT NOT NULL,
  profile      TEXT NOT NULL,
  provider     TEXT NOT NULL,
  model        TEXT NOT NULL DEFAULT '',
  effort       TEXT NOT NULL DEFAULT '',
  session_id   TEXT NOT NULL DEFAULT '',
  state        TEXT NOT NULL,
  attempts     INTEGER NOT NULL DEFAULT 0,
  cost_usd     REAL NOT NULL DEFAULT 0,
  created_at   TEXT NOT NULL,
  agent        TEXT NOT NULL DEFAULT ''  -- the plan's agent name
) STRICT;
CREATE INDEX IF NOT EXISTS assignments_obj ON assignments(objective_id, persona, subject_id);

CREATE TABLE IF NOT EXISTS jobs (
  id            TEXT PRIMARY KEY,
  objective_id  TEXT NOT NULL,
  kind          TEXT NOT NULL,
  subject_id    TEXT NOT NULL,
  subject_rev   INTEGER NOT NULL DEFAULT 0,
  round         INTEGER NOT NULL DEFAULT 0,
  dedupe_key    TEXT NOT NULL UNIQUE,
  assignment_id TEXT NOT NULL REFERENCES assignments(id),
  state         TEXT NOT NULL,
  attempts      INTEGER NOT NULL DEFAULT 0,
  attempt_base  INTEGER NOT NULL DEFAULT 0,
  abandoned     INTEGER NOT NULL DEFAULT 0,  -- abandoned attempts since the last user retry
  max_attempts  INTEGER NOT NULL,
  not_before    TEXT NOT NULL,
  input         TEXT,
  error         TEXT NOT NULL DEFAULT '',
  created_at    TEXT NOT NULL,
  updated_at    TEXT NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS jobs_state ON jobs(state, not_before);
CREATE INDEX IF NOT EXISTS jobs_queue_order ON jobs(created_at,id) WHERE state='queued';
CREATE INDEX IF NOT EXISTS jobs_manager_due ON jobs(not_before,id) WHERE state='queued' AND kind='manage';
CREATE INDEX IF NOT EXISTS jobs_obj ON jobs(objective_id);

CREATE TABLE IF NOT EXISTS attempts (
  id               TEXT PRIMARY KEY,
  job_id           TEXT NOT NULL REFERENCES jobs(id),
  n                INTEGER NOT NULL,
  state            TEXT NOT NULL,
  owner            TEXT NOT NULL,
  session_id       TEXT NOT NULL DEFAULT '',
  request_id       TEXT NOT NULL UNIQUE,
  lease_expires_at TEXT NOT NULL,
  started_at       TEXT NOT NULL,
  ended_at         TEXT NOT NULL DEFAULT '',
  error            TEXT NOT NULL DEFAULT '',
  cost_usd         REAL NOT NULL DEFAULT 0,
  log              TEXT,              -- JSON model.ArtifactRef
  token_hash       TEXT NOT NULL DEFAULT '',  -- sha256 hex of the attempt's bearer token
  UNIQUE (job_id, n)
) STRICT;
CREATE INDEX IF NOT EXISTS attempts_state ON attempts(state);

-- Artifact index; bytes live in artifacts/<sha[0:2]>/<sha>.
CREATE TABLE IF NOT EXISTS artifacts (
  sha256     TEXT PRIMARY KEY,
  name       TEXT NOT NULL,
  media_type TEXT NOT NULL DEFAULT '',
  size       INTEGER NOT NULL,
  created_at TEXT NOT NULL
) STRICT;
