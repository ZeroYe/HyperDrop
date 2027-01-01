//! Authenticated local loopback IPC host exposed by the HyperDrop daemon to isolated
//! extension plugin processes (starting with `hyperdrop-mirror`).
//!
//! Security model:
//! - Listens exclusively on `127.0.0.1:0` (ephemeral loopback port).
//! - Each spawned plugin process receives a single-use, 60-second-expiring 256-bit random
//!   secret exclusively via the `HYPERDROP_PLUGIN_TOKEN` environment variable (never CLI args).
//! - Connection handshake performs a fresh per-connection 256-bit random challenge nonce and
//!   verifies the SHA-256 response in constant time (`verify_auth_response`).
//! - On plugin crash / socket EOF, every active Xiaomi Mirror `Screen` opened by that plugin
//!   connection is closed automatically so phone virtual displays never leak.

use anyhow::{Context, Result, bail};
use hyperdrop_core::{
    Account, AppConfig, ConnectOptions, Session,
    config::ThemePreference,
    desktop::{AppOptions, MouseAction, Screen, ScreenConfiguration, ScreenEvent},
    discovery::DeviceEndpoint,
};
use hyperdrop_plugin_ipc::{
    MAX_PLUGIN_IPC_LINE_BYTES, MIRROR_PLUGIN_ID, MirrorScreenInfo, PLUGIN_PROTOCOL_VERSION,
    PLUGIN_TOKEN_ENV, PluginClientMsg, PluginDeviceInfo, PluginHostMsg, PluginPhoneApp,
    verify_auth_response,
};
use rand::{RngCore, rngs::OsRng};
use std::{
    collections::{BTreeMap, HashMap},
    net::Ipv4Addr,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{broadcast, mpsc, watch},
};

type PeerKey = (Ipv4Addr, u16);

const TOKEN_TTL: Duration = Duration::from_secs(60);

struct IssuedToken {
    plugin_id: String,
    expires_at: Instant,
}

#[derive(Default)]
struct PluginHostState {
    devices: BTreeMap<PeerKey, DeviceEndpoint>,
    sessions: BTreeMap<PeerKey, Session>,
    account: Option<Account>,
    device_name: String,
    is_dark: bool,
    accent_rgb: u32,
}

impl PluginHostState {
    fn snapshot_devices(&self) -> Vec<PluginDeviceInfo> {
        let mut by_key: BTreeMap<PeerKey, PluginDeviceInfo> = BTreeMap::new();
        for (&(ip, port), ep) in &self.devices {
            let connected = self
                .sessions
                .get(&(ip, port))
                .is_some_and(|s| !s.is_closed());
            by_key.insert(
                (ip, port),
                PluginDeviceInfo {
                    ip,
                    port,
                    name: ep.name.clone(),
                    device_type: ep.device_type,
                    connected,
                },
            );
        }
        // Also surface any connected session not currently in mDNS cache.
        for (&(ip, port), sess) in &self.sessions {
            if sess.is_closed() {
                continue;
            }
            by_key.entry((ip, port)).or_insert_with(|| PluginDeviceInfo {
                ip,
                port,
                name: format!("小米设备 ({ip})"),
                device_type: 1,
                connected: true,
            });
        }
        by_key.into_values().collect()
    }
}

#[derive(Clone)]
pub struct PluginHostHandle {
    port: u16,
    state: Arc<Mutex<PluginHostState>>,
    tokens: Arc<Mutex<HashMap<String, IssuedToken>>>,
    devices_bcast: broadcast::Sender<Vec<PluginDeviceInfo>>,
    shutdown_tx: watch::Sender<bool>,
}

