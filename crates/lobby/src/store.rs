//! Persistent data: devices, sessions, policies and bans (statistics are in
//! stats.rs). SQLite for now; the queries are
//! plain SQL so a Postgres backend can follow when one instance isn't enough.

use std::str::FromStr;

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::SqlitePool;

use crate::bans::{Ban, NewBan};

#[derive(Clone)]
pub struct Store {
    pub(crate) pool: SqlitePool,
}

#[derive(Debug, Clone)]
pub struct Session {
    pub player_id: String,
    pub app: String,
    pub trust: String,
}

impl Store {
    pub async fn connect(url: &str) -> Result<Self, sqlx::Error> {
        let options = SqliteConnectOptions::from_str(url)?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal);
        let pool = SqlitePoolOptions::new().max_connections(8).connect_with(options).await?;
        sqlx::migrate!("./migrations").run(&pool).await?;
        Ok(Self { pool })
    }

    /// An in-memory database, for tests.
    pub async fn memory() -> Result<Self, sqlx::Error> {
        // One connection: each in-memory connection is its own database.
        let pool = SqlitePoolOptions::new().max_connections(1).connect("sqlite::memory:").await?;
        sqlx::migrate!("./migrations").run(&pool).await?;
        Ok(Self { pool })
    }

    pub async fn device_exists(&self, id: &str) -> Result<bool, sqlx::Error> {
        let row: Option<(i64,)> = sqlx::query_as("SELECT 1 FROM devices WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.is_some())
    }

    /// Records a login, creating the device on first use.
    pub async fn touch_device(&self, id: &str, public_key: &[u8], now: i64) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO devices (id, public_key, created_at, last_login_at) VALUES (?, ?, ?, ?)
             ON CONFLICT (id) DO UPDATE SET last_login_at = excluded.last_login_at",
        )
        .bind(id)
        .bind(public_key)
        .bind(now)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn create_session(&self, token_hash: &str, s: &Session, now: i64, expires_at: i64) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO sessions (token_hash, player_id, app, trust, created_at, expires_at)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(token_hash)
        .bind(&s.player_id)
        .bind(&s.app)
        .bind(&s.trust)
        .bind(now)
        .bind(expires_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn session(&self, token_hash: &str, now: i64) -> Result<Option<Session>, sqlx::Error> {
        let row: Option<(String, String, String)> = sqlx::query_as(
            "SELECT player_id, app, trust FROM sessions WHERE token_hash = ? AND expires_at > ?",
        )
        .bind(token_hash)
        .bind(now)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|(player_id, app, trust)| Session { player_id, app, trust }))
    }

    pub async fn delete_session(&self, token_hash: &str) -> Result<(), sqlx::Error> {
        sqlx::query("DELETE FROM sessions WHERE token_hash = ?").bind(token_hash).execute(&self.pool).await?;
        Ok(())
    }

    pub async fn prune_sessions(&self, now: i64) -> Result<u64, sqlx::Error> {
        let res = sqlx::query("DELETE FROM sessions WHERE expires_at <= ?").bind(now).execute(&self.pool).await?;
        Ok(res.rows_affected())
    }

    /// Ends every session of `player`, in one app or all of them.
    pub async fn delete_sessions_of(&self, player: &str, app: Option<&str>) -> Result<u64, sqlx::Error> {
        let res = sqlx::query("DELETE FROM sessions WHERE player_id = ? AND (? IS NULL OR app = ?)")
            .bind(player)
            .bind(app)
            .bind(app)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected())
    }

    // Policies

    pub async fn policy(&self, app: &str) -> Result<Option<String>, sqlx::Error> {
        let row: Option<(String,)> = sqlx::query_as("SELECT policy FROM app_policies WHERE app = ?")
            .bind(app)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|(p,)| p))
    }

    pub async fn set_policy(&self, app: &str, policy_json: &str, actor: &str, now: i64) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO app_policies (app, policy, updated_at, updated_by) VALUES (?, ?, ?, ?)
             ON CONFLICT (app) DO UPDATE SET policy = excluded.policy,
                 updated_at = excluded.updated_at, updated_by = excluded.updated_by",
        )
        .bind(app)
        .bind(policy_json)
        .bind(now)
        .bind(actor)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn delete_policy(&self, app: &str) -> Result<bool, sqlx::Error> {
        let res = sqlx::query("DELETE FROM app_policies WHERE app = ?").bind(app).execute(&self.pool).await?;
        Ok(res.rows_affected() > 0)
    }

    // Steam

    pub async fn steam_app(&self, app: &str) -> Result<Option<SteamAppRow>, sqlx::Error> {
        sqlx::query_as("SELECT steam_app_id, encrypted_key, updated_at, updated_by FROM steam_apps WHERE app = ?")
            .bind(app)
            .fetch_optional(&self.pool)
            .await
    }

    pub async fn set_steam_app(&self, app: &str, steam_app_id: u32, encrypted_key: &str, actor: &str, now: i64) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO steam_apps (app, steam_app_id, encrypted_key, updated_at, updated_by) VALUES (?, ?, ?, ?, ?)
             ON CONFLICT (app) DO UPDATE SET steam_app_id = excluded.steam_app_id,
                 encrypted_key = excluded.encrypted_key,
                 updated_at = excluded.updated_at, updated_by = excluded.updated_by",
        )
        .bind(app)
        .bind(steam_app_id)
        .bind(encrypted_key)
        .bind(now)
        .bind(actor)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn delete_steam_app(&self, app: &str) -> Result<bool, sqlx::Error> {
        let res = sqlx::query("DELETE FROM steam_apps WHERE app = ?").bind(app).execute(&self.pool).await?;
        Ok(res.rows_affected() > 0)
    }

    // Bans

    const ACTIVE: &'static str = "lifted_at IS NULL AND (expires_at IS NULL OR expires_at > ?)";

    pub async fn create_ban(&self, ban: &NewBan, now: i64) -> Result<i64, sqlx::Error> {
        let expires_at = ban.expires_in_secs.map(|s| now.saturating_add(s));
        let target = ban.target.trim();
        let res = sqlx::query(
            "INSERT INTO bans (scope, app, target_kind, target, reason, author, created_at, expires_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&ban.scope)
        .bind(&ban.app)
        .bind(&ban.target_kind)
        .bind(target)
        .bind(&ban.reason)
        .bind(&ban.author)
        .bind(now)
        .bind(expires_at)
        .execute(&self.pool)
        .await?;
        Ok(res.last_insert_rowid())
    }

    pub async fn ban(&self, id: i64) -> Result<Option<Ban>, sqlx::Error> {
        sqlx::query_as("SELECT * FROM bans WHERE id = ?").bind(id).fetch_optional(&self.pool).await
    }

    /// Lifts an active ban. Returns `false` if it was not active.
    pub async fn lift_ban(&self, id: i64, by: &str, now: i64) -> Result<bool, sqlx::Error> {
        let res = sqlx::query(&format!("UPDATE bans SET lifted_at = ?, lifted_by = ? WHERE id = ? AND {}", Self::ACTIVE))
            .bind(now)
            .bind(by)
            .bind(id)
            .bind(now)
            .execute(&self.pool)
            .await?;
        Ok(res.rows_affected() > 0)
    }

    /// The active ban on `player` in `app` (app or global), if any.
    pub async fn player_ban(&self, player: &str, app: &str, now: i64) -> Result<Option<Ban>, sqlx::Error> {
        sqlx::query_as(&format!(
            "SELECT * FROM bans WHERE target_kind = 'player' AND target = ?
             AND (scope = 'global' OR app = ?) AND {} ORDER BY id LIMIT 1",
            Self::ACTIVE
        ))
        .bind(player)
        .bind(app)
        .bind(now)
        .fetch_optional(&self.pool)
        .await
    }

    /// Active IP bans for `app` (app or global). Matched in Rust, since
    /// targets can be ranges.
    pub async fn ip_bans(&self, app: &str, now: i64) -> Result<Vec<Ban>, sqlx::Error> {
        sqlx::query_as(&format!(
            "SELECT * FROM bans WHERE target_kind = 'ip' AND (scope = 'global' OR app = ?) AND {}",
            Self::ACTIVE
        ))
        .bind(app)
        .bind(now)
        .fetch_all(&self.pool)
        .await
    }

    /// Active player bans created since `since`, for relays to kick.
    pub async fn recent_player_bans(&self, since: i64, now: i64) -> Result<Vec<Ban>, sqlx::Error> {
        sqlx::query_as(&format!(
            "SELECT * FROM bans WHERE target_kind = 'player' AND created_at >= ? AND {} LIMIT 10000",
            Self::ACTIVE
        ))
        .bind(since)
        .bind(now)
        .fetch_all(&self.pool)
        .await
    }

    pub async fn list_bans(&self, app: Option<&str>, target: Option<&str>, active_only: bool, limit: i64, now: i64) -> Result<Vec<Ban>, sqlx::Error> {
        let active = if active_only { Self::ACTIVE } else { "? IS NOT NULL" };
        sqlx::query_as(&format!(
            "SELECT * FROM bans WHERE (? IS NULL OR app = ? OR scope = 'global')
             AND (? IS NULL OR target = ?) AND {active} ORDER BY id DESC LIMIT ?"
        ))
        .bind(app)
        .bind(app)
        .bind(target)
        .bind(target)
        .bind(now)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
    }

    // Audit log

    pub async fn audit(&self, actor: &str, action: &str, app: Option<&str>, details: &serde_json::Value, now: i64) -> Result<(), sqlx::Error> {
        sqlx::query("INSERT INTO audit_log (at, actor, action, app, details) VALUES (?, ?, ?, ?, ?)")
            .bind(now)
            .bind(actor)
            .bind(action)
            .bind(app)
            .bind(details.to_string())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    pub async fn list_audit(&self, app: Option<&str>, limit: i64) -> Result<Vec<AuditEntry>, sqlx::Error> {
        sqlx::query_as(
            "SELECT id, at, actor, action, app, details FROM audit_log
             WHERE (? IS NULL OR app = ?) ORDER BY id DESC LIMIT ?",
        )
        .bind(app)
        .bind(app)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
    }
}

#[derive(sqlx::FromRow)]
pub struct SteamAppRow {
    pub steam_app_id: u32,
    pub encrypted_key: String,
    pub updated_at: i64,
    pub updated_by: String,
}

#[derive(Debug, Clone, serde::Serialize, sqlx::FromRow)]
pub struct AuditEntry {
    pub id: i64,
    pub at: i64,
    pub actor: String,
    pub action: String,
    pub app: Option<String>,
    /// JSON text.
    pub details: String,
}
