//! Which app IDs this lobby serves: a local list, optionally backed by the
//! control plane (same endpoint the relay's remote whitelist uses).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tracing::warn;

use crate::config::Config;

const ALLOW_ALL: &str = "*";
const MAX_APP_ID_LEN: usize = 64;
const ALLOWED_TTL: Duration = Duration::from_secs(300);
const DENIED_TTL: Duration = Duration::from_secs(30);

pub fn is_valid_app_id(app: &str) -> bool {
    !app.is_empty()
        && app.len() <= MAX_APP_ID_LEN
        && app.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

pub struct AppCheck {
    local: Vec<String>,
    remote: Option<Remote>,
    cache: Mutex<HashMap<String, (bool, Instant)>>,
}

struct Remote {
    endpoint: String,
    token: String,
    http: reqwest::Client,
}

impl AppCheck {
    pub fn new(config: &Config, http: reqwest::Client) -> Self {
        let local = config.apps.iter().map(|a| a.trim().to_string()).filter(|a| !a.is_empty()).collect();
        let remote = (!config.apps_endpoint.is_empty()).then(|| Remote {
            endpoint: config.apps_endpoint.trim_end_matches('/').to_string(),
            token: config.apps_token.clone(),
            http,
        });
        Self { local, remote, cache: Mutex::new(HashMap::new()) }
    }

    fn local_allows(&self, app: &str) -> bool {
        self.local.iter().any(|a| a == ALLOW_ALL || a == app)
    }

    pub async fn allows(&self, app: &str) -> bool {
        if !is_valid_app_id(app) {
            return false;
        }
        if self.local_allows(app) {
            return true;
        }
        let Some(remote) = &self.remote else {
            return false;
        };

        let now = Instant::now();
        if let Some(&(allowed, at)) = self.cache.lock().expect("app cache lock").get(app) {
            let ttl = if allowed { ALLOWED_TTL } else { DENIED_TTL };
            if now.duration_since(at) < ttl {
                return allowed;
            }
        }

        let url = format!("{}/{}", remote.endpoint, app);
        let allowed = match remote.http.get(&url).header("X-Relay-Token", &remote.token).send().await {
            Ok(res) if res.status().is_success() => true,
            Ok(res) if res.status() == reqwest::StatusCode::NOT_FOUND => false,
            Ok(res) => {
                warn!("app check for {app} returned {}; not caching", res.status());
                return false;
            }
            Err(e) => {
                warn!("app check for {app} failed: {e}; not caching");
                return false;
            }
        };
        self.cache.lock().expect("app cache lock").insert(app.to_string(), (allowed, now));
        allowed
    }
}
