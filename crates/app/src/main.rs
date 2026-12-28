#![cfg_attr(all(not(debug_assertions), target_os = "windows"), windows_subsystem = "windows")]

extern crate gpui_kit as gpui;

mod autostart;
mod daemon;
mod diagnostics;
mod firewall;
mod icon;
mod ipc;
mod plugin_host;
mod plugins;
mod popup_win32;
mod shell_menu;
mod single_instance;
mod tray;
mod ui;
mod updater;
mod win32_window;

use anyhow::Result;
use clap::Parser;
use daemon::{DaemonCommand, DaemonEvent};
use hyperdrop_core::{AccountStore, AppConfig, discovery, paths};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tray::{TrayAction, TrayState};
use ui::{MAIN_WINDOW_TITLE, NavPage, SEND_WINDOW_TITLE, SendUiMode, WindowKind};

#[derive(Parser, Debug)]
#[command(
    name = "hyperdrop",
    version,
    about = "HyperDrop (澎湃快传) — standalone Windows x64 file transfer & clipboard sync client"
)]
struct Cli {
    /// Run lightweight background host (daemon + native tray/menu bar + popups).
    #[arg(long)]
    daemon: bool,

    /// Internal UAC-elevated helper: configure Windows Defender Firewall inbound rules and exit.
    #[arg(long, hide = true)]
    configure_firewall: bool,

    /// Internal path to a caller-created file for returning elevated firewall details.
    #[arg(long, hide = true)]
    configure_firewall_err: Option<PathBuf>,

    /// Internal self-update helper: replace target executable with verified staged binary and relaunch.
    #[arg(long, hide = true)]
    apply_update: bool,

    /// Internal staged source binary path for `--apply-update`.
    #[arg(long, hide = true)]
    update_source: Option<PathBuf>,

    /// Internal installed target binary path for `--apply-update`.
    #[arg(long, hide = true)]
    update_target: Option<PathBuf>,

    /// Internal expected SHA-256 hex digest for `--apply-update`.
    #[arg(long, hide = true)]
    update_sha256: Option<String>,

    /// Internal parent PID to wait for before swapping executable in `--apply-update`.
    #[arg(long, hide = true)]
    update_wait_pid: Option<u32>,

    /// Internal repeated argument list passed to the relaunched binary after `--apply-update`.
    #[arg(long, hide = true)]
    update_relaunch_arg: Vec<String>,

    /// Open the main window directly on a page: home, plugins, settings, transfer, account, history, diagnostics, about.
    #[arg(long)]
    page: Option<String>,

    /// Compatibility alias for `--page settings`.
    #[arg(long)]
    settings: bool,

    /// Open the dedicated compact Send Files window, optionally preloaded with files/folders.
    #[arg(long, num_args = 0..)]
    send_ui: Option<Vec<PathBuf>>,

    /// Print status, active account, and discovered LAN Xiaomi devices.
    #[arg(long)]
    status: bool,

    /// Send one or more files directly to the first discovered Xiaomi device (headless CLI).
    #[arg(long, num_args = 1..)]
    send: Vec<PathBuf>,

    /// Open with synthetic demo preview data (1=Home, 2=Settings, 3=Account, 4=History, 5=Send InApp, 6=Send ContextMenu, 7=About, 8=Home Transfer, 9=Send Transfer, 10=Plugins).
    #[arg(long)]
    preview_step: Option<u8>,
}

