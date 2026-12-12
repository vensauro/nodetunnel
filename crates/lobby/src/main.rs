use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() {
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();

    let config = match nodetunnel_lobby::Config::from_env() {
        Ok(config) => config,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };

    let shutdown = async {
        tokio::signal::ctrl_c().await.ok();
    };
    if let Err(e) = nodetunnel_lobby::run(config, shutdown).await {
        eprintln!("lobby failed: {e}");
        std::process::exit(1);
    }
}
