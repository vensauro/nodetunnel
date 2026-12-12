//! Decides which app IDs may use the relay.
//!
//! The local list comes from `WHITELIST`. When a remote endpoint is set, the
//! relay asks it instead. Remote checks run on spawned tasks and report back
//! over a channel, so a slow endpoint never stalls the relay loop. Answers are
//! cached, and concurrent checks for the same app share one request.

use std::collections::HashMap;
use std::time::{Duration, Instant};
use reqwest::StatusCode;
use tokio::sync::mpsc;
use tracing::warn;

/// `WHITELIST=*` allows every app. An empty whitelist allows none.
pub const ALLOW_ALL: &str = "*";

/// App IDs are limited to this length and to `[A-Za-z0-9_.-]`, so they are
/// safe to put in a URL path and in log lines.
pub const MAX_APP_ID_LEN: usize = 64;

const ALLOWED_TTL: Duration = Duration::from_secs(300);
const DENIED_TTL: Duration = Duration::from_secs(30);
const MAX_CACHE_ENTRIES: usize = 4096;
/// Remote requests in flight at once. Beyond this, new apps are turned away.
const MAX_IN_FLIGHT: usize = 32;

pub fn is_valid_app_id(app: &str) -> bool {
    !app.is_empty()
        && app.len() <= MAX_APP_ID_LEN
        && app.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

#[derive(Debug, PartialEq, Eq)]
pub enum Decision {
    Allowed,
    Denied,
    /// A remote check is running. The result arrives as a `RemoteResult`.
    Pending,
    /// Too many remote checks are already running.
    Busy,
}

/// The outcome of a remote check, sent back to the relay loop.
#[derive(Debug)]
pub struct RemoteResult {
    pub app: String,
    pub allowed: bool,
}

pub struct Whitelist {
    local: Vec<String>,
    remote: Option<Remote>,
    cache: HashMap<String, (bool, Instant)>,
    /// App ID → clients waiting for its remote check.
    waiting: HashMap<String, Vec<u64>>,
}

struct Remote {
    endpoint: String,
    token: String,
    http: reqwest::Client,
    results: mpsc::UnboundedSender<RemoteResult>,
}

impl Whitelist {
    /// A whitelist that only uses the local list.
    pub fn local(local: Vec<String>) -> Self {
        Self { local, remote: None, cache: HashMap::new(), waiting: HashMap::new() }
    }

    /// A whitelist that asks `endpoint` (`GET {endpoint}/{app_id}` with
    /// `X-Relay-Token`) and falls back to `local` when the request fails.
    pub fn remote(
        local: Vec<String>,
        endpoint: String,
        token: String,
        http: reqwest::Client,
        results: mpsc::UnboundedSender<RemoteResult>,
    ) -> Self {
        let endpoint = endpoint.trim_end_matches('/').to_string();
        Self {
            local,
            remote: Some(Remote { endpoint, token, http, results }),
            cache: HashMap::new(),
            waiting: HashMap::new(),
        }
    }

    pub fn allows_everything(&self) -> bool {
        self.remote.is_none() && self.local.iter().any(|a| a == ALLOW_ALL)
    }

    pub fn is_empty(&self) -> bool {
        self.remote.is_none() && self.local.is_empty()
    }

    fn check_local(&self, app: &str) -> bool {
        self.local.iter().any(|a| a == ALLOW_ALL || a == app)
    }

    /// Checks `app` for `client_id`. On `Pending`, the client is remembered and
    /// handed back by `complete` when the remote answers.
    pub fn check(&mut self, client_id: u64, app: &str, now: Instant) -> Decision {
        if !is_valid_app_id(app) {
            return Decision::Denied;
        }

        let Some(remote) = &self.remote else {
            return if self.check_local(app) { Decision::Allowed } else { Decision::Denied };
        };

        if let Some(&(allowed, at)) = self.cache.get(app) {
            let ttl = if allowed { ALLOWED_TTL } else { DENIED_TTL };
            if now.duration_since(at) < ttl {
                return if allowed { Decision::Allowed } else { Decision::Denied };
            }
        }

        if let Some(clients) = self.waiting.get_mut(app) {
            clients.push(client_id);
            return Decision::Pending;
        }

        if self.waiting.len() >= MAX_IN_FLIGHT {
            return Decision::Busy;
        }

        self.waiting.insert(app.to_string(), vec![client_id]);

        let request = remote.http
            .get(format!("{}/{}", remote.endpoint, app))
            .header("X-Relay-Token", &remote.token);
        let results = remote.results.clone();
        let app = app.to_string();
        let fallback = self.check_local(&app);

        tokio::spawn(async move {
            let allowed = match request.send().await {
                Ok(res) => match res.status() {
                    StatusCode::OK => true,
                    StatusCode::NOT_FOUND => false,
                    s => {
                        warn!("whitelist endpoint returned {} for {}, using local whitelist", s, app);
                        fallback
                    }
                },
                Err(e) => {
                    warn!("whitelist endpoint failed for {}, using local whitelist: {}", app, e);
                    fallback
                }
            };
            // The relay may be shutting down; nothing to do then.
            let _ = results.send(RemoteResult { app, allowed });
        });

        Decision::Pending
    }

    /// Records a remote answer and returns the clients that were waiting for it.
    pub fn complete(&mut self, result: &RemoteResult, now: Instant) -> Vec<u64> {
        if self.cache.len() >= MAX_CACHE_ENTRIES {
            self.cache.retain(|_, &mut (allowed, at)| {
                now.duration_since(at) < if allowed { ALLOWED_TTL } else { DENIED_TTL }
            });
            if self.cache.len() >= MAX_CACHE_ENTRIES {
                self.cache.clear();
            }
        }
        self.cache.insert(result.app.clone(), (result.allowed, now));
        self.waiting.remove(&result.app).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_ids_are_restricted_to_url_safe_characters() {
        assert!(is_valid_app_id("my_app-1.0"));
        assert!(is_valid_app_id("0b7c1c2e-6d3f-4f7e-9d0a-2b1f6c9e4a11"));
        assert!(!is_valid_app_id(""));
        assert!(!is_valid_app_id("../admin"));
        assert!(!is_valid_app_id("a?b=c"));
        assert!(!is_valid_app_id("app id"));
        assert!(!is_valid_app_id(&"a".repeat(MAX_APP_ID_LEN + 1)));
    }

    #[test]
    fn empty_local_whitelist_denies_everything() {
        let mut w = Whitelist::local(vec![]);
        assert_eq!(w.check(1, "game", Instant::now()), Decision::Denied);
    }

    #[test]
    fn star_allows_every_valid_app() {
        let mut w = Whitelist::local(vec![ALLOW_ALL.into()]);
        assert_eq!(w.check(1, "game", Instant::now()), Decision::Allowed);
        assert_eq!(w.check(1, "bad id", Instant::now()), Decision::Denied);
    }

    #[test]
    fn local_whitelist_matches_exactly() {
        let mut w = Whitelist::local(vec!["game".into()]);
        assert_eq!(w.check(1, "game", Instant::now()), Decision::Allowed);
        assert_eq!(w.check(1, "other", Instant::now()), Decision::Denied);
    }

    fn remote_whitelist() -> (Whitelist, mpsc::UnboundedReceiver<RemoteResult>) {
        let (tx, rx) = mpsc::unbounded_channel();
        // Port 9 (discard) on localhost: the request fails fast, which is fine,
        // these tests drive `complete` by hand.
        let w = Whitelist::remote(vec![], "http://127.0.0.1:9".into(), "t".into(), reqwest::Client::new(), tx);
        (w, rx)
    }

    #[tokio::test]
    async fn concurrent_checks_share_one_request_and_get_cached() {
        let (mut w, _rx) = remote_whitelist();
        let now = Instant::now();

        assert_eq!(w.check(1, "game", now), Decision::Pending);
        assert_eq!(w.check(2, "game", now), Decision::Pending);
        assert_eq!(w.waiting.len(), 1);

        let waiting = w.complete(&RemoteResult { app: "game".into(), allowed: true }, now);
        assert_eq!(waiting, vec![1, 2]);
        assert_eq!(w.check(3, "game", now), Decision::Allowed);
    }

    #[tokio::test]
    async fn denials_expire_sooner_than_approvals() {
        let (mut w, _rx) = remote_whitelist();
        let now = Instant::now();

        w.check(1, "denied", now);
        w.complete(&RemoteResult { app: "denied".into(), allowed: false }, now);
        assert_eq!(w.check(2, "denied", now), Decision::Denied);
        assert_eq!(w.check(3, "denied", now + DENIED_TTL), Decision::Pending);
    }

    #[tokio::test]
    async fn too_many_checks_in_flight_is_busy() {
        let (mut w, _rx) = remote_whitelist();
        let now = Instant::now();
        for i in 0..MAX_IN_FLIGHT {
            assert_eq!(w.check(i as u64, &format!("app{i}"), now), Decision::Pending);
        }
        assert_eq!(w.check(999, "one_more", now), Decision::Busy);
    }

    #[tokio::test]
    async fn remote_failure_falls_back_to_local() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut w = Whitelist::remote(
            vec!["game".into()], "http://127.0.0.1:9".into(), "t".into(), reqwest::Client::new(), tx,
        );
        assert_eq!(w.check(1, "game", Instant::now()), Decision::Pending);
        let result = rx.recv().await.unwrap();
        assert!(result.allowed);
    }
}
