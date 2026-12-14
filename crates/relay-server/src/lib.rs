//! The NodeTunnel relay as a library, so it can run as the `relay-server`
//! binary or be embedded in another process (for example a Godot host).

#![warn(clippy::all)]
#![warn(clippy::pedantic)]
#![warn(rust_2018_idioms)]
#![warn(unused_qualifications)]

use std::error::Error;
use std::future::Future;
use std::net::{SocketAddr, ToSocketAddrs};
use tracing::{error, info};

pub mod config;
pub mod limits;
pub mod relay;
pub mod udp;

pub use config::loader::{load_config, Config};

use crate::limits::TrafficLimits;
use crate::relay::server::RelayServer;
use crate::udp::paper_interface::PaperInterface;

/// Binds the relay and serves until `shutdown` completes or the server fails.
/// Connected clients are told the relay is going away before this returns.
pub async fn run(config: Config, shutdown: impl Future<Output = ()>) -> Result<(), Box<dyn Error>> {
    let addr: SocketAddr = config.udp_bind_address
        .to_socket_addrs()?
        .next()
        .ok_or("Failed to resolve host name")?;

    let limits = TrafficLimits::from_config(&config);
    info!(
        "egress limits: {} B/s per client, {} B/s global, {} bytes/day gameplay + {} control, {}ms windows",
        limits.client_bytes_per_sec,
        limits.global_bytes_per_sec,
        limits.daily_bytes,
        limits.daily_control_bytes,
        limits.interval.as_millis()
    );

    let mut transport = PaperInterface::new(addr, limits).await?;
    transport.require_encryption = config.require_encryption;

    let direct_key = config::direct_key::load_or_create(&config.encryption_key_file)?;
    let mut server = RelayServer::new(transport, config).with_direct_key(direct_key);
    info!("relay server started on {}", addr);
    tokio::select! {
        res = server.run() => {
            if let Err(e) = res {
                error!("server error: {}", e);
            }
        }
        () = shutdown => {
            info!("shutdown requested");
        }
    }

    info!("shutting down server");
    server.cleanup().await;

    Ok(())
}
