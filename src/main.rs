use anyhow::Result;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{info, warn};

mod handlers;
mod models;
mod services;
mod utils;

use handlers::create_app;
use models::config::AppConfig;
use services::auth::AuthService;
use services::monitor::MonitorService;
use utils::logging::init_logging;

#[tokio::main]
async fn main() -> Result<()> {
    init_logging()?;

    info!("Starting ShaydZ Super Monitor v2.0 (Rust)");

    let config = AppConfig::load().unwrap_or_default();
    info!("Configuration loaded successfully");

    let monitor = Arc::new(RwLock::new(MonitorService::new(config.monitoring.clone())));
    let auth = Arc::new(AuthService::initialize(&config.security)?);
    let interval = config.monitoring.update_interval.clamp(1, 3600);
    tokio::spawn(background_monitor_loop(Arc::clone(&monitor), interval));
    let app = create_app(monitor, auth);
    let addr = SocketAddr::from(([127, 0, 0, 1], 5001));
    info!("Web server listening on http://{}", addr);

    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;

    Ok(())
}

async fn background_monitor_loop(monitor: Arc<RwLock<MonitorService>>, interval_secs: u64) {
    let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(interval_secs));

    loop {
        interval.tick().await;

        let mut monitor_guard = monitor.write().await;

        if let Err(e) = monitor_guard.update().await {
            warn!("Monitor update error: {}", e);
        }

        monitor_guard.learn_baseline();

        let (anomalies, has_anomaly) = monitor_guard.detect_anomalies();

        if has_anomaly {
            info!("Anomalies detected: {:?}", anomalies);
        }
    }
}
