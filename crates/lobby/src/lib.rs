//! The lobby: logs players in and hands out signed tickets for relays.
//! See `docs/design/player-auth.md`. Relays never depend on it.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::DefaultBodyLimit;
use axum::routing::{delete, get, post};
use axum::Router;
use tracing::{info, warn};

pub mod apps;
pub mod bans;
pub mod config;
pub mod device;
pub mod error;
pub mod limiter;
pub mod policy;
pub mod relays;
pub mod routes;
pub mod secrets;
pub mod state;
pub mod stats;
pub mod steam;
pub mod store;

pub use config::Config;
use state::{unix_now, AppState, State};
use store::Store;

/// Heartbeats carry room lists, so they get more room than other requests.
const MAX_BODY_BYTES: usize = 1024 * 1024;
const CLEANUP_INTERVAL: Duration = Duration::from_secs(60);

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(|| async { "ok" }))
        .route("/v1/auth/device/challenge", post(routes::auth::device_challenge))
        .route("/v1/auth/device/login", post(routes::auth::device_login))
        .route("/v1/auth/steam/login", post(routes::auth::steam_login))
        .route("/v1/auth/logout", post(routes::auth::logout))
        .route("/v1/rooms", get(routes::rooms::list).post(routes::rooms::create))
        .route("/v1/rooms/{code}/join", post(routes::rooms::join))
        .route("/v1/relays/heartbeat", post(routes::relays::heartbeat))
        .route("/v1/admin/apps/{app}/policy", get(routes::admin::get_policy).put(routes::admin::put_policy).delete(routes::admin::delete_policy))
        .route("/v1/admin/apps/{app}/stats", get(routes::admin::stats))
        .route("/v1/admin/apps/{app}/steam", get(routes::admin::get_steam).put(routes::admin::put_steam).delete(routes::admin::delete_steam))
        .route("/v1/admin/bans", get(routes::admin::list_bans).post(routes::admin::create_ban))
        .route("/v1/admin/bans/{id}", delete(routes::admin::lift_ban))
        .route("/v1/admin/audit", get(routes::admin::audit))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
}

pub async fn build_state(config: Config) -> Result<AppState, Box<dyn std::error::Error>> {
    let store = Store::connect(&config.database_url).await?;
    Ok(Arc::new(State::new(config, store)?))
}

pub async fn run(config: Config, shutdown: impl Future<Output = ()> + Send + 'static) -> Result<(), Box<dyn std::error::Error>> {
    let addr = config.bind_address.clone();
    if config.admin_token.is_empty() {
        info!("ADMIN_TOKEN is empty: the admin API (policies, bans) is off");
    }
    if config.relay_token.is_empty() {
        warn!("RELAY_TOKEN is empty: relay heartbeats are refused, so only RELAYS from config are used");
    }
    let state = build_state(config).await?;
    info!(
        "lobby issuing tickets as `{}` (public key {})",
        state.config.issuer_name,
        state.signer.public_key()?
    );

    let cleanup_state = state.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(CLEANUP_INTERVAL);
        loop {
            tick.tick().await;
            let now = Instant::now();
            cleanup_state.relays.prune(now);
            cleanup_state.challenges.prune(unix_now());
            cleanup_state.logins_per_ip.prune(now);
            cleanup_state.new_devices_per_ip.prune(now);
            cleanup_state.tickets_per_player.prune(now);
            cleanup_state.rooms_per_player.prune(now);
            if let Err(e) = cleanup_state.store.prune_sessions(unix_now()).await {
                warn!("pruning sessions failed: {e}");
            }
            // Also when analytics was turned off: old rows still expire.
            if let Err(e) = cleanup_state.store.prune_stats(unix_now()).await {
                warn!("pruning statistics failed: {e}");
            }
        }
    });

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    info!("lobby listening on http://{}", listener.local_addr()?);
    axum::serve(listener, router(state).into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(shutdown)
        .await?;
    Ok(())
}
