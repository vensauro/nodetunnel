//! Usage statistics per app and day, for the dashboard. Off unless
//! `ANALYTICS=true`.
//!
//! Only counters and "this player was active on this day" are stored, not a
//! log of events, and never an IP address.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};
use sqlx::SqliteConnection;

use crate::apps::is_valid_app_id;
use crate::bans::format_unix;
use crate::store::Store;

const DAY_SECS: i64 = 86_400;
/// How long rows naming a player are kept.
pub const PLAYER_RETENTION_DAYS: i64 = 30;
/// How long the anonymous counters are kept.
pub const STATS_RETENTION_DAYS: i64 = 400;

const MAX_LABEL_LEN: usize = 32;
const MAX_PLAYER_LEN: usize = 128;
const MAX_LIMITED_PLAYERS: i64 = 20;

type Counts = BTreeMap<String, u64>;

/// Counters a relay collected since its last delivered batch. Resent with
/// the same `seq` until a heartbeat succeeds.
#[derive(Debug, Clone, Deserialize)]
pub struct UsageBatch {
    pub boot_id: String,
    pub seq: i64,
    pub apps: Vec<AppUsage>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AppUsage {
    /// Empty for clients rejected before their app was known.
    pub app: String,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default)]
    pub rooms: u64,
    #[serde(default)]
    pub disconnects: Counts,
    #[serde(default)]
    pub rejected: Counts,
    #[serde(default)]
    pub limit_hits: Counts,
    #[serde(default)]
    pub limited_players: HashMap<String, u64>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct DayStats {
    /// `YYYY-MM-DD`, UTC.
    pub day: String,
    /// Distinct players by login provider.
    pub players: Counts,
    pub peak_players: u64,
    pub bytes: u64,
    pub rooms: u64,
    pub bans: u64,
    pub logins: Counts,
    pub tickets: Counts,
    pub disconnects: Counts,
    pub rejected: Counts,
    pub limit_hits: Counts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, sqlx::FromRow)]
pub struct LimitedPlayer {
    pub player: String,
    pub hits: i64,
}

fn day_of(now: i64) -> i64 {
    now.div_euclid(DAY_SECS)
}

