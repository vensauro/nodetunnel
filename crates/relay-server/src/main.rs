use std::error::Error;
use tokio::signal;
use tracing::error;
use tracing_subscriber::EnvFilter;

#[cfg(unix)]
async fn shutdown_signal() -> std::io::Result<()> {
    use signal::unix::{signal, SignalKind};

    let mut terminate = signal(SignalKind::terminate())?;
    let mut hangup = signal(SignalKind::hangup())?;

    tokio::select! {
        res = signal::ctrl_c() => res?,
        _ = terminate.recv() => {}
        _ = hangup.recv() => {}
    }

    Ok(())
}

#[cfg(not(unix))]
async fn shutdown_signal() -> std::io::Result<()> {
    signal::ctrl_c().await
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    // Load .env first so RUST_LOG can be set there.
    dotenvy::dotenv().ok();

    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info"));

    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .init();

    let config = relay_server::load_config("config.toml")?;

    relay_server::run(config, async {
        if let Err(e) = shutdown_signal().await {
            error!("failed to listen for shutdown signals: {}", e);
            std::future::pending::<()>().await;
        }
    }).await
}