fn main() -> Result<()> {
    win32_window::enable_dpi_awareness();
    let cli = Cli::parse();
    if cli.apply_update {
        let code = match (cli.update_source, cli.update_target, cli.update_sha256) {
            (Some(src), Some(dst), Some(sha)) => {
                match updater::run_apply_update_helper(
                    &src,
                    &dst,
                    &sha,
                    cli.update_wait_pid,
                    &cli.update_relaunch_arg,
                ) {
                    Ok(()) => 0,
                    Err(_) => 1,
                }
            }
            _ => 1,
        };
        std::process::exit(code);
    }
    if cli.configure_firewall {
        match firewall::apply_firewall_rules_elevated() {
            Ok(removed_blocks) => {
                if removed_blocks > 0
                    && let Some(ref detail_path) = cli.configure_firewall_err
                {
                    firewall::write_elevated_error_file(
                        detail_path,
                        &format!("removed_blocks={removed_blocks}"),
                    );
                }
                std::process::exit(0);
            }
            Err(err) => {
                if let Some(ref err_path) = cli.configure_firewall_err {
                    firewall::write_elevated_error_file(err_path, &err);
                }
                std::process::exit(1);
            }
        }
    }
    // Attach parent console ONLY for CLI commands in Windows Release builds.
    if cli.status || !cli.send.is_empty() {
        win32_window::attach_parent_console();
    }
    hyperdrop_core::common::logging::init_logging("info");
    updater::cleanup_after_update(updater::current_version());

    // Apply any verified staged update transparently on fresh startup (when no daemon is active).
    if cli.preview_step.is_none()
        && !cli.status
        && cli.send.is_empty()
        && !ipc::is_daemon_alive()
    {
        let relaunch_args: Vec<String> = std::env::args().skip(1).collect();
        if updater::try_apply_staged_update_on_startup(&relaunch_args) {
            return Ok(());
        }
    }

    let config = AppConfig::load();

    if cli.status {
        let rt = tokio::runtime::Runtime::new()?;
        rt.block_on(async move {
            let store = AccountStore::default_store();
            let active = store.active_record().ok().flatten();
            println!("Config file : {}", paths::config_file().display());
            println!("Receive dir : {}", config.receive_dir.display());
            println!("Clipboard   : {}", config.clipboard_sync_enabled);
            println!("Clip Popup  : {}", config.show_clipboard_popup);
            println!("Shell Menu  : {}", config.show_shell_menu);
            println!(
                "Account     : {}",
                active
                    .map(|a| format!("{} ({})", a.display_name(), a.profile.label()))
                    .unwrap_or_else(|| "not logged in".into())
            );
            let found = discovery::discover_all(Duration::from_secs(3))
                .await
                .unwrap_or_default();
            println!("LAN devices : {}", found.len());
            for ep in found {
                println!("  - {} ({}:{})", ep.name, ep.ip, ep.port);
            }
        });
        return Ok(());
    }

    if !cli.send.is_empty() {
        let rt = tokio::runtime::Runtime::new()?;
        let files = daemon::expand_send_paths(cli.send);
        rt.block_on(async move {
            anyhow::ensure!(!files.is_empty(), "未找到可发送的常规文件");
            let store = AccountStore::default_store();
            let Some((_, account)) = store.load_active().await? else {
                anyhow::bail!("请先登录小米账号（运行 GUI 完成扫码登录）");
            };
            let found = discovery::discover_all(Duration::from_secs(4)).await?;
            let Some(ep) = found.into_iter().next() else {
                anyhow::bail!("未在局域网发现小米设备");
            };
            let sess = hyperdrop_core::Session::connect(
                &account,
                &ep,
                hyperdrop_core::ConnectOptions {
                    device_name: config.device_name,
                    ..Default::default()
                },
            )
            .await?;
            let mishare = hyperdrop_core::mishare::MiShare::new(sess.clone(), "HyperDrop");
            let task = mishare.send_files(files);
            let summary = task.wait().await?;
            let _ = sess.close().await;
            println!(
                "Sent {} files ({} bytes)",
                summary.files.len(),
                summary.bytes
            );
            Ok::<_, anyhow::Error>(())
        })?;
        return Ok(());
    }

    // Keep Explorer classic context menu + SendTo shortcut synced to the current exe path (Windows).
    if cli.preview_step.is_none() {
        shell_menu::ensure_registered(config.show_shell_menu);
    }

    if cli.daemon {
        run_daemon_host(config);
        return Ok(());
    }

    // Dedicated compact Send Files window (Explorer right-click / SendTo / tray).
    if let Some(files) = cli.send_ui {
        let Some(send_guard) = single_instance::acquire_send() else {
            // Coalesce multi-select Explorer invocations into the single open Send Window.
            let _ = win32_window::focus_existing_window_by_title(SEND_WINDOW_TITLE);
            let _ = ipc::ping_existing_send(&files);
            return Ok(());
        };
        let mode = if files.is_empty() {
            SendUiMode::InApp
        } else {
            SendUiMode::ContextMenu
        };
        return ui::run_gui(
            config,
            WindowKind::Send { files, mode },
            None,
            Some(send_guard),
        );
    }

    // Synthetic preview mode for visual verification across all pages.
    if let Some(step) = cli.preview_step {
        let kind = match step {
            1 => WindowKind::Main(NavPage::Home),
            2 => WindowKind::Main(NavPage::General),
            3 => WindowKind::Main(NavPage::Account),
            4 => WindowKind::Main(NavPage::History),
            5 => WindowKind::Send {
                files: vec![
                    PathBuf::from("季度产品方案.pdf"),
                    PathBuf::from("旅行合影.jpg"),
                ],
                mode: SendUiMode::InApp,
            },
            6 => WindowKind::Send {
                files: vec![PathBuf::from("季度产品方案.pdf")],
                mode: SendUiMode::ContextMenu,
            },
            7 => WindowKind::Main(NavPage::About),
            8 => WindowKind::Main(NavPage::Home),
            9 => WindowKind::Send {
                files: vec![
                    PathBuf::from("fuxi-ota_full-OS4.0.2.0.XMCCNXM-user-17.0-20261227.zip"),
                ],
                mode: SendUiMode::ContextMenu,
            },
            10 => WindowKind::Main(NavPage::Plugins),
            _ => WindowKind::Main(NavPage::Home),
        };
        return ui::run_gui(config, kind, Some(step), None);
    }

    // Normal launch / `--page <slug>` / `--settings`: single Main window instance.
    let target_slug = cli
        .page
        .as_deref()
        .unwrap_or(if cli.settings { "settings" } else { "home" });
    let initial_page = NavPage::from_slug(target_slug);

    let Some(main_guard) = single_instance::acquire_settings() else {
        let _ = win32_window::focus_existing_window_by_title(MAIN_WINDOW_TITLE);
        let _ = ipc::ping_existing_main(initial_page.slug());
        return Ok(());
    };

    ui::run_gui(
        config,
        WindowKind::Main(initial_page),
        None,
        Some(main_guard),
    )
}

