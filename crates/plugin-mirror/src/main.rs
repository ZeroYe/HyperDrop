#![cfg_attr(all(not(debug_assertions), target_os = "windows"), windows_subsystem = "windows")]
//! HyperDrop Mirror (`hyperdrop-mirror`) — crash-isolated Xiaomi Mirror screen & app projection plugin.
mod audio;
mod decoder;
mod ipc_client;
mod ts_demux;
mod ui;
mod wfd;

use anyhow::Result;
use clap::Parser;
use std::net::Ipv4Addr;

#[derive(Parser, Debug)]
#[command(name = "hyperdrop-mirror", version, about = "HyperDrop 妙享桌面独立插件")]
struct Cli {
    /// Local loopback IPC port exposed by the HyperDrop daemon plugin host.
    #[arg(long)]
    ipc_port: Option<u16>,

    /// Target Xiaomi peer LAN IPv4 address.
    #[arg(long)]
    peer_ip: Option<Ipv4Addr>,

    /// Target Xiaomi peer Lyra port.
    #[arg(long)]
    peer_port: Option<u16>,

    /// Human-readable device name shown in the window header.
    #[arg(long)]
    peer_name: Option<String>,

    /// Optional Android package name to launch as a standalone app mirror window.
    #[arg(long)]
    package: Option<String>,

    /// Offline visual preview mode (no daemon connection required).
    #[arg(long)]
    preview: bool,
}

fn init_logging() {
    let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));

    #[cfg(target_os = "windows")]
    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let log_dir = std::path::PathBuf::from(local_app_data)
            .join("zeroye")
            .join("hyperdrop")
            .join("data")
            .join("logs");
        if std::fs::create_dir_all(&log_dir).is_ok() {
            if let Ok(file) = std::fs::File::create(log_dir.join("mirror.log")) {
                let _ = tracing_subscriber::fmt()
                    .with_env_filter(env_filter)
                    .with_ansi(false)
                    .with_writer(std::sync::Mutex::new(file))
                    .try_init();
                return;
            }
        }
    }

    let _ = tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .try_init();
}

fn main() -> Result<()> {
    init_logging();

    let cli = Cli::parse();
    ui::run_mirror_window(ui::LaunchConfig {
        ipc_port: cli.ipc_port,
        peer_ip: cli.peer_ip,
        peer_port: cli.peer_port,
        peer_name: cli.peer_name,
        package: cli.package,
        preview: cli.preview,
    })
}
