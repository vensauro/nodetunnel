-- Per-app policy, JSON (see policy.rs). Apps without a row use DEFAULT_POLICY.
CREATE TABLE app_policies (
    app        TEXT PRIMARY KEY,
    policy     TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    updated_by TEXT NOT NULL
);

-- Bans. scope 'app' needs app; 'global' applies to every app.
-- target_kind 'player' (provider:subject) or 'ip' (address or CIDR range).
CREATE TABLE bans (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    scope       TEXT NOT NULL CHECK (scope IN ('app', 'global')),
    app         TEXT,
    target_kind TEXT NOT NULL CHECK (target_kind IN ('player', 'ip')),
    target      TEXT NOT NULL,
    reason      TEXT NOT NULL,
    author      TEXT NOT NULL,
    created_at  INTEGER NOT NULL,
    expires_at  INTEGER,               -- NULL = permanent
    lifted_at   INTEGER,               -- set when lifted early
    lifted_by   TEXT,
    CHECK ((scope = 'app') = (app IS NOT NULL))
);

CREATE INDEX bans_target ON bans (target_kind, target);
CREATE INDEX bans_created_at ON bans (created_at);

-- Who changed what, for policies and bans.
CREATE TABLE audit_log (
    id      INTEGER PRIMARY KEY AUTOINCREMENT,
    at      INTEGER NOT NULL,
    actor   TEXT NOT NULL,
    action  TEXT NOT NULL,
    app     TEXT,
    details TEXT NOT NULL              -- JSON
);

CREATE INDEX audit_log_at ON audit_log (at);
