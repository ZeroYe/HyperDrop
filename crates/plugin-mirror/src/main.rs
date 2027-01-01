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

fn main() -> Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .try_init();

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