impl PluginHostHandle {
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Issue a single-use 256-bit launch secret scoped to `plugin_id`.
    pub fn issue_launch_token(&self, plugin_id: &str) -> String {
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        let token = hex::encode(bytes);
        let now = Instant::now();
        let mut guard = self.tokens.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, v| v.expires_at > now);
        guard.insert(
            token.clone(),
            IssuedToken {
                plugin_id: plugin_id.to_string(),
                expires_at: now + TOKEN_TTL,
            },
        );
        token
    }

    pub fn sync_config(&self, cfg: &AppConfig) {
        let is_dark = matches!(cfg.theme_mode, ThemePreference::Dark);
        let accent_rgb = cfg.accent_color.rgb_hex(is_dark);
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.device_name = cfg.device_name.clone();
        g.is_dark = is_dark;
        g.accent_rgb = accent_rgb;
    }

    pub fn set_account(&self, account: Option<Account>) {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.account = account;
    }

    pub fn sync_devices_and_sessions(
        &self,
        devices: Vec<DeviceEndpoint>,
        sessions: Vec<(PeerKey, Session)>,
    ) {
        let snapshot = {
            let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
            g.devices.clear();
            for ep in devices {
                g.devices.entry((ep.ip, ep.port)).or_insert(ep);
            }
            g.sessions.clear();
            for (k, s) in sessions {
                if !s.is_closed() {
                    g.sessions.insert(k, s);
                }
            }
            g.snapshot_devices()
        };
        let _ = self.devices_bcast.send(snapshot);
    }

    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
    }
}

/// Bind and spawn the daemon-side authenticated plugin IPC server on `127.0.0.1:0`.
pub async fn spawn_plugin_host(initial_cfg: &AppConfig) -> Result<PluginHostHandle> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .context("绑定本地插件 IPC 监听端口失败")?;
    let port = listener.local_addr()?.port();

    let is_dark = matches!(initial_cfg.theme_mode, ThemePreference::Dark);
    let accent_rgb = initial_cfg.accent_color.rgb_hex(is_dark);
    let state = Arc::new(Mutex::new(PluginHostState {
        devices: BTreeMap::new(),
        sessions: BTreeMap::new(),
        account: None,
        device_name: initial_cfg.device_name.clone(),
        is_dark,
        accent_rgb,
    }));
    let tokens: Arc<Mutex<HashMap<String, IssuedToken>>> = Arc::new(Mutex::new(HashMap::new()));
    let (devices_bcast, _) = broadcast::channel::<Vec<PluginDeviceInfo>>(32);
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let next_handle = Arc::new(AtomicU64::new(1));

    tracing::info!("plugin host IPC listening on 127.0.0.1:{port}");

    let handle = PluginHostHandle {
        port,
        state: state.clone(),
        tokens: tokens.clone(),
        devices_bcast: devices_bcast.clone(),
        shutdown_tx,
    };

    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = wait_shutdown(&mut shutdown_rx) => {
                    tracing::info!("plugin host IPC shutting down");
                    break;
                }
                accepted = listener.accept() => {
                    let (stream, _) = match accepted {
                        Ok(pair) => pair,
                        Err(e) => {
                            tracing::warn!("plugin host accept error: {e}");
                            continue;
                        }
                    };
                    let _ = stream.set_nodelay(true);
                    let st = state.clone();
                    let toks = tokens.clone();
                    let bcast = devices_bcast.subscribe();
                    let srx = shutdown_rx.clone();
                    let nh = next_handle.clone();
                    tokio::spawn(async move {
                        handle_plugin_client(stream, st, toks, bcast, srx, nh).await;
                    });
                }
            }
        }
    });

    Ok(handle)
}

/// Launch `hyperdrop-mirror` as a detached child process with an ephemeral env-var token.
pub fn spawn_mirror_plugin(
    host: &PluginHostHandle,
    exe_path: &Path,
    peer: Option<&DeviceEndpoint>,
    package: Option<&str>,
) -> Result<()> {
    if !exe_path.is_file() {
        bail!("未找到投屏插件可执行文件：{}", exe_path.display());
    }
    let token = host.issue_launch_token(MIRROR_PLUGIN_ID);
    let mut cmd = std::process::Command::new(exe_path);
    cmd.args(["--ipc-port", &host.port().to_string()]);
    if let Some(ep) = peer {
        cmd.args([
            "--peer-ip",
            &ep.ip.to_string(),
            "--peer-port",
            &ep.port.to_string(),
            "--peer-name",
            &ep.name,
        ]);
    }
    if let Some(pkg) = package
        && !pkg.trim().is_empty()
    {
        cmd.args(["--package", pkg.trim()]);
    }
    // Pass launch secret strictly via environment variable, never CLI args.
    cmd.env(PLUGIN_TOKEN_ENV, token);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NEW_PROCESS_GROUP so plugin process lifecycle stays isolated.
        cmd.creation_flags(0x0000_0200);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    cmd.spawn()
        .with_context(|| format!("启动投屏插件失败：{}", exe_path.display()))?;
    Ok(())
}