fn tray_state_from_config(cfg: &AppConfig) -> TrayState {
    TrayState {
        show_tray: cfg.show_tray_icon,
        clipboard_enabled: cfg.clipboard_sync_enabled,
        auto_open_folder: cfg.auto_open_folder_on_receive,
    }
}

/// True lightweight background host:
/// single-instance mutex + multi-device Tokio daemon + IPC server + native tray/menu bar + crisp popups.
fn run_daemon_host(config: AppConfig) {
    let Some(_daemon_guard) = single_instance::acquire_daemon() else {
        tracing::info!("daemon already running; exiting duplicate instance");
        return;
    };

    let shared_cfg = Arc::new(Mutex::new(config.clone()));
    let initial_tray = tray_state_from_config(&config);
    let popup_tx = popup_win32::spawn_popup_thread();
    let (tray_state_tx, tray_state_rx) = std::sync::mpsc::channel::<TrayState>();
    let (ipc_bcast_tx, _) = tokio::sync::broadcast::channel::<DaemonEvent>(128);
    let snapshot = Arc::new(Mutex::new(ipc::DaemonSnapshot::default()));

    let bcast_ev = ipc_bcast_tx.clone();
    let snap_ev = snapshot.clone();
    let popup_ev = popup_tx.clone();
    let tray_state_ev = tray_state_tx.clone();
    let cfg_ev = shared_cfg.clone();

    let handle = daemon::spawn_daemon_with_sink(
        config,
        move |ev: &DaemonEvent| {
            {
                let mut g = snap_ev.lock().unwrap_or_else(|e| e.into_inner());
                g.apply(ev);
            }
            let _ = bcast_ev.send(ev.clone());
            match ev {
                DaemonEvent::ConfigUpdated(cfg) => {
                    *cfg_ev.lock().unwrap_or_else(|e| e.into_inner()) = cfg.clone();
                    let _ = tray_state_ev.send(tray_state_from_config(cfg));
                    tray::wake_daemon_tray_loop();
                }
                DaemonEvent::TransferUpdated(snap) => {
                    if snap.as_ref().is_none_or(|s| s.show_popup) {
                        let _ = popup_ev.send(popup_win32::PopupUpdate::Transfer(snap.clone()));
                    }
                }
                DaemonEvent::ClipboardToast {
                    direction,
                    preview,
                    kind,
                    meta,
                    thumb_path,
                } => {
                    let _ = popup_ev.send(popup_win32::PopupUpdate::Clipboard(
                        popup_win32::ClipboardToastPayload {
                            direction: direction.clone(),
                            preview: preview.clone(),
                            kind: kind.clone(),
                            meta: meta.clone(),
                            thumb_path: thumb_path.clone(),
                        },
                    ));
                }
                DaemonEvent::Quit => {
                    tray::request_daemon_tray_exit();
                }
                _ => {}
            }
        },
        None,
    );

    let ipc_cmd_tx = handle.tx.clone();
    let ipc_bcast_srv = ipc_bcast_tx.clone();
    let snap_srv = snapshot.clone();
    let active_ipc_clients = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let active_ipc_srv = active_ipc_clients.clone();

    std::thread::Builder::new()
        .name("daemon-ipc-host".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("ipc runtime");
            rt.block_on(async move {
                let _ = ipc::run_server(
                    ipc_cmd_tx,
                    ipc_bcast_srv,
                    snap_srv,
                    active_ipc_srv,
                    |page| {
                        ipc::spawn_main_window(page);
                    },
                    |files| {
                        ipc::spawn_send_window(files);
                    },
                )
                .await;
            });
        })
        .expect("spawn ipc host");

    let _ = handle.tx.blocking_send(DaemonCommand::StartService);

    let tray_cmd_tx = handle.tx.clone();
    let tray_bcast_quit = ipc_bcast_tx.clone();
    let tray_cfg = shared_cfg.clone();
    let tray_state_live = tray_state_tx.clone();
    tray::run_daemon_tray_loop(initial_tray, tray_state_rx, move |action| match action {
        TrayAction::OpenHome => ipc::spawn_main_window("home"),
        TrayAction::OpenSend => ipc::spawn_send_window(&[]),
        TrayAction::OpenSettings => ipc::spawn_main_window("settings"),
        TrayAction::OpenDiagnostics => ipc::spawn_main_window("diagnostics"),
        TrayAction::ToggleClipboard => {
            let updated = {
                let mut g = tray_cfg.lock().unwrap_or_else(|e| e.into_inner());
                g.clipboard_sync_enabled = !g.clipboard_sync_enabled;
                g.clone()
            };
            let _ = tray_state_live.send(tray_state_from_config(&updated));
            let _ = tray_cmd_tx.blocking_send(DaemonCommand::UpdateConfig(updated));
        }
        TrayAction::ToggleAutoOpenFolder => {
            let updated = {
                let mut g = tray_cfg.lock().unwrap_or_else(|e| e.into_inner());
                g.auto_open_folder_on_receive = !g.auto_open_folder_on_receive;
                g.clone()
            };
            let _ = tray_state_live.send(tray_state_from_config(&updated));
            let _ = tray_cmd_tx.blocking_send(DaemonCommand::UpdateConfig(updated));
        }
        TrayAction::Quit => {
            ipc::remove_endpoint();
            let _ = tray_bcast_quit.send(DaemonEvent::Quit);
            let _ = tray_cmd_tx.blocking_send(DaemonCommand::Shutdown);
        }
    });

    ipc::remove_endpoint();
    // Wait briefly for connected Main/Send GPUI windows to receive DaemonEvent::Quit
    // and for the daemon runtime to finish closing sessions & P2P Wi-Fi Direct guards.
    let start = std::time::Instant::now();
    let hard_deadline = start + Duration::from_millis(750);
    let mut daemon_done = false;
    let mut wm_close_sent = false;
    while std::time::Instant::now() < hard_deadline {
        let clients_left = active_ipc_clients.load(std::sync::atomic::Ordering::Acquire);
        if !daemon_done {
            match handle.rx.recv_timeout(Duration::from_millis(30)) {
                Ok(_) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => daemon_done = true,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            }
        } else if clients_left > 0 {
            std::thread::sleep(Duration::from_millis(25));
        }
        let elapsed = start.elapsed();
        if !wm_close_sent && elapsed >= Duration::from_millis(180) {
            let _ = win32_window::close_existing_app_windows(&[
                MAIN_WINDOW_TITLE,
                SEND_WINDOW_TITLE,
            ]);
            wm_close_sent = true;
        }
        if daemon_done
            && active_ipc_clients.load(std::sync::atomic::Ordering::Acquire) == 0
            && elapsed >= Duration::from_millis(80)
        {
            break;
        }
    }
    if !wm_close_sent {
        let _ = win32_window::close_existing_app_windows(&[
            MAIN_WINDOW_TITLE,
            SEND_WINDOW_TITLE,
        ]);
    }
    drop(handle.rx);
}
