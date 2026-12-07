#[cfg(windows)]
mod win_service;

use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use tokio_util::sync::CancellationToken;
use tracing::info;
use tracing_subscriber::EnvFilter;
use veloproxy_core::{AppConfig, ServiceRunner};

#[derive(Parser, Debug)]
#[command(name = "veloproxy-service", version, about = "VeloProxy background service daemon")]
struct Cli {
    /// Custom path to config.toml
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Run proxy in foreground (default when launched directly)
    Run,
    /// Run as a Windows Service (invoked by Windows Service Control Manager)
    Service,
    /// Install VeloProxy as a Windows Service (auto-start enabled)
    Install {
        /// Set service startup type to Manual instead of AutoStart
        #[arg(long)]
        manual: bool,
    },
    /// Uninstall the VeloProxy Windows Service
    Uninstall,
    /// Start the VeloProxy Windows Service
    Start,
    /// Stop the VeloProxy Windows Service
    Stop,
    /// Configure Windows Service auto-start (enable/disable)
    Autostart {
        #[arg(value_parser = ["on", "off"])]
        mode: String,
    },
    /// Query Windows Service status
    Status,
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let config_path = cli.config.unwrap_or_else(AppConfig::default_config_path);
    let status_path = config_path
        .parent()
        .map(|p| p.join("status.json"))
        .unwrap_or_else(AppConfig::default_status_path);

    match cli.command.unwrap_or(Command::Run) {
        Command::Run => run_foreground(config_path, status_path),
        Command::Service => {
            #[cfg(windows)]
            {
                win_service::run_as_windows_service()
            }
            #[cfg(not(windows))]
            {
                info!("Non-Windows platform detected; running in foreground mode");
                run_foreground(config_path, status_path)
            }
        }
        Command::Install { manual } => {
            #[cfg(windows)]
            {
                win_service::install_service(!manual)
            }
            #[cfg(not(windows))]
            {
                let _ = manual;
                anyhow::bail!("Windows Service installation is only supported on Windows (Linux/macOS systemd/launchd support coming soon)")
            }
        }
        Command::Uninstall => {
            #[cfg(windows)]
            {
                win_service::uninstall_service()
            }
            #[cfg(not(windows))]
            {
                anyhow::bail!("Windows Service management is only supported on Windows")
            }
        }
        Command::Start => {
            #[cfg(windows)]
            {
                win_service::start_service()
            }
            #[cfg(not(windows))]
            {
                anyhow::bail!("Windows Service management is only supported on Windows")
            }
        }
        Command::Stop => {
            #[cfg(windows)]
            {
                win_service::stop_service()
            }
            #[cfg(not(windows))]
            {
                anyhow::bail!("Windows Service management is only supported on Windows")
            }
        }
        Command::Autostart { mode } => {
            #[cfg(windows)]
            {
                win_service::set_service_autostart(mode == "on")
            }
            #[cfg(not(windows))]
            {
                let _ = mode;
                anyhow::bail!("Windows Service management is only supported on Windows")
            }
        }
        Command::Status => {
            #[cfg(windows)]
            {
                let st = win_service::query_service_status()?;
                println!("{st}");
                Ok(())
            }
            #[cfg(not(windows))]
            {
                anyhow::bail!("Windows Service management is only supported on Windows")
            }
        }
    }
}

fn run_foreground(config_path: PathBuf, status_path: PathBuf) -> Result<()> {
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async move {
        let shutdown = CancellationToken::new();
        let cancel_on_ctrl_c = shutdown.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                info!("Ctrl+C received, shutting down VeloProxy...");
                cancel_on_ctrl_c.cancel();
            }
        });

        let runner = ServiceRunner::new(config_path, status_path);
        runner.run(shutdown).await
    })
}