struct ActiveMirror {
    screen: Screen,
    owned_session: Option<Session>,
    events_task: tokio::task::JoinHandle<()>,
}

impl ActiveMirror {
    async fn close_cleanly(self) {
        self.events_task.abort();
        let _ = tokio::time::timeout(Duration::from_secs(4), self.screen.close()).await;
        if let Some(sess) = self.owned_session {
            let _ = tokio::time::timeout(Duration::from_secs(2), sess.close()).await;
        }
    }
}

async fn wait_shutdown(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
}

fn to_mirror_info(cfg: &ScreenConfiguration) -> MirrorScreenInfo {
    MirrorScreenInfo {
        screen_id: cfg.screen_id,
        session_id: cfg.session_id,
        width: cfg.width,
        height: cfg.height,
        real_width: cfg.real_width,
        real_height: cfg.real_height,
        landscape: cfg.landscape,
        app_name: cfg.app_name.clone(),
        supports_volume: cfg.supports_volume,
        volume_value: cfg.volume_value,
    }
}

async fn handle_plugin_client(
    stream: TcpStream,
    state: Arc<Mutex<PluginHostState>>,
    tokens: Arc<Mutex<HashMap<String, IssuedToken>>>,
    mut devices_rx: broadcast::Receiver<Vec<PluginDeviceInfo>>,
    mut shutdown_rx: watch::Receiver<bool>,
    next_handle: Arc<AtomicU64>,
) {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut line_buf = Vec::with_capacity(4096);

    // Step 1: Receive HelloInit
    let init_msg = match tokio::time::timeout(
        Duration::from_secs(4),
        read_bounded_line(&mut reader, &mut line_buf),
    )
    .await
    {
        Ok(Ok(n)) if n > 0 => match serde_json::from_slice::<PluginClientMsg>(&line_buf) {
            Ok(msg) => msg,
            Err(_) => return,
        },
        _ => return,
    };

    let (plugin_id, plugin_version) = match init_msg {
        PluginClientMsg::HelloInit {
            protocol_version,
            plugin_id,
            plugin_version,
        } => {
            if protocol_version != PLUGIN_PROTOCOL_VERSION {
                let _ = send_json_line(
                    &mut write_half,
                    &PluginHostMsg::HelloRejected {
                        reason: format!(
                            "协议版本不兼容（宿主 v{PLUGIN_PROTOCOL_VERSION}，插件 v{protocol_version}）"
                        ),
                    },
                )
                .await;
                return;
            }
            (plugin_id, plugin_version)
        }
        _ => {
            let _ = send_json_line(
                &mut write_half,
                &PluginHostMsg::HelloRejected {
                    reason: "非法握手序列".into(),
                },
            )
            .await;
            return;
        }
    };

    // Step 2: Issue fresh per-connection 256-bit challenge nonce
    let mut nonce_bytes = [0u8; 32];
    OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = hex::encode(nonce_bytes);
    if send_json_line(
        &mut write_half,
        &PluginHostMsg::HelloChallenge {
            protocol_version: PLUGIN_PROTOCOL_VERSION,
            host_version: crate::updater::current_version().to_string(),
            nonce: nonce.clone(),
        },
    )
    .await
    .is_err()
    {
        return;
    }

    // Step 3: Verify HelloAuth challenge response in constant time & consume single-use token
    line_buf.clear();
    let auth_msg = match tokio::time::timeout(
        Duration::from_secs(4),
        read_bounded_line(&mut reader, &mut line_buf),
    )
    .await
    {
        Ok(Ok(n)) if n > 0 => match serde_json::from_slice::<PluginClientMsg>(&line_buf) {
            Ok(msg) => msg,
            Err(_) => return,
        },
        _ => return,
    };

    let response = match auth_msg {
        PluginClientMsg::HelloAuth { response } => response,
        _ => {
            let _ = send_json_line(
                &mut write_half,
                &PluginHostMsg::HelloRejected {
                    reason: "缺少认证响应".into(),
                },
            )
            .await;
            return;
        }
    };

    let matched = {
        let now = Instant::now();
        let mut guard = tokens.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, v| v.expires_at > now);
        let hit = guard
            .iter()
            .find(|(tok, info)| {
                info.plugin_id == plugin_id && verify_auth_response(tok, &nonce, &response)
            })
            .map(|(tok, _)| tok.clone());
        if let Some(tok) = hit {
            guard.remove(&tok);
            true
        } else {
            false
        }
    };

    if !matched {
        tracing::warn!("plugin host rejected unauthenticated plugin_id={plugin_id:?}");
        let _ = send_json_line(
            &mut write_half,
            &PluginHostMsg::HelloRejected {
                reason: "插件鉴权失败或令牌已过期，请从 HyperDrop 重新启动插件".into(),
            },
        )
        .await;
        return;
    }

    tracing::info!("plugin host authenticated plugin_id={plugin_id} v{plugin_version}");

    let (devices, is_dark, accent_rgb) = {
        let g = state.lock().unwrap_or_else(|e| e.into_inner());
        (g.snapshot_devices(), g.is_dark, g.accent_rgb)
    };
    if send_json_line(
        &mut write_half,
        &PluginHostMsg::HelloOk {
            devices,
            is_dark,
            accent_rgb,
        },
    )
    .await
    .is_err()
    {
        return;
    }

    let (out_tx, mut out_rx) = mpsc::channel::<PluginHostMsg>(128);
    let writer_task = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            let is_shutdown = matches!(msg, PluginHostMsg::HostShutdown);
            if send_json_line(&mut write_half, &msg).await.is_err() {
                break;
            }
            if is_shutdown {
                break;
            }
        }
    });

    let active_mirrors: Arc<tokio::sync::Mutex<HashMap<u64, ActiveMirror>>> =
        Arc::new(tokio::sync::Mutex::new(HashMap::new()));

    loop {
        line_buf.clear();
        tokio::select! {
            _ = wait_shutdown(&mut shutdown_rx) => {
                let _ = out_tx.send(PluginHostMsg::HostShutdown).await;
                break;
            }
            bcast = devices_rx.recv() => {
                match bcast {
                    Ok(devs) => {
                        let _ = out_tx.try_send(PluginHostMsg::DevicesUpdated { devices: devs });
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            read_res = read_bounded_line(&mut reader, &mut line_buf) => {
                let Ok(n) = read_res else { break; };
                if n == 0 {
                    break;
                }
                let Ok(msg) = serde_json::from_slice::<PluginClientMsg>(&line_buf) else {
                    continue;
                };
                match msg {
                    PluginClientMsg::ListDevices => {
                        let devs = state.lock().unwrap_or_else(|e| e.into_inner()).snapshot_devices();
                        let _ = out_tx.send(PluginHostMsg::DevicesUpdated { devices: devs }).await;
                    }
                    PluginClientMsg::StartMirror { peer_ip, peer_port, package } => {
                        let state_c = state.clone();
                        let mirrors_c = active_mirrors.clone();
                        let out_c = out_tx.clone();
                        let nh_c = next_handle.clone();
                        tokio::spawn(async move {
                            handle_start_mirror(state_c, mirrors_c, out_c, nh_c, peer_ip, peer_port, package).await;
                        });
                    }
                    PluginClientMsg::StopMirror { session_handle } => {
                        let removed = active_mirrors.lock().await.remove(&session_handle);
                        if let Some(m) = removed {
                            m.close_cleanly().await;
                        }
                    }
                    PluginClientMsg::ListRecentApps { peer_ip, peer_port } => {
                        let state_c = state.clone();
                        let out_c = out_tx.clone();
                        tokio::spawn(async move {
                            match resolve_or_connect_session(&state_c, peer_ip, peer_port).await {
                                Ok((sess, _, owns)) => {
                                    match sess.recent_apps().await {
                                        Ok(apps) => {
                                            let mapped = apps
                                                .into_iter()
                                                .map(|a| PluginPhoneApp {
                                                    package: a.package,
                                                    name: a.name,
                                                })
                                                .collect();
                                            let _ = out_c.send(PluginHostMsg::RecentApps {
                                                peer_ip,
                                                peer_port,
                                                apps: mapped,
                                            }).await;
                                        }
                                        Err(err) => {
                                            let _ = out_c.send(PluginHostMsg::MirrorError {
                                                session_handle: None,
                                                message: format!("获取手机应用列表失败：{err:#}"),
                                            }).await;
                                        }
                                    }
                                    if owns {
                                        let _ = sess.close().await;
                                    }
                                }
                                Err(err) => {
                                    let _ = out_c.send(PluginHostMsg::MirrorError {
                                        session_handle: None,
                                        message: format!("{err:#}"),
                                    }).await;
                                }
                            }
                        });
                    }
                    PluginClientMsg::Mouse { session_handle, action, x, y, state: btn_state, scroll_delta } => {
                        if let Some(act) = MouseAction::from_u32(action) {
                            let screen = active_mirrors.lock().await.get(&session_handle).map(|m| m.screen.clone());
                            if let Some(screen) = screen {
                                tokio::spawn(async move {
                                    let _ = screen.mouse(act, x, y, btn_state, scroll_delta).await;
                                });
                            }
                        }
                    }
                    PluginClientMsg::Key { session_handle, code, down, meta } => {
                        let screen = active_mirrors.lock().await.get(&session_handle).map(|m| m.screen.clone());
                        if let Some(screen) = screen {
                            tokio::spawn(async move {
                                let _ = screen.key(code, down, meta).await;
                            });
                        }
                    }
                    PluginClientMsg::CommitText { session_handle, text } => {
                        let screen = active_mirrors.lock().await.get(&session_handle).map(|m| m.screen.clone());
                        if let Some(screen) = screen {
                            tokio::spawn(async move {
                                let _ = screen.commit_text(&text).await;
                            });
                        }
                    }
                    PluginClientMsg::SetVolume { session_handle, basis_points } => {
                        let screen = active_mirrors.lock().await.get(&session_handle).map(|m| m.screen.clone());
                        if let Some(screen) = screen {
                            tokio::spawn(async move {
                                let _ = screen.set_volume(basis_points).await;
                            });
                        }
                    }
                    PluginClientMsg::ResizeApp { session_handle, width, height } => {
                        let screen = active_mirrors.lock().await.get(&session_handle).map(|m| m.screen.clone());
                        if let Some(screen) = screen {
                            tokio::spawn(async move {
                                let _ = screen.resize_app(width, height).await;
                            });
                        }
                    }
                    PluginClientMsg::HelloInit { .. } | PluginClientMsg::HelloAuth { .. } => {}
                }
            }
        }
    }

    // Automatic crash/disconnect cleanup: close all Mirror screens opened by this plugin process!
    let leaked: Vec<ActiveMirror> = active_mirrors
        .lock()
        .await
        .drain()
        .map(|(_, m)| m)
        .collect();
    if !leaked.is_empty() {
        tracing::info!(
            "plugin_id={plugin_id} disconnected; cleaning up {} active mirror screen(s)",
            leaked.len()
        );
        for m in leaked {
            m.close_cleanly().await;
        }
    }
    drop(out_tx);
    let _ = tokio::time::timeout(Duration::from_secs(1), writer_task).await;
}

async fn resolve_or_connect_session(
    state: &Arc<Mutex<PluginHostState>>,
    peer_ip: Ipv4Addr,
    peer_port: u16,
) -> Result<(Session, String, bool)> {
    let key = (peer_ip, peer_port);
    let (cached, endpoint, account, device_name) = {
        let g = state.lock().unwrap_or_else(|e| e.into_inner());
        let cached = g
            .sessions
            .get(&key)
            .filter(|s| !s.is_closed())
            .cloned();
        let endpoint = g.devices.get(&key).cloned();
        let account = g.account.clone();
        let device_name = g.device_name.clone();
        (cached, endpoint, account, device_name)
    };

    let peer_name = endpoint
        .as_ref()
        .map(|ep| ep.name.clone())
        .unwrap_or_else(|| peer_ip.to_string());

    if let Some(sess) = cached {
        return Ok((sess, peer_name, false));
    }

    let Some(acc) = account else {
        bail!("请先在 HyperDrop 主程序登录小米账号后再启动投屏");
    };
    let Some(ep) = endpoint else {
        bail!("未找到目标设备 {peer_ip}:{peer_port}，请确认设备在线并在同一局域网");
    };

    let sess = Session::connect(
        &acc,
        &ep,
        ConnectOptions {
            device_name,
            ..Default::default()
        },
    )
    .await
    .with_context(|| format!("连接目标设备 {} 失败", ep.name))?;
    Ok((sess, peer_name, true))
}

async fn handle_start_mirror(
    state: Arc<Mutex<PluginHostState>>,
    active_mirrors: Arc<tokio::sync::Mutex<HashMap<u64, ActiveMirror>>>,
    out_tx: mpsc::Sender<PluginHostMsg>,
    next_handle: Arc<AtomicU64>,
    peer_ip: Ipv4Addr,
    peer_port: u16,
    package: Option<String>,
) {
    let (sess, peer_name, owns_session) =
        match resolve_or_connect_session(&state, peer_ip, peer_port).await {
            Ok(v) => v,
            Err(err) => {
                let _ = out_tx
                    .send(PluginHostMsg::MirrorError {
                        session_handle: None,
                        message: format!("{err:#}"),
                    })
                    .await;
                return;
            }
        };

    let pkg_trimmed = package.and_then(|p| {
        let t = p.trim().to_string();
        (!t.is_empty()).then_some(t)
    });

    let open_res = match pkg_trimmed.as_deref() {
        Some(pkg) => Screen::open_app(&sess, pkg, AppOptions::default()).await,
        None => Screen::open_desktop(&sess).await,
    };

    let screen = match open_res {
        Ok(s) => s,
        Err(err) => {
            if owns_session {
                let _ = sess.close().await;
            }
            let _ = out_tx
                .send(PluginHostMsg::MirrorError {
                    session_handle: None,
                    message: format!("开启投屏失败：{err:#}"),
                })
                .await;
            return;
        }
    };

    let session_handle = next_handle.fetch_add(1, Ordering::Relaxed);
    let cfg = screen.configuration();
    let local_ip = screen.local_ip();
    let remote_ip = screen.peer_ip();
    let rtsp_port = cfg.port;

    if let Err(err) = screen.sync_audio_focus().await {
        tracing::debug!("[mirror] sync_audio_focus failed (continuing): {err:#}");
    }

    let mut events_rx = screen.subscribe();
    let out_ev = out_tx.clone();
    let mirrors_ev = active_mirrors.clone();
    let events_task = tokio::spawn(async move {
        loop {
            match events_rx.recv().await {
                Ok(ScreenEvent::ConfigurationChanged(next_cfg)) => {
                    let _ = out_ev
                        .send(PluginHostMsg::MirrorConfigChanged {
                            session_handle,
                            config: to_mirror_info(&next_cfg),
                        })
                        .await;
                }
                Ok(ScreenEvent::Closed(reason)) => {
                    let _ = out_ev
                        .send(PluginHostMsg::MirrorClosed {
                            session_handle,
                            reason,
                        })
                        .await;
                    let _ = mirrors_ev.lock().await.remove(&session_handle);
                    break;
                }
                Ok(ScreenEvent::Error(message)) => {
                    let _ = out_ev
                        .send(PluginHostMsg::MirrorError {
                            session_handle: Some(session_handle),
                            message,
                        })
                        .await;
                }
                Ok(ScreenEvent::AudioFocusChanged(focus)) => {
                    tracing::info!(
                        "[mirror] audio focus changed: screen={} ch={} muted={} pkg={:?}",
                        focus.screen_id,
                        focus.channel_type,
                        focus.muted,
                        focus.package_name
                    );
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    active_mirrors.lock().await.insert(
        session_handle,
        ActiveMirror {
            screen,
            owned_session: owns_session.then_some(sess),
            events_task,
        },
    );

    let _ = out_tx
        .send(PluginHostMsg::MirrorReady {
            session_handle,
            peer_name,
            config: to_mirror_info(&cfg),
            local_ip,
            peer_ip: remote_ip,
            rtsp_port,
        })
        .await;
}

async fn send_json_line<W: AsyncWriteExt + Unpin, T: serde::Serialize>(
    w: &mut W,
    val: &T,
) -> Result<()> {
    let mut bytes = serde_json::to_vec(val)?;
    bytes.push(b'\n');
    w.write_all(&bytes).await?;
    w.flush().await?;
    Ok(())
}

async fn read_bounded_line<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
) -> Result<usize> {
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(total);
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if total + take > MAX_PLUGIN_IPC_LINE_BYTES {
                bail!("plugin IPC line exceeded safety limit");
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(total + take);
        }
        let len = available.len();
        if total + len > MAX_PLUGIN_IPC_LINE_BYTES {
            bail!("plugin IPC line exceeded safety limit");
        }
        buf.extend_from_slice(available);
        reader.consume(len);
        total += len;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyperdrop_plugin_ipc::compute_auth_response;

    async fn do_handshake(
        port: u16,
        plugin_id: &str,
        token: &str,
    ) -> Result<(BufReader<tokio::net::tcp::OwnedReadHalf>, tokio::net::tcp::OwnedWriteHalf, PluginHostMsg)> {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
        send_json_line(
            &mut stream,
            &PluginClientMsg::HelloInit {
                protocol_version: PLUGIN_PROTOCOL_VERSION,
                plugin_id: plugin_id.into(),
                plugin_version: "1.0.4".into(),
            },
        )
        .await?;
        let (r, mut w) = stream.into_split();
        let mut reader = BufReader::new(r);
        let mut line = Vec::new();
        read_bounded_line(&mut reader, &mut line).await?;
        let challenge: PluginHostMsg = serde_json::from_slice(&line)?;
        let nonce = match challenge {
            PluginHostMsg::HelloChallenge { nonce, .. } => nonce,
            other => bail!("expected HelloChallenge, got {other:?}"),
        };
        let response = compute_auth_response(token, &nonce);
        send_json_line(&mut w, &PluginClientMsg::HelloAuth { response }).await?;
        line.clear();
        read_bounded_line(&mut reader, &mut line).await?;
        let ack: PluginHostMsg = serde_json::from_slice(&line)?;
        Ok((reader, w, ack))
    }

    #[tokio::test]
    async fn plugin_host_loopback_auth_accepts_valid_and_rejects_replay_or_bad_token() {
        let cfg = AppConfig::default();
        let host = spawn_plugin_host(&cfg).await.unwrap();
        let ep = DeviceEndpoint {
            local_ip: Ipv4Addr::new(192, 168, 1, 10),
            ip: Ipv4Addr::new(192, 168, 1, 24),
            port: 51888,
            name: "Xiaomi 17 Pro".into(),
            device_type: 1,
            instance: "test-1".into(),
        };
        host.sync_devices_and_sessions(vec![ep], Vec::new());

        let token = host.issue_launch_token(MIRROR_PLUGIN_ID);

        // 1. Wrong token must be rejected.
        let (_, _, bad_ack) = do_handshake(host.port(), MIRROR_PLUGIN_ID, "wrong-token")
            .await
            .unwrap();
        assert!(matches!(bad_ack, PluginHostMsg::HelloRejected { .. }));

        // 2. Valid token must succeed and return current devices.
        let (mut reader, _writer, ok_ack) = do_handshake(host.port(), MIRROR_PLUGIN_ID, &token)
            .await
            .unwrap();
        match ok_ack {
            PluginHostMsg::HelloOk { devices, .. } => {
                assert_eq!(devices.len(), 1);
                assert_eq!(devices[0].name, "Xiaomi 17 Pro");
            }
            other => panic!("expected HelloOk, got {other:?}"),
        }

        // 3. Replaying the same consumed single-use token must be rejected.
        let (_, _, replay_ack) = do_handshake(host.port(), MIRROR_PLUGIN_ID, &token)
            .await
            .unwrap();
        assert!(matches!(replay_ack, PluginHostMsg::HelloRejected { .. }));

        // 4. Host shutdown notifies connected plugin cleanly.
        host.shutdown();
        let mut line = Vec::new();
        let n = tokio::time::timeout(
            Duration::from_secs(2),
            read_bounded_line(&mut reader, &mut line),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(n > 0);
        let msg: PluginHostMsg = serde_json::from_slice(&line).unwrap();
        assert_eq!(msg, PluginHostMsg::HostShutdown);
    }
}
