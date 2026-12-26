use anyhow::{ensure, Result};
use std::fs;
use tracing::info;
use tracing_subscriber::{fmt, layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};
pub fn init_logging() -> Result<()> {
    fs::create_dir_all("logs")?;
    ensure!(
        fs::symlink_metadata("logs")?.is_dir(),
        "Invalid log directory"
    );
    match fs::symlink_metadata("logs/app.log") {
        Ok(meta) => ensure!(meta.is_file(), "Invalid log file"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
        Err(e) => return Err(e.into()),
    }
    tracing_subscriber::registry()
        .with(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .with(fmt::layer().with_writer(std::io::stdout))
        .with(
            fmt::layer()
                .with_writer(|| -> Box<dyn std::io::Write> {
                    match fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open("logs/app.log")
                    {
                        Ok(file) => Box::new(file),
                        Err(_) => Box::new(std::io::stderr()),
                    }
                })
                .with_ansi(false)
                .json(),
        )
        .try_init()?;
    info!("Logging initialized");
    Ok(())
}
