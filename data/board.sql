CREATE TABLE IF NOT EXISTS tasks (
    id            TEXT PRIMARY KEY,
    title         TEXT NOT NULL,
    body          TEXT NOT NULL DEFAULT '',
    kind          TEXT NOT NULL DEFAULT 'work',      -- goal | work
    status        TEXT NOT NULL,
    assignee      TEXT,
    priority      INTEGER NOT NULL DEFAULT 0,
    criteria      TEXT NOT NULL DEFAULT '[]',        -- JSON list of acceptance criteria
    checks        TEXT NOT NULL DEFAULT '[]',        -- JSON list of shell gate commands
    result        TEXT,
    evidence      TEXT,
    attempts      INTEGER NOT NULL DEFAULT 0,
    no_progress   INTEGER NOT NULL DEFAULT 0,
    backoff_until REAL NOT NULL DEFAULT 0,
    needs_human   INTEGER NOT NULL DEFAULT 0,
    checks_confirm TEXT NOT NULL DEFAULT '[]',       -- JSON list: why the reviewer must confirm the rewritten checks
    checks_pending TEXT NOT NULL DEFAULT '[]',       -- JSON list: a rewrite waiting for the owner's confirmation
    revision      INTEGER NOT NULL DEFAULT 1,
    created_by    TEXT,
    created_at    REAL NOT NULL,
    updated_at    REAL NOT NULL,
    started_at    REAL,
    completed_at  REAL
);
CREATE TABLE IF NOT EXISTS deps (
    task_id    TEXT NOT NULL,
    depends_on TEXT NOT NULL,
    PRIMARY KEY (task_id, depends_on)
);
CREATE TABLE IF NOT EXISTS comments (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id    TEXT NOT NULL,
    author     TEXT NOT NULL,
    body       TEXT NOT NULL,
    created_at REAL NOT NULL
);
CREATE TABLE IF NOT EXISTS runs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id     TEXT NOT NULL,
    worker      TEXT NOT NULL,
    status      TEXT NOT NULL,       -- running | submitted | blocked | stalled | turn_limit | error | refused
    turns       INTEGER NOT NULL DEFAULT 0,
    tool_calls  INTEGER NOT NULL DEFAULT 0,
    tokens_in   INTEGER NOT NULL DEFAULT 0,
    tokens_out  INTEGER NOT NULL DEFAULT 0,
    cost_usd    REAL NOT NULL DEFAULT 0,
    summary     TEXT,
    heartbeat   REAL,
    started_at  REAL NOT NULL,
    ended_at    REAL
);
