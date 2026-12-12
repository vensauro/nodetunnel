-- Usage statistics (ANALYTICS=true). Days are days since the Unix epoch, UTC.
-- No IP addresses here.

-- Counters per app and day; they identify nobody. app '' = unknown app.
-- label splits a metric, e.g. the provider of a login.
CREATE TABLE daily_stats (
    app    TEXT NOT NULL,
    day    INTEGER NOT NULL,
    metric TEXT NOT NULL,
    label  TEXT NOT NULL,
    value  INTEGER NOT NULL,
    PRIMARY KEY (app, day, metric, label)
) WITHOUT ROWID;

CREATE INDEX daily_stats_day ON daily_stats (day);

-- Who was active on a day, and how often they hit a limit. Kept 30 days.
CREATE TABLE player_days (
    app        TEXT NOT NULL,
    day        INTEGER NOT NULL,
    player     TEXT NOT NULL,
    limit_hits INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (app, day, player)
) WITHOUT ROWID;

CREATE INDEX player_days_day ON player_days (day);

-- The last usage batch stored from each relay process, to ignore resends.
CREATE TABLE usage_batches (
    boot_id TEXT PRIMARY KEY,
    seq     INTEGER NOT NULL,
    at      INTEGER NOT NULL
);