fn to_i64(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

fn is_valid_label(label: &str) -> bool {
    !label.is_empty() && label.len() <= MAX_LABEL_LEN && label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// `device` in `device:1234`.
fn provider_of(player: &str) -> &str {
    player.split_once(':').map(|(p, _)| p).filter(|p| is_valid_label(p)).unwrap_or("other")
}

async fn add(conn: &mut SqliteConnection, app: &str, day: i64, metric: &str, label: &str, n: u64) -> Result<(), sqlx::Error> {
    if n == 0 {
        return Ok(());
    }
    // Saturates instead of turning into a float on overflow.
    sqlx::query(
        "INSERT INTO daily_stats (app, day, metric, label, value) VALUES (?, ?, ?, ?, ?)
         ON CONFLICT (app, day, metric, label) DO UPDATE SET
             value = value + min(excluded.value, 9223372036854775807 - value)",
    )
    .bind(app)
    .bind(day)
    .bind(metric)
    .bind(label)
    .bind(to_i64(n))
    .execute(conn)
    .await?;
    Ok(())
}

/// Marks `player` as active, counting them the first time each day.
async fn touch_player(conn: &mut SqliteConnection, app: &str, day: i64, player: &str, limit_hits: u64) -> Result<(), sqlx::Error> {
    let new = sqlx::query("INSERT INTO player_days (app, day, player) VALUES (?, ?, ?) ON CONFLICT DO NOTHING")
        .bind(app)
        .bind(day)
        .bind(player)
        .execute(&mut *conn)
        .await?
        .rows_affected() > 0;
    if new {
        add(&mut *conn, app, day, "players", provider_of(player), 1).await?;
    }
    if limit_hits > 0 {
        sqlx::query(
            "UPDATE player_days SET limit_hits = limit_hits + min(?, 9223372036854775807 - limit_hits)
             WHERE app = ? AND day = ? AND player = ?",
        )
        .bind(to_i64(limit_hits))
        .bind(app)
        .bind(day)
        .bind(player)
        .execute(conn)
        .await?;
    }
    Ok(())
}

impl Store {
    /// Counts something a player did: `metric` is `logins` or `tickets`.
    pub async fn count_player_action(&self, app: &str, player: &str, metric: &str, label: &str, now: i64) -> Result<(), sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        touch_player(&mut tx, app, day_of(now), player, 0).await?;
        add(&mut tx, app, day_of(now), metric, label, 1).await?;
        tx.commit().await
    }

    pub async fn count_limit_hit(&self, app: &str, player: &str, kind: &str, now: i64) -> Result<(), sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        touch_player(&mut tx, app, day_of(now), player, 1).await?;
        add(&mut tx, app, day_of(now), "limit_hits", kind, 1).await?;
        tx.commit().await
    }

    pub async fn count_ban(&self, app: Option<&str>, now: i64) -> Result<(), sqlx::Error> {
        let mut conn = self.pool.acquire().await?;
        add(&mut conn, app.unwrap_or(""), day_of(now), "bans", "", 1).await
    }

    /// Raises today's peak of each app to `players` if that is higher.
    pub async fn record_peaks(&self, players: &[(String, usize)], now: i64) -> Result<(), sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        for (app, n) in players.iter().filter(|(app, n)| *n > 0 && is_valid_app_id(app)) {
            sqlx::query(
                "INSERT INTO daily_stats (app, day, metric, label, value) VALUES (?, ?, 'peak_players', '', ?)
                 ON CONFLICT (app, day, metric, label) DO UPDATE SET value = excluded.value WHERE excluded.value > value",
            )
            .bind(app)
            .bind(day_of(now))
            .bind(i64::try_from(*n).unwrap_or(i64::MAX))
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await
    }

    /// Adds a relay's counters to today. Returns `false` for a batch that was
    /// already stored. Malformed entries are skipped: refusing the batch would
    /// make the relay resend it forever.
    pub async fn record_usage(&self, batch: &UsageBatch, now: i64) -> Result<bool, sqlx::Error> {
        let day = day_of(now);
        let mut tx = self.pool.begin().await?;
        let new = sqlx::query(
            "INSERT INTO usage_batches (boot_id, seq, at) VALUES (?, ?, ?)
             ON CONFLICT (boot_id) DO UPDATE SET seq = excluded.seq, at = excluded.at WHERE excluded.seq > seq",
        )
        .bind(&batch.boot_id)
        .bind(batch.seq)
        .bind(now)
        .execute(&mut *tx)
        .await?
        .rows_affected() > 0;
        if !new {
            return Ok(false);
        }

        for usage in batch.apps.iter().filter(|u| u.app.is_empty() || is_valid_app_id(&u.app)) {
            let app = &usage.app;
            add(&mut tx, app, day, "bytes", "", usage.bytes).await?;
            add(&mut tx, app, day, "rooms", "", usage.rooms).await?;
            for (metric, counts) in [
                ("disconnects", &usage.disconnects),
                ("rejected", &usage.rejected),
                ("limit_hits", &usage.limit_hits),
            ] {
                for (label, n) in counts.iter().filter(|(label, _)| is_valid_label(label)) {
                    add(&mut tx, app, day, metric, label, *n).await?;
                }
            }
            for (player, hits) in usage.limited_players.iter().filter(|(p, _)| !p.is_empty() && p.len() <= MAX_PLAYER_LEN) {
                touch_player(&mut tx, app, day, player, *hits).await?;
            }
        }
        tx.commit().await?;
        Ok(true)
    }

    /// The last `days` days of `app` up to today, oldest first, without gaps.
    pub async fn daily_stats(&self, app: &str, days: i64, now: i64) -> Result<Vec<DayStats>, sqlx::Error> {
        let today = day_of(now);
        let first = today - days + 1;
        let mut out: Vec<DayStats> = (first..=today)
            .map(|day| DayStats {
                day: format_unix(day * DAY_SECS).chars().take(10).collect(),
                ..DayStats::default()
            })
            .collect();

        let rows: Vec<(i64, String, String, i64)> = sqlx::query_as(
            "SELECT day, metric, label, value FROM daily_stats WHERE app = ? AND day BETWEEN ? AND ?",
        )
        .bind(app)
        .bind(first)
        .bind(today)
        .fetch_all(&self.pool)
        .await?;

        for (day, metric, label, value) in rows {
            let Some(stats) = usize::try_from(day - first).ok().and_then(|i| out.get_mut(i)) else { continue };
            let value = u64::try_from(value).unwrap_or(0);
            match metric.as_str() {
                "peak_players" => stats.peak_players = value,
                "bytes" => stats.bytes = value,
                "rooms" => stats.rooms = value,
                "bans" => stats.bans = value,
                "players" => { stats.players.insert(label, value); }
                "logins" => { stats.logins.insert(label, value); }
                "tickets" => { stats.tickets.insert(label, value); }
                "disconnects" => { stats.disconnects.insert(label, value); }
                "rejected" => { stats.rejected.insert(label, value); }
                "limit_hits" => { stats.limit_hits.insert(label, value); }
                _ => {}
            }
        }
        Ok(out)
    }

    /// Who hit limits most in the last `days` days (at most the retention).
    pub async fn limited_players(&self, app: &str, days: i64, now: i64) -> Result<Vec<LimitedPlayer>, sqlx::Error> {
        let first = day_of(now) - days.min(PLAYER_RETENTION_DAYS) + 1;
        sqlx::query_as(
            "SELECT player, SUM(limit_hits) AS hits FROM player_days
             WHERE app = ? AND day >= ? AND limit_hits > 0
             GROUP BY player ORDER BY hits DESC, player LIMIT ?",
        )
        .bind(app)
        .bind(first)
        .bind(MAX_LIMITED_PLAYERS)
        .fetch_all(&self.pool)
        .await
    }

    /// Deletes what is past its retention.
    pub async fn prune_stats(&self, now: i64) -> Result<(), sqlx::Error> {
        let today = day_of(now);
        sqlx::query("DELETE FROM player_days WHERE day <= ?")
            .bind(today - PLAYER_RETENTION_DAYS)
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM daily_stats WHERE day <= ?")
            .bind(today - STATS_RETENTION_DAYS)
            .execute(&self.pool)
            .await?;
        sqlx::query("DELETE FROM usage_batches WHERE at < ?")
            .bind(now - PLAYER_RETENTION_DAYS * DAY_SECS)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_798_675_200 + 3600; // 2026-12-31 01:00 UTC

    fn batch(seq: i64, app: &str, bytes: u64) -> UsageBatch {
        serde_json::from_value(serde_json::json!({
            "boot_id": "boot", "seq": seq,
            "apps": [{ "app": app, "bytes": bytes, "rejected": { "full": 1, "Bad Label": 5 } }],
        })).unwrap()
    }

    #[tokio::test]
    async fn resent_batches_count_once() {
        let store = Store::memory().await.unwrap();
        assert!(store.record_usage(&batch(1, "game", 10), NOW).await.unwrap());
        assert!(!store.record_usage(&batch(1, "game", 10), NOW).await.unwrap());
        assert!(store.record_usage(&batch(2, "game", 5), NOW).await.unwrap());

        let day = store.daily_stats("game", 1, NOW).await.unwrap().remove(0);
        assert_eq!(day.day, "2026-12-31");
        assert_eq!(day.bytes, 15);
        assert_eq!(day.rejected, Counts::from([("full".into(), 2)]));
    }

    #[tokio::test]
    async fn huge_counters_saturate() {
        let store = Store::memory().await.unwrap();
        store.record_usage(&batch(1, "game", u64::MAX), NOW).await.unwrap();
        store.record_usage(&batch(2, "game", u64::MAX), NOW).await.unwrap();
        assert_eq!(store.daily_stats("game", 1, NOW).await.unwrap()[0].bytes, i64::MAX as u64);
    }

    #[tokio::test]
    async fn players_count_once_a_day_and_peaks_only_rise() {
        let store = Store::memory().await.unwrap();
        for now in [NOW - DAY_SECS, NOW, NOW + 60] {
            store.count_player_action("game", "device:a", "logins", "device", now).await.unwrap();
        }
        for n in [3, 7, 2] {
            store.record_peaks(&[("game".into(), n)], NOW).await.unwrap();
        }

        let days = store.daily_stats("game", 3, NOW).await.unwrap();
        let players: Vec<u64> = days.iter().map(|d| d.players.values().sum()).collect();
        let logins: Vec<u64> = days.iter().map(|d| d.logins.values().sum()).collect();
        assert_eq!((players, logins), (vec![0, 1, 1], vec![0, 1, 2]));
        assert_eq!(days[2].peak_players, 7);
    }

    #[tokio::test]
    async fn player_rows_expire_before_the_counters() {
        let store = Store::memory().await.unwrap();
        store.count_limit_hit("game", "device:a", "tickets", NOW).await.unwrap();

        let last_day = NOW + (PLAYER_RETENTION_DAYS - 1) * DAY_SECS;
        store.prune_stats(last_day).await.unwrap();
        assert_eq!(store.limited_players("game", 90, last_day).await.unwrap(), [LimitedPlayer { player: "device:a".into(), hits: 1 }]);

        store.prune_stats(last_day + DAY_SECS).await.unwrap();
        let (rows,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM player_days").fetch_one(&store.pool).await.unwrap();
        assert_eq!(rows, 0);
        assert_eq!(store.daily_stats("game", 1, NOW).await.unwrap()[0].limit_hits["tickets"], 1);

        store.prune_stats(NOW + STATS_RETENTION_DAYS * DAY_SECS).await.unwrap();
        assert!(store.daily_stats("game", 1, NOW).await.unwrap()[0].limit_hits.is_empty());
    }
}
