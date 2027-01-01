//! Background Tokio runtime orchestrating persistent mDNS watching, QR login,
//! multi-device simultaneous Lyra sessions (phone + tablet online together!),
//! MiShare bidirectional transfer (with directory expansion), and centralized
//! cross-device clipboard sync with zero idle churn.
use hyperdrop_core::{
    Account, AccountRecord, AccountStore, AppConfig, CloudPcDevice, ConnectOptions, DeviceProfile,
    PhoneControl, PhoneStatus, QrLogin, ServiceRegion, Session, TransferHistory, TransferRecord,
    clipboard::{Clipboard, ClipboardContent, ClipboardFile},
    discovery::{self, DeviceEndpoint, MdnsEvent, MdnsWatcher},
    identity::qr::fetch_user_profile,
    mishare::{MiShare, TransferEvent},
    paths,
    session::SessionEvent,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use tokio::sync::mpsc as tmpsc;

type PeerKey = (Ipv4Addr, u16);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum DaemonCommand {
    StartQrLogin,
    CancelQrLogin,
    Logout,
    FetchCloudPcs,
    DeleteCloudPc {
        biz_code: i32,
        did: String,
        origin_did: String,
        device_type: u32,
    },
    SyncCloudDeviceName,
    CleanupCloudDuplicates,
    RefreshDevices,
    ConnectDevice(DeviceEndpoint),
    SendFiles(DeviceEndpoint, Vec<PathBuf>),
    CancelTransfer,
    UpdateConfig(AppConfig),
    UpdateWindowPos { is_send: bool, pos: [f32; 2] },
    ClearHistory,
    DeleteHistoryEntry(String),
    CheckForUpdates,
    DownloadUpdate,
    InstallUpdate,
    RefreshPlugins,
    InstallPlugin(String),
    ImportPluginZip {
        plugin_id: String,
        zip_path: PathBuf,
    },
    UninstallPlugin(String),
    LaunchMirror {
        peer: Option<DeviceEndpoint>,
        package: Option<String>,
    },
    RingPhone {
        peer_key: PeerKey,
        enabled: bool,
    },
    StartService,
    Shutdown,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TransferSnapshot {
    pub direction: String,
    pub filename: String,
    pub transferred: u64,
    pub total: u64,
    #[serde(default)]
    pub speed_bps: Option<u64>,
    pub status: String,
    pub done: bool,
    pub failed: bool,
    #[serde(default)]
    pub cancelled: bool,
    #[serde(default = "default_true")]
    pub show_popup: bool,
    #[serde(default)]
    pub peer_key: Option<PeerKey>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum DaemonEvent {
    AccountUpdated(Option<AccountRecord>),
    QrReady { png_bytes: Vec<u8> },
    QrStatus(String),
    CloudPcsUpdated(Vec<CloudPcDevice>),
    CloudActionResult { ok: bool, message: String },
    DevicesUpdated(Vec<DeviceEndpoint>),
    ConnectedPeersUpdated(Vec<PeerKey>),
    PhoneStatusesUpdated(Vec<(PeerKey, PhoneStatus)>),
    HistoryUpdated(Vec<TransferRecord>),
    ConfigUpdated(AppConfig),
    NavigateTo(String),
    AppendSendFiles(Vec<PathBuf>),
    SessionState(String),
    TransferUpdated(Option<TransferSnapshot>),
    UpdateStateChanged(crate::updater::UpdateSnapshot),
    PluginsUpdated(crate::plugins::PluginCenterSnapshot),
    ClipboardToast {
        direction: String,
        preview: String,
        #[serde(default)]
        kind: String,
        #[serde(default)]
        meta: String,
        #[serde(default)]
        thumb_path: Option<String>,
    },
    Log(String),
    /// Broadcast when the daemon host exits (e.g. tray "退出 HyperDrop") so all
    /// foreground Main / Send GPUI windows save state and close cleanly.
    Quit,
}

pub struct DaemonHandle {
    pub tx: tmpsc::Sender<DaemonCommand>,
    pub rx: mpsc::Receiver<DaemonEvent>,
    pub is_remote_ipc: bool,
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[derive(Clone)]
struct ActiveSendHandle {
    id: u64,
    dir_label: String,
    filename: String,
    peer_key: PeerKey,
    cancelled: Arc<AtomicBool>,
    cancel_tx: tokio::sync::watch::Sender<bool>,
    active_task: Arc<Mutex<Option<hyperdrop_core::mishare::TransferTask>>>,
}

struct ActiveSendGuard {
    id: u64,
    sends: Arc<Mutex<Vec<ActiveSendHandle>>>,
}

impl Drop for ActiveSendGuard {
    fn drop(&mut self) {
        lock_unpoisoned(&self.sends).retain(|h| h.id != self.id);
    }
}

#[derive(Clone)]
struct ActiveReceiveHandle {
    id: u64,
    dir_label: String,
    peer_key: PeerKey,
    cancelled: Arc<AtomicBool>,
    task: hyperdrop_core::mishare::TransferTask,
}

struct ActiveReceiveGuard {
    id: u64,
    receives: Arc<Mutex<Vec<ActiveReceiveHandle>>>,
}

impl Drop for ActiveReceiveGuard {
    fn drop(&mut self) {
        lock_unpoisoned(&self.receives).retain(|h| h.id != self.id);
    }
}

async fn wait_cancelled(rx: &mut tokio::sync::watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

struct ConnectedPeer {
    endpoint: DeviceEndpoint,
    session: Session,
    events: tokio::sync::broadcast::Receiver<SessionEvent>,
    receive_task: tokio::task::JoinHandle<()>,
    clipboard_task: tokio::task::JoinHandle<()>,
    phone_control: Option<Arc<PhoneControl>>,
    phone_watch_task: Option<tokio::task::JoinHandle<()>>,
}

impl ConnectedPeer {
    fn abort_workers(self) -> Session {
        self.receive_task.abort();
        self.clipboard_task.abort();
        if let Some(t) = self.phone_watch_task {
            t.abort();
        }
        drop(self.phone_control);
        self.session
    }
}

#[derive(Clone)]
struct SharedClipboardState {
    cache_dir: PathBuf,
    peers: Arc<Mutex<BTreeMap<PeerKey, (String, Clipboard)>>>,
    last_text: Arc<Mutex<String>>,
    last_img_hash: Arc<AtomicU64>,
    last_seq: Arc<AtomicU32>,
}

impl SharedClipboardState {
    fn new(cache_dir: PathBuf) -> Self {
        Self {
            cache_dir,
            peers: Arc::new(Mutex::new(BTreeMap::new())),
            last_text: Arc::new(Mutex::new(String::new())),
            last_img_hash: Arc::new(AtomicU64::new(0)),
            last_seq: Arc::new(AtomicU32::new(0)),
        }
    }
}

#[inline]
fn lock_unpoisoned<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub type WakeCallback = Arc<dyn Fn() + Send + Sync>;

pub fn spawn_daemon_with_sink<F>(
    initial_config: AppConfig,
    on_event: F,
    repaint: Option<(WakeCallback, Arc<AtomicBool>)>,
) -> DaemonHandle
where
    F: Fn(&DaemonEvent) + Send + Sync + Clone + 'static,
{
    let (cmd_tx, mut cmd_rx) = tmpsc::channel::<DaemonCommand>(64);
    let (evt_tx, evt_rx) = mpsc::channel::<DaemonEvent>();

    std::thread::Builder::new()
        .name("hyperdrop-runtime".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("tokio runtime");

            let emit = move |ev: DaemonEvent| {
                match &ev {
                    DaemonEvent::Log(s) => tracing::info!(target: "ui", "{s}"),
                    DaemonEvent::SessionState(s) => tracing::info!(target: "ui", "session_state={s}"),
                    DaemonEvent::QrStatus(s) => tracing::info!(target: "ui", "qr_status={s}"),
                    _ => {}
                }
                on_event(&ev);
                let _ = evt_tx.send(ev);
                if let Some((wake, visible)) = &repaint
                    && visible.load(Ordering::Acquire)
                {
                    wake();
                }
            };

            rt.block_on(async move {
                let cache_dir = paths::data_dir().join("clipboard-cache");
                prune_clipboard_cache(&cache_dir);

                let cfg = Arc::new(Mutex::new(initial_config.clone()));
                let history = Arc::new(Mutex::new(TransferHistory::load()));
                let initial_staged = std::env::current_exe().ok().and_then(|exe| {
                    crate::updater::load_valid_staged_update(
                        crate::updater::current_version(),
                        &exe,
                    )
                });
                let update_state = Arc::new(Mutex::new(crate::updater::UpdateSnapshot::initial(
                    initial_config.last_update_check_secs,
                    initial_staged.as_ref(),
                )));
                let latest_release: Arc<Mutex<Option<crate::updater::ReleaseInfo>>> =
                    Arc::new(Mutex::new(None));
                let update_busy = Arc::new(AtomicBool::new(false));
                let initial_catalog = crate::plugins::builtin_catalog();
                let plugin_catalog = Arc::new(Mutex::new(initial_catalog.clone()));
                let plugin_state = Arc::new(Mutex::new(
                    crate::plugins::PluginCenterSnapshot::scan_local(&initial_catalog, None, None),
                ));
                let plugin_busy = Arc::new(AtomicBool::new(false));
                let plugin_host = match crate::plugin_host::spawn_plugin_host(&initial_config).await {
                    Ok(h) => Some(h),
                    Err(err) => {
                        tracing::warn!("failed to start plugin host IPC: {err:#}");
                        None
                    }
                };
                emit(DaemonEvent::ConfigUpdated(initial_config));
                emit(DaemonEvent::UpdateStateChanged(
                    lock_unpoisoned(&update_state).clone(),
                ));
                emit(DaemonEvent::PluginsUpdated(
                    lock_unpoisoned(&plugin_state).clone(),
                ));
                emit(DaemonEvent::HistoryUpdated(
                    lock_unpoisoned(&history).records.clone(),
                ));
                let store = AccountStore::default_store();
                let mut active_account: Option<(AccountRecord, Account)> = None;
                let mut sessions: BTreeMap<PeerKey, ConnectedPeer> = BTreeMap::new();
                let phone_statuses: Arc<Mutex<BTreeMap<PeerKey, PhoneStatus>>> =
                    Arc::new(Mutex::new(BTreeMap::new()));
                let mut connecting: BTreeSet<PeerKey> = BTreeSet::new();
                let mut connect_backoff: BTreeMap<PeerKey, (u32, Instant)> = BTreeMap::new();
                let mut devices_by_instance: BTreeMap<String, DeviceEndpoint> = BTreeMap::new();
                let mut qr_abort: Option<tokio::task::JoinHandle<()>> = None;
                let mut service_running = false;
                let mut initial_ifaces_seen = false;
                let next_transfer_id = Arc::new(AtomicU64::new(1));
                let active_sends: Arc<Mutex<Vec<ActiveSendHandle>>> =
                    Arc::new(Mutex::new(Vec::new()));
                let active_receives: Arc<Mutex<Vec<ActiveReceiveHandle>>> =
                    Arc::new(Mutex::new(Vec::new()));

                let cb_state = SharedClipboardState::new(cache_dir);
                let _cb_watcher = AbortOnDrop(spawn_central_clipboard_watcher(
                    cb_state.clone(),
                    cfg.clone(),
                    emit.clone(),
                ));

                let (connect_done_tx, mut connect_done_rx) =
                    tmpsc::channel::<(PeerKey, DeviceEndpoint, Result<Session, String>)>(16);

                let (mut mdns_watcher, mut mdns_rx) = MdnsWatcher::start();
                let mut net_check_tick = tokio::time::interval(Duration::from_secs(3));
                net_check_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                let mut reconnect_tick = tokio::time::interval(Duration::from_secs(2));
                reconnect_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                let mut update_tick = tokio::time::interval_at(
                    tokio::time::Instant::now() + Duration::from_secs(12),
                    Duration::from_secs(3600),
                );
                update_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

                // Load saved account if present.
                match store.load_active().await {
                    Ok(Some((rec, acc))) => {
                        emit(DaemonEvent::Log(format!(
                            "已加载本机账号：{} ({})",
                            rec.display_name(),
                            rec.profile.label()
                        )));
                        emit(DaemonEvent::AccountUpdated(Some(rec.clone())));
                        let uid = rec.user_id.clone();
                        let rid = rec.id.clone();
                        let store_bg = store.clone();
                        let emit_bg = emit.clone();
                        tokio::spawn(async move {
                            if let Ok(profile) =
                                fetch_user_profile(&uid, &paths::icons_cache_dir()).await
                            {
                                let _ = store_bg.update_profile(
                                    &rid,
                                    profile.nickname.clone(),
                                    profile.avatar_path.clone(),
                                );
                                if let Ok(Some(updated)) = store_bg.get(&rid) {
                                    emit_bg(DaemonEvent::AccountUpdated(Some(updated)));
                                }
                            }
                        });
                        let acc_cloud = acc.clone();
                        let dev_name_cloud = lock_unpoisoned(&cfg).device_name.clone();
                        tokio::spawn(async move {
                            match tokio::time::timeout(
                                Duration::from_secs(10),
                                acc_cloud.sync_cloud_device_name(&dev_name_cloud),
                            )
                            .await
                            {
                                Ok(Ok(_)) => tracing::info!(
                                    "[cloud] synced device_name={dev_name_cloud:?} to Xiaomi cloud on startup"
                                ),
                                Ok(Err(err)) => tracing::debug!(
                                    "[cloud] startup updateDevice skipped/failed: {err:#}"
                                ),
                                Err(_) => tracing::debug!("[cloud] startup updateDevice timed out"),
                            }
                        });
                        if let Some(ref host) = plugin_host {
                            host.set_account(Some(acc.clone()));
                        }
                        active_account = Some((rec, acc));
                    }
                    Ok(None) => emit(DaemonEvent::AccountUpdated(None)),
                    Err(e) => {
                        emit(DaemonEvent::Log(format!("读取本机账号失败：{e:#}")));
                        emit(DaemonEvent::AccountUpdated(None));
                    }
                }

                let (login_done_tx, mut login_done_rx) =
                    tmpsc::channel::<(AccountRecord, Account)>(4);

                let sync_plugin_host =
                    |host: &Option<crate::plugin_host::PluginHostHandle>,
                     devs: &BTreeMap<String, DeviceEndpoint>,
                     pool: &BTreeMap<PeerKey, ConnectedPeer>| {
                        if let Some(h) = host {
                            let dev_list: Vec<DeviceEndpoint> = devs.values().cloned().collect();
                            let sess_list: Vec<(PeerKey, Session)> = pool
                                .iter()
                                .map(|(&k, p)| (k, p.session.clone()))
                                .collect();
                            h.sync_devices_and_sessions(dev_list, sess_list);
                        }
                    };

                let broadcast_devices =
                    |map: &BTreeMap<String, DeviceEndpoint>, emit_fn: &dyn Fn(DaemonEvent)| {
                        let mut dedup: BTreeMap<PeerKey, DeviceEndpoint> = BTreeMap::new();
                        for ep in map.values() {
                            dedup.entry((ep.ip, ep.port)).or_insert_with(|| ep.clone());
                        }
                        emit_fn(DaemonEvent::DevicesUpdated(dedup.into_values().collect()));
                    };

                let broadcast_connected = {
                    let phone_statuses = phone_statuses.clone();
                    move |pool: &BTreeMap<PeerKey, ConnectedPeer>, emit_fn: &dyn Fn(DaemonEvent)| {
                        let keys: Vec<PeerKey> = pool.keys().copied().collect();
                        emit_fn(DaemonEvent::ConnectedPeersUpdated(keys));
                        let pruned_snapshot: Option<Vec<(PeerKey, PhoneStatus)>> = {
                            let mut map = lock_unpoisoned(&phone_statuses);
                            let before = map.len();
                            map.retain(|k, _| pool.contains_key(k));
                            if map.len() != before {
                                Some(map.iter().map(|(&k, &v)| (k, v)).collect())
                            } else {
                                None
                            }
                        };
                        if let Some(list) = pruned_snapshot {
                            emit_fn(DaemonEvent::PhoneStatusesUpdated(list));
                        }
                        if pool.is_empty() {
                            emit_fn(DaemonEvent::SessionState(
                                "后台服务运行中，正在监听附近设备…".into(),
                            ));
                        } else if pool.len() == 1 {
                            let ep = &pool.values().next().unwrap().endpoint;
                            emit_fn(DaemonEvent::SessionState(format!(
                                "已连接：{} ({})",
                                ep.name, ep.ip
                            )));
                        } else {
                            let names: Vec<String> = pool
                                .values()
                                .map(|p| p.endpoint.name.clone())
                                .collect();
                            emit_fn(DaemonEvent::SessionState(format!(
                                "已同时连接 {} 台设备：{}",
                                pool.len(),
                                names.join("、")
                            )));
                        }
                    }
                };

                let schedule_connect = |ep: DeviceEndpoint,
                                        acc: &Account,
                                        cfg_arc: &Arc<Mutex<AppConfig>>,
                                        sessions_ref: &BTreeMap<PeerKey, ConnectedPeer>,
                                        connecting_ref: &mut BTreeSet<PeerKey>,
                                        backoff_ref: &BTreeMap<PeerKey, (u32, Instant)>,
                                        done_tx: &tmpsc::Sender<(PeerKey, DeviceEndpoint, Result<Session, String>)>,
                                        force: bool| {
                    let key = (ep.ip, ep.port);
                    // Ignore the temporary Wi-Fi Direct SoftAP subnet (192.168.49.0/24) so
                    // we do not open a duplicate LAN session while a secondary P2P transfer runs.
                    if ep.ip.octets()[..3] == [192, 168, 49] {
                        return;
                    }
                    if !force {
                        if sessions_ref.contains_key(&key) || connecting_ref.contains(&key) {
                            return;
                        }
                        if let Some((_, retry_after)) = backoff_ref.get(&key)
                            && Instant::now() < *retry_after
                        {
                            return;
                        }
                    } else if connecting_ref.contains(&key) {
                        return;
                    }
                    connecting_ref.insert(key);
                    let acc_c = acc.clone();
                    let (dev_name, high_speed_p2p) = {
                        let g = lock_unpoisoned(cfg_arc);
                        (g.device_name.clone(), g.high_speed_transfer)
                    };
                    let tx_c = done_tx.clone();
                    tokio::spawn(async move {
                        let wlan = tokio::task::spawn_blocking(hyperdrop_core::transport::p2p_win::detect_windows_wlan)
                            .await
                            .ok()
                            .flatten();
                        let mut ep = ep;
                        if let Some(ref w) = wlan
                            && let Some(wired_ip) = hyperdrop_core::discovery::prefer_other_interface_in_subnet(
                                ep.ip,
                                ep.local_ip,
                                &w.interface_name,
                            )
                        {
                            tracing::info!(
                                "preferring non-WLAN interface {} over {} for {}",
                                wired_ip, ep.local_ip, ep.name
                            );
                            ep.local_ip = wired_ip;
                        }
                        let p2p_wlan = if high_speed_p2p { wlan } else { None };
                        let opts = ConnectOptions {
                            device_name: dev_name,
                            wifi_capabilities: p2p_wlan
                                .as_ref()
                                .map(|_| hyperdrop_core::WifiCapabilities::gc_capable()),
                            p2p_device_address: p2p_wlan.as_ref().map(|w| w.mac_address.clone()),
                            ..Default::default()
                        };
                        let res = Session::connect(&acc_c, &ep, opts)
                            .await
                            .map_err(|e| format!("{e:#}"));
                        if let Ok(ref sess) = res {
                            if let Some(w) = p2p_wlan {
                                hyperdrop_core::transport::p2p_win::spawn_inbound_p2p_handler(
                                    sess.clone(),
                                    w.interface_name,
                                    w.mac_address,
                                );
                            }
                        }
                        let _ = tx_c.send((key, ep, res)).await;
                    });
                };

                loop {
                    // Reap disconnected sessions cleanly without stalling other live peers.
                    let mut dropped_keys = Vec::new();
                    for (&key, peer) in &mut sessions {
                        let mut disconnected = None;
                        while let Ok(ev) = peer.events.try_recv() {
                            if let SessionEvent::Disconnected(reason) = ev {
                                disconnected = Some(reason);
                            }
                        }
                        if disconnected.is_none() && peer.session.is_closed() {
                            disconnected = Some("session closed".into());
                        }
                        if let Some(reason) = disconnected {
                            dropped_keys.push((key, peer.endpoint.name.clone(), reason));
                        }
                    }
                    if !dropped_keys.is_empty() {
                        for (key, name, reason) in dropped_keys {
                            if let Some(peer) = sessions.remove(&key) {
                                let _ = peer.abort_workers();
                            }
                            lock_unpoisoned(&cb_state.peers).remove(&key);
                            tracing::warn!("peer disconnected: {name} ({}:{}): {reason}", key.0, key.1);
                            emit(DaemonEvent::Log(format!("设备 {name} 已断开：{reason}")));
                        }
                        broadcast_connected(&sessions, &emit);
                        sync_plugin_host(&plugin_host, &devices_by_instance, &sessions);
                        mdns_watcher.refresh();
                    }

                    tokio::select! {
                        Some((key, ep, res)) = connect_done_rx.recv() => {
                            connecting.remove(&key);
                            match res {
                                Ok(sess) => {
                                    connect_backoff.remove(&key);
                                    if let Some(old) = sessions.remove(&key) {
                                        let old_sess = old.abort_workers();
                                        lock_unpoisoned(&cb_state.peers).remove(&key);
                                        tokio::spawn(async move { let _ = old_sess.close().await; });
                                    }
                                    let events = sess.events();
                                    let dev_name = lock_unpoisoned(&cfg).device_name.clone();
                                    let (receive_task, clipboard_task) = spawn_peer_workers(
                                        key,
                                        &sess,
                                        ep.name.clone(),
                                        dev_name.clone(),
                                        cfg.clone(),
                                        history.clone(),
                                        cb_state.clone(),
                                        active_receives.clone(),
                                        next_transfer_id.clone(),
                                        emit.clone(),
                                    );
                                    let phone_control =
                                        PhoneControl::start(&sess, dev_name).map(Arc::new);
                                    let phone_watch_task = phone_control.as_ref().map(|ctrl| {
                                        let mut rx = ctrl.subscribe();
                                        let map_arc = phone_statuses.clone();
                                        let emit_p = emit.clone();
                                        tokio::spawn(async move {
                                            loop {
                                                let st = *rx.borrow_and_update();
                                                if st.battery.is_some() || st.ringing.is_some() {
                                                    let snapshot: Vec<(PeerKey, PhoneStatus)> = {
                                                        let mut map = lock_unpoisoned(&map_arc);
                                                        map.insert(key, st);
                                                        map.iter().map(|(&k, &v)| (k, v)).collect()
                                                    };
                                                    emit_p(DaemonEvent::PhoneStatusesUpdated(snapshot));
                                                }
                                                if rx.changed().await.is_err() {
                                                    break;
                                                }
                                            }
                                        })
                                    });
                                    emit(DaemonEvent::Log(format!(
                                        "Lyra 会话建立成功：{} ({})",
                                        ep.name, ep.ip
                                    )));
                                    sessions.insert(
                                        key,
                                        ConnectedPeer {
                                            endpoint: ep,
                                            session: sess,
                                            events,
                                            receive_task,
                                            clipboard_task,
                                            phone_control,
                                            phone_watch_task,
                                        },
                                    );
                                    broadcast_connected(&sessions, &emit);
                                    sync_plugin_host(&plugin_host, &devices_by_instance, &sessions);
                                }
                                Err(err) => {
                                    let attempts = connect_backoff.get(&key).map(|(n, _)| *n + 1).unwrap_or(1);
                                    let wait_secs = (1u64 << attempts.min(4)).min(15);
                                    connect_backoff.insert(key, (attempts, Instant::now() + Duration::from_secs(wait_secs)));
                                    tracing::warn!("connect {} ({}:{}) failed (retry in {wait_secs}s): {err}", ep.name, key.0, key.1);
                                    if sessions.is_empty() {
                                        emit(DaemonEvent::SessionState(format!(
                                            "等待设备重连（{wait_secs}s 后重试：{err}）"
                                        )));
                                    }
                                }
                            }
                        }
                        Some((rec, acc)) = login_done_rx.recv() => {
                            emit(DaemonEvent::AccountUpdated(Some(rec.clone())));
                            emit(DaemonEvent::QrStatus("登录成功，设备证书已签发。".into()));
                            emit(DaemonEvent::Log(format!(
                                "账号已登录：{} ({})",
                                rec.display_name(),
                                acc.short_id()
                            )));
                            let acc_cloud = acc.clone();
                            let dev_name_cloud = lock_unpoisoned(&cfg).device_name.clone();
                            tokio::spawn(async move {
                                match tokio::time::timeout(
                                    Duration::from_secs(10),
                                    acc_cloud.sync_cloud_device_name(&dev_name_cloud),
                                )
                                .await
                                {
                                    Ok(Ok(_)) => tracing::info!(
                                        "[cloud] synced device_name={dev_name_cloud:?} to Xiaomi cloud after login"
                                    ),
                                    Ok(Err(err)) => tracing::debug!(
                                        "[cloud] post-login updateDevice failed: {err:#}"
                                    ),
                                    Err(_) => tracing::debug!("[cloud] post-login updateDevice timed out"),
                                }
                            });
                            if let Some(ref host) = plugin_host {
                                host.set_account(Some(acc.clone()));
                            }
                            active_account = Some((rec, acc.clone()));
                            connect_backoff.clear();
                            mdns_watcher.refresh();
                            if service_running {
                                let unique: BTreeMap<PeerKey, DeviceEndpoint> = devices_by_instance
                                    .values()
                                    .map(|e| ((e.ip, e.port), e.clone()))
                                    .collect();
                                for ep in unique.into_values() {
                                    schedule_connect(ep, &acc, &cfg, &sessions, &mut connecting, &connect_backoff, &connect_done_tx, false);
                                }
                            }
                        }
                        Some(mdns_ev) = mdns_rx.recv() => {
                            match mdns_ev {
                                MdnsEvent::Upsert(ep) => {
                                    if ep.ip.octets()[..3] == [192, 168, 49] {
                                        tracing::debug!(
                                            "ignoring temporary P2P subnet mDNS endpoint: {} ({}:{})",
                                            ep.name, ep.ip, ep.port
                                        );
                                        continue;
                                    }
                                    let is_new = !devices_by_instance.contains_key(&ep.instance);
                                    let key = (ep.ip, ep.port);
                                    if is_new {
                                        tracing::info!(
                                            "mDNS instant device discovered: {} ({}:{}) via {}",
                                            ep.name, ep.ip, ep.port, ep.local_ip
                                        );
                                        emit(DaemonEvent::Log(format!(
                                            "发现设备：{} ({})",
                                            ep.name, ep.ip
                                        )));
                                        connect_backoff.remove(&key);
                                    }
                                    devices_by_instance.insert(ep.instance.clone(), ep.clone());
                                    broadcast_devices(&devices_by_instance, &emit);
                                    sync_plugin_host(&plugin_host, &devices_by_instance, &sessions);
                                    if service_running
                                        && let Some((_, acc)) = &active_account
                                    {
                                        schedule_connect(ep, acc, &cfg, &sessions, &mut connecting, &connect_backoff, &connect_done_tx, false);
                                    }
                                }
                                MdnsEvent::Removed { instance } => {
                                    if let Some(removed) = devices_by_instance.remove(&instance) {
                                        let key = (removed.ip, removed.port);
                                        let is_connected = sessions
                                            .get(&key)
                                            .is_some_and(|p| !p.session.is_closed());
                                        if is_connected {
                                            tracing::debug!(
                                                "ignoring transient mDNS goodbye for active peer {} ({})",
                                                removed.name, removed.ip
                                            );
                                            devices_by_instance.insert(instance, removed);
                                        } else {
                                            tracing::info!(
                                                "mDNS device removed: {} ({})",
                                                removed.name, removed.ip
                                            );
                                            emit(DaemonEvent::Log(format!(
                                                "设备已离开局域网：{}",
                                                removed.name
                                            )));
                                            connect_backoff.remove(&key);
                                            broadcast_devices(&devices_by_instance, &emit);
                                            sync_plugin_host(&plugin_host, &devices_by_instance, &sessions);
                                        }
                                    }
                                }
                                MdnsEvent::NetworkChanged(new_ips) => {
                                    if !initial_ifaces_seen {
                                        initial_ifaces_seen = true;
                                        if sessions.is_empty() && devices_by_instance.is_empty() {
                                            emit(DaemonEvent::Log(format!(
                                                "已绑定局域网网卡：{new_ips:?}"
                                            )));
                                            continue;
                                        }
                                    }
                                    let p2p_busy = hyperdrop_core::transport::p2p_win::is_p2p_busy();
                                    let has_direct = sessions.values().any(|p| {
                                        p.session.link_kind() == Some(hyperdrop_core::session::LinkKind::Direct)
                                    });
                                    if p2p_busy || has_direct {
                                        emit(DaemonEvent::Log(format!(
                                            "检测到网络变更：{new_ips:?}（P2P 直连传输中，保留当前会话与设备列表）"
                                        )));
                                    } else {
                                        emit(DaemonEvent::Log(format!(
                                            "检测到网络变更：{new_ips:?}，已立即重置发现通道"
                                        )));
                                        devices_by_instance.clear();
                                        connect_backoff.clear();
                                        broadcast_devices(&devices_by_instance, &emit);
                                    }
                                    let stale: Vec<PeerKey> = sessions
                                        .iter()
                                        .filter(|(_, p)| {
                                            !new_ips.contains(&p.endpoint.local_ip)
                                                && !p2p_busy
                                                && p.session.link_kind() != Some(hyperdrop_core::session::LinkKind::Direct)
                                        })
                                        .map(|(&k, _)| k)
                                        .collect();
                                    for key in stale {
                                        if let Some(peer) = sessions.remove(&key) {
                                            let s = peer.abort_workers();
                                            lock_unpoisoned(&cb_state.peers).remove(&key);
                                            tokio::spawn(async move { let _ = s.close().await; });
                                        }
                                    }
                                    if sessions.is_empty() {
                                        lock_unpoisoned(&phone_statuses).clear();
                                        emit(DaemonEvent::ConnectedPeersUpdated(Vec::new()));
                                        emit(DaemonEvent::PhoneStatusesUpdated(Vec::new()));
                                        emit(DaemonEvent::SessionState(
                                            "网络已切换，正在重新搜索设备…".into(),
                                        ));
                                    } else {
                                        broadcast_connected(&sessions, &emit);
                                    }
                                    sync_plugin_host(&plugin_host, &devices_by_instance, &sessions);
                                }
                            }
                        }
                        _ = net_check_tick.tick() => {
                            let changed = mdns_watcher.sync_interfaces(false);
                            if !changed && service_running && devices_by_instance.is_empty() {
                                static EMPTY_COUNTER: AtomicU32 = AtomicU32::new(0);
                                let n = EMPTY_COUNTER.fetch_add(1, Ordering::Relaxed);
                                if n % 4 == 3 {
                                    mdns_watcher.refresh();
                                }
                            }
                        }
                        _ = reconnect_tick.tick(), if service_running => {
                            if let Some((_, acc)) = &active_account {
                                let unique: BTreeMap<PeerKey, DeviceEndpoint> = devices_by_instance
                                    .values()
                                    .map(|e| ((e.ip, e.port), e.clone()))
                                    .collect();
                                for ep in unique.into_values() {
                                    schedule_connect(ep, acc, &cfg, &sessions, &mut connecting, &connect_backoff, &connect_done_tx, false);
                                }
                            }
                        }
                        _ = update_tick.tick() => {
                            let (auto_chk, last_checked) = {
                                let g = lock_unpoisoned(&cfg);
                                (g.auto_check_updates, g.last_update_check_secs)
                            };
                            if auto_chk
                                && crate::updater::is_daily_check_due(
                                    last_checked,
                                    crate::updater::now_unix_secs(),
                                )
                            {
                                spawn_update_check(
                                    cfg.clone(),
                                    update_state.clone(),
                                    latest_release.clone(),
                                    update_busy.clone(),
                                    emit.clone(),
                                    false,
                                );
                            }
                        }
                        Some(cmd) = cmd_rx.recv() => {
                            match cmd {
                                DaemonCommand::StartQrLogin => {
                                    if let Some(h) = qr_abort.take() {
                                        h.abort();
                                    }
                                    let emit_q = emit.clone();
                                    let store_q = store.clone();
                                    let done_tx = login_done_tx.clone();
                                    qr_abort = Some(tokio::spawn(async move {
                                        emit_q(DaemonEvent::QrStatus("正在向小米账号服务申请二维码…".into()));
                                        let staging = match store_q.new_staging_dir() {
                                            Ok(d) => d,
                                            Err(e) => {
                                                emit_q(DaemonEvent::QrStatus(format!("创建临时目录失败：{e:#}")));
                                                return;
                                            }
                                        };
                                        let qr = match QrLogin::begin_with_options(&staging, "miconnect", ServiceRegion::Cn, "zh_CN").await {
                                            Ok(q) => q,
                                            Err(e) => {
                                                emit_q(DaemonEvent::QrStatus(format!("获取二维码失败：{e:#}")));
                                                return;
                                            }
                                        };
                                        emit_q(DaemonEvent::QrReady { png_bytes: qr.qr_bytes.clone() });
                                        emit_q(DaemonEvent::QrStatus("请使用小米手机/平板扫码并在设备上确认".into()));
                                        match qr.wait().await {
                                            Ok(creds) => {
                                                emit_q(DaemonEvent::QrStatus("已扫码，正在签发本机设备证书…".into()));
                                                match store_q.complete_login(&staging, &creds, DeviceProfile::Pc).await {
                                                    Ok((mut rec, acc)) => {
                                                        if let Ok(profile) = fetch_user_profile(&rec.user_id, &paths::icons_cache_dir()).await {
                                                            let _ = store_q.update_profile(&rec.id, profile.nickname.clone(), profile.avatar_path.clone());
                                                            if !profile.nickname.is_empty() {
                                                                rec.label = profile.nickname;
                                                            }
                                                            if profile.avatar_path.is_some() {
                                                                rec.avatar_path = profile.avatar_path;
                                                            }
                                                        }
                                                        let _ = done_tx.send((rec, acc)).await;
                                                    }
                                                    Err(e) => emit_q(DaemonEvent::QrStatus(format!("签发设备证书失败：{e:#}"))),
                                                }
                                            }
                                            Err(e) => emit_q(DaemonEvent::QrStatus(format!("扫码登录未完成：{e:#}"))),
                                        }
                                    }));
                                }
                                DaemonCommand::CancelQrLogin => {
                                    if let Some(h) = qr_abort.take() {
                                        h.abort();
                                    }
                                    emit(DaemonEvent::QrStatus("已取消扫码登录。".into()));
                                }
                                DaemonCommand::Logout => {
                                    let keys: Vec<PeerKey> = sessions.keys().copied().collect();
                                    for key in keys {
                                        if let Some(peer) = sessions.remove(&key) {
                                            let s = peer.abort_workers();
                                            let _ = s.close().await;
                                        }
                                    }
                                    lock_unpoisoned(&cb_state.peers).clear();
                                    connecting.clear();
                                    if let Some((rec, acc)) = active_account.take() {
                                        match tokio::time::timeout(
                                            Duration::from_secs(5),
                                            acc.delete_cloud_device(),
                                        )
                                        .await
                                        {
                                            Ok(Ok(_)) => tracing::info!(
                                                "[cloud] deleteDevice succeeded on logout for {}",
                                                rec.id
                                            ),
                                            Ok(Err(err)) => tracing::warn!(
                                                "[cloud] deleteDevice on logout failed for {}: {err:#}",
                                                rec.id
                                            ),
                                            Err(_) => tracing::warn!(
                                                "[cloud] deleteDevice on logout timed out for {}",
                                                rec.id
                                            ),
                                        }
                                        let _ = store.remove(&rec.id);
                                    }
                                    if let Some(ref host) = plugin_host {
                                        host.set_account(None);
                                    }
                                    sync_plugin_host(&plugin_host, &devices_by_instance, &sessions);
                                    lock_unpoisoned(&phone_statuses).clear();
                                    emit(DaemonEvent::AccountUpdated(None));
                                    emit(DaemonEvent::CloudPcsUpdated(Vec::new()));
                                    emit(DaemonEvent::ConnectedPeersUpdated(Vec::new()));
                                    emit(DaemonEvent::PhoneStatusesUpdated(Vec::new()));
                                    emit(DaemonEvent::SessionState("未登录".into()));
                                    emit(DaemonEvent::Log("已退出当前小米账号并解绑云端与本机设备证书。".into()));
                                }
                                DaemonCommand::FetchCloudPcs => {
                                    let Some((_, acc)) = active_account.clone() else {
                                        emit(DaemonEvent::CloudPcsUpdated(Vec::new()));
                                        emit(DaemonEvent::CloudActionResult {
                                            ok: false,
                                            message: "请先登录小米账号后再查询云端电脑列表。".into(),
                                        });
                                        continue;
                                    };
                                    let emit_c = emit.clone();
                                    tokio::spawn(async move {
                                        match tokio::time::timeout(
                                            Duration::from_secs(15),
                                            acc.list_cloud_pcs(),
                                        )
                                        .await
                                        {
                                            Ok(Ok(pcs)) => {
                                                let total = pcs.len();
                                                let others = pcs.iter().filter(|p| !p.is_current).count();
                                                emit_c(DaemonEvent::CloudPcsUpdated(pcs));
                                                let msg = if others == 0 {
                                                    format!("已刷新云端列表：当前账号下仅记录本台电脑（共 {total} 台）。")
                                                } else {
                                                    format!("已刷新云端列表：共检测到 {total} 台电脑（含 {others} 台非本机记录，可直接点击右侧删除）。")
                                                };
                                                emit_c(DaemonEvent::CloudActionResult { ok: true, message: msg });
                                            }
                                            Ok(Err(err)) => {
                                                let msg = format!("拉取云端电脑列表失败：{err:#}");
                                                tracing::warn!("[cloud] list_cloud_pcs failed: {err:#}");
                                                emit_c(DaemonEvent::Log(msg.clone()));
                                                emit_c(DaemonEvent::CloudActionResult { ok: false, message: msg });
                                            }
                                            Err(_) => {
                                                let msg = "拉取云端电脑列表超时，请检查网络连接后重试。".to_owned();
                                                emit_c(DaemonEvent::CloudActionResult { ok: false, message: msg });
                                            }
                                        }
                                    });
                                }
                                DaemonCommand::DeleteCloudPc {
                                    biz_code,
                                    did,
                                    origin_did,
                                    device_type,
                                } => {
                                    let Some((_, acc)) = active_account.clone() else {
                                        emit(DaemonEvent::CloudActionResult {
                                            ok: false,
                                            message: "请先登录小米账号后再删除云端设备。".into(),
                                        });
                                        continue;
                                    };
                                    let emit_c = emit.clone();
                                    tokio::spawn(async move {
                                        let did_prefix: String = did.chars().take(8).collect();
                                        let del_res = tokio::time::timeout(
                                            Duration::from_secs(12),
                                            acc.delete_cloud_device_entry_with_biz_code(
                                                biz_code,
                                                &did,
                                                &origin_did,
                                                device_type,
                                            ),
                                        )
                                        .await;
                                        match del_res {
                                            Ok(Ok(_)) => {
                                                tracing::info!(
                                                    "[cloud] manually deleted cloud PC biz={biz_code} did={did_prefix}.. type={device_type}"
                                                );
                                                if let Ok(Ok(pcs)) = tokio::time::timeout(
                                                    Duration::from_secs(12),
                                                    acc.list_cloud_pcs(),
                                                )
                                                .await
                                                {
                                                    emit_c(DaemonEvent::CloudPcsUpdated(pcs));
                                                }
                                                let msg = format!(
                                                    "已从小米云端删除设备（{did_prefix}…）。若手机仍显示旧图标，请在手机关闭再开启「小米互传 / 互联互通」或重启一次手机刷新缓存。"
                                                );
                                                emit_c(DaemonEvent::Log(msg.clone()));
                                                emit_c(DaemonEvent::CloudActionResult { ok: true, message: msg });
                                            }
                                            Ok(Err(err)) => {
                                                let msg = format!("删除云端设备（{did_prefix}…）失败：{err:#}");
                                                tracing::warn!("[cloud] manual deleteDevice failed: {err:#}");
                                                emit_c(DaemonEvent::Log(msg.clone()));
                                                emit_c(DaemonEvent::CloudActionResult { ok: false, message: msg });
                                            }
                                            Err(_) => {
                                                let msg = format!("删除云端设备（{did_prefix}…）超时，请稍后重试。");
                                                emit_c(DaemonEvent::Log(msg.clone()));
                                                emit_c(DaemonEvent::CloudActionResult { ok: false, message: msg });
                                            }
                                        }
                                    });
                                }
                                DaemonCommand::SyncCloudDeviceName => {
                                    let Some((_, acc)) = active_account.clone() else {
                                        emit(DaemonEvent::CloudActionResult {
                                            ok: false,
                                            message: "请先登录小米账号后再同步设备名称。".into(),
                                        });
                                        continue;
                                    };
                                    let dev_name = lock_unpoisoned(&cfg).device_name.clone();
                                    let emit_c = emit.clone();
                                    tokio::spawn(async move {
                                        match tokio::time::timeout(
                                            Duration::from_secs(12),
                                            acc.sync_cloud_device_name(&dev_name),
                                        )
                                        .await
                                        {
                                            Ok(Ok(_)) => {
                                                let msg = format!(
                                                    "已将本机名称「{dev_name}」同步到小米云端（部分 HyperOS 机型分享面板仍固定显示「我的 小米笔记本」属系统限制）。"
                                                );
                                                tracing::info!("[cloud] manual updateDevice succeeded: {dev_name:?}");
                                                emit_c(DaemonEvent::Log(msg.clone()));
                                                emit_c(DaemonEvent::CloudActionResult { ok: true, message: msg });
                                            }
                                            Ok(Err(err)) => {
                                                let msg = format!("云端同步名称失败：{err:#}");
                                                tracing::warn!("[cloud] manual updateDevice failed: {err:#}");
                                                emit_c(DaemonEvent::Log(msg.clone()));
                                                emit_c(DaemonEvent::CloudActionResult { ok: false, message: msg });
                                            }
                                            Err(_) => {
                                                let msg = "云端同步名称超时，请检查网络连接后重试。".to_owned();
                                                emit_c(DaemonEvent::Log(msg.clone()));
                                                emit_c(DaemonEvent::CloudActionResult { ok: false, message: msg });
                                            }
                                        }
                                    });
                                }
                                DaemonCommand::CleanupCloudDuplicates => {
                                    let Some((_, acc)) = active_account.clone() else {
                                        emit(DaemonEvent::CloudActionResult {
                                            ok: false,
                                            message: "请先登录小米账号后再清理云端重复设备。".into(),
                                        });
                                        continue;
                                    };
                                    let dev_name = lock_unpoisoned(&cfg).device_name.clone();
                                    let emit_c = emit.clone();
                                    tokio::spawn(async move {
                                        match tokio::time::timeout(
                                            Duration::from_secs(20),
                                            acc.cleanup_duplicate_cloud_pcs(&dev_name),
                                        )
                                        .await
                                        {
                                            Ok(Ok(report)) => {
                                                emit_c(DaemonEvent::CloudPcsUpdated(report.remaining_pcs.clone()));
                                                let msg = if report.removed > 0 {
                                                    if report.failed > 0 {
                                                        format!(
                                                            "已清理 {} 个云端重复电脑设备（另有 {} 个删除失败），并已同步名称「{dev_name}」；如手机仍有缓存图标请开关一次「小米互传/互联互通」或重启手机。",
                                                            report.removed, report.failed
                                                        )
                                                    } else {
                                                        format!(
                                                            "已清理 {} 个云端重复电脑设备，并已同步名称「{dev_name}」；如手机仍有缓存图标请开关一次「小米互传/互联互通」或重启手机。",
                                                            report.removed
                                                        )
                                                    }
                                                } else if report.failed > 0 {
                                                    format!(
                                                        "发现 {} 个重复电脑设备，但云端解绑失败，请在下方列表中单独重试或查看日志。",
                                                        report.failed
                                                    )
                                                } else if report.kept_other_pcs > 0 {
                                                    format!(
                                                        "云端共检测到 {} 台电脑，未发现自动匹配的残留副本（下方已列出全部 {} 台其他电脑，可按需手动删除）。",
                                                        report.total_pcs, report.kept_other_pcs
                                                    )
                                                } else {
                                                    format!(
                                                        "云端当前仅记录本台电脑（共 {} 条，无重复项）。若手机仍看到多个「我的小米笔记本」，属手机本地互传缓存，开关一次「小米互传/互联互通」或重启手机即可清掉。",
                                                        report.total_pcs
                                                    )
                                                };
                                                let ok = report.failed == 0;
                                                emit_c(DaemonEvent::Log(msg.clone()));
                                                emit_c(DaemonEvent::CloudActionResult { ok, message: msg });
                                            }
                                            Ok(Err(err)) => {
                                                let msg = format!("查询/清理云端设备失败：{err:#}");
                                                tracing::warn!("[cloud] cleanup_duplicate_cloud_pcs failed: {err:#}");
                                                emit_c(DaemonEvent::Log(msg.clone()));
                                                emit_c(DaemonEvent::CloudActionResult { ok: false, message: msg });
                                            }
                                            Err(_) => {
                                                let msg = "清理云端重复设备超时，请检查网络后重试。".to_owned();
                                                emit_c(DaemonEvent::Log(msg.clone()));
                                                emit_c(DaemonEvent::CloudActionResult { ok: false, message: msg });
                                            }
                                        }
                                    });
                                }
                                DaemonCommand::RefreshDevices => {
                                    emit(DaemonEvent::Log("正在刷新局域网小米设备…".into()));
                                    mdns_watcher.sync_interfaces(false);
                                    mdns_watcher.refresh();
                                    connect_backoff.clear();
                                    if devices_by_instance.is_empty() {
                                        let found = discovery::discover_all(Duration::from_millis(1800)).await.unwrap_or_default();
                                        for ep in found {
                                            devices_by_instance.insert(ep.instance.clone(), ep);
                                        }
                                    }
                                    broadcast_devices(&devices_by_instance, &emit);
                                    sync_plugin_host(&plugin_host, &devices_by_instance, &sessions);
                                    if service_running
                                        && let Some((_, acc)) = &active_account
                                    {
                                        let unique: BTreeMap<PeerKey, DeviceEndpoint> = devices_by_instance
                                            .values()
                                            .map(|e| ((e.ip, e.port), e.clone()))
                                            .collect();
                                        for ep in unique.into_values() {
                                            schedule_connect(ep, acc, &cfg, &sessions, &mut connecting, &connect_backoff, &connect_done_tx, false);
                                        }
                                    }
                                    emit(DaemonEvent::Log(format!(
                                        "当前已发现 {} 台局域网设备，已连接 {} 台。",
                                        devices_by_instance.len(),
                                        sessions.len()
                                    )));
                                }
                                DaemonCommand::ConnectDevice(ep) => {
                                    let Some((_, acc)) = &active_account else {
                                        emit(DaemonEvent::SessionState("请先登录小米账号".into()));
                                        continue;
                                    };
                                    let key = (ep.ip, ep.port);
                                    connect_backoff.remove(&key);
                                    emit(DaemonEvent::Log(format!("正在连接 {} ({})…", ep.name, ep.ip)));
                                    schedule_connect(ep, acc, &cfg, &sessions, &mut connecting, &connect_backoff, &connect_done_tx, true);
                                }
                                DaemonCommand::SendFiles(ep, raw_paths) => {
                                    let key = (ep.ip, ep.port);
                                    let Some((_, acc)) = active_account.clone() else {
                                        emit(DaemonEvent::Log("发送失败：请先登录小米账号。".into()));
                                        emit(DaemonEvent::TransferUpdated(Some(TransferSnapshot {
                                            direction: "发送".into(),
                                            filename: "发送失败".into(),
                                            transferred: 0,
                                            total: 1,
                                            speed_bps: None,
                                            status: "请先登录小米账号".into(),
                                            done: true,
                                            failed: true,
                                            cancelled: false,
                                            show_popup: lock_unpoisoned(&cfg).show_transfer_popup,
                                            peer_key: Some(key),
                                        })));
                                        continue;
                                    };
                                    let cached_live = sessions
                                        .get(&key)
                                        .filter(|p| !p.session.is_closed())
                                        .map(|p| p.session.clone());
                                    let device_name = lock_unpoisoned(&cfg).device_name.clone();
                                    let cfg_s = cfg.clone();
                                    let hist_s = history.clone();
                                    let emit_s = emit.clone();
                                    let sends_s = active_sends.clone();
                                    let send_id = next_transfer_id.fetch_add(1, Ordering::Relaxed);
                                    let dir_label = format!("发送 → {}", ep.name);
                                    let initial_name = raw_paths
                                        .first()
                                        .and_then(|p| p.file_name())
                                        .map(|n| n.to_string_lossy().into_owned())
                                        .unwrap_or_else(|| "文件".into());
                                    let cancelled_flag = Arc::new(AtomicBool::new(false));
                                    let (cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(false);
                                    let active_task_slot: Arc<Mutex<Option<hyperdrop_core::mishare::TransferTask>>> =
                                        Arc::new(Mutex::new(None));
                                    lock_unpoisoned(&sends_s).push(ActiveSendHandle {
                                        id: send_id,
                                        dir_label: dir_label.clone(),
                                        filename: initial_name.clone(),
                                        peer_key: key,
                                        cancelled: cancelled_flag.clone(),
                                        cancel_tx,
                                        active_task: active_task_slot.clone(),
                                    });
                                    tokio::spawn(async move {
                                        let _send_guard = ActiveSendGuard {
                                            id: send_id,
                                            sends: sends_s.clone(),
                                        };
                                        let files = expand_send_paths(raw_paths);
                                        if cancelled_flag.load(Ordering::Acquire) {
                                            return;
                                        }
                                        if files.is_empty() {
                                            emit_s(DaemonEvent::Log("发送失败：未找到可发送的常规文件。".into()));
                                            emit_s(DaemonEvent::TransferUpdated(Some(TransferSnapshot {
                                                direction: "发送".into(),
                                                filename: "无有效文件".into(),
                                                transferred: 0,
                                                total: 1,
                                                speed_bps: None,
                                                status: "所选路径为空或不包含常规文件".into(),
                                                done: true,
                                                failed: true,
                                                cancelled: false,
                                                show_popup: lock_unpoisoned(&cfg_s).show_transfer_popup,
                                                peer_key: Some(key),
                                            })));
                                            return;
                                        }
                                        let show_popup = lock_unpoisoned(&cfg_s).show_transfer_popup;
                                        let first_path = files[0].clone();
                                        let first_name = first_path
                                            .file_name()
                                            .map(|n| n.to_string_lossy().into_owned())
                                            .unwrap_or_else(|| "文件".into());
                                        if let Some(entry) = lock_unpoisoned(&sends_s)
                                            .iter_mut()
                                            .find(|h| h.id == send_id)
                                        {
                                            entry.filename = first_name.clone();
                                        }
                                        let total_file_count = files.len();
                                        emit_s(DaemonEvent::TransferUpdated(Some(TransferSnapshot {
                                            direction: dir_label.clone(),
                                            filename: first_name.clone(),
                                            transferred: 0,
                                            total: 1,
                                            speed_bps: None,
                                            status: format!("正在准备发送（共 {} 个文件）…", files.len()),
                                            done: false,
                                            failed: false,
                                            cancelled: false,
                                            show_popup,
                                            peer_key: Some(key),
                                        })));
                                        let (sess, owns_session) = match cached_live {
                                            Some(s) => (s, false),
                                            None => {
                                                let connect_res = tokio::select! {
                                                    biased;
                                                    _ = wait_cancelled(&mut cancel_rx) => {
                                                        return;
                                                    }
                                                    res = Session::connect(&acc, &ep, ConnectOptions { device_name: device_name.clone(), ..Default::default() }) => res,
                                                };
                                                match connect_res {
                                                    Ok(s) => (s, true),
                                                    Err(e) => {
                                                        if cancelled_flag.load(Ordering::Acquire) {
                                                            return;
                                                        }
                                                        let msg = format!("发送建连失败：{e:#}");
                                                        tracing::error!("{msg}");
                                                        emit_s(DaemonEvent::Log(msg.clone()));
                                                        emit_s(DaemonEvent::TransferUpdated(Some(TransferSnapshot {
                                                            direction: dir_label,
                                                            filename: first_name.clone(),
                                                            transferred: 0,
                                                            total: 1,
                                                            speed_bps: None,
                                                            status: msg.clone(),
                                                            done: true,
                                                            failed: true,
                                                            cancelled: false,
                                                            show_popup: lock_unpoisoned(&cfg_s).show_transfer_popup,
                                                            peer_key: Some(key),
                                                        })));
                                                        record_history(
                                                            &hist_s,
                                                            &emit_s,
                                                            TransferRecord::new(
                                                                ep.name.clone(),
                                                                first_name,
                                                                first_path,
                                                                total_file_count,
                                                                0,
                                                                true,
                                                                true,
                                                                msg,
                                                            ),
                                                        );
                                                        return;
                                                    }
                                                }
                                            }
                                        };
                                        if cancelled_flag.load(Ordering::Acquire) {
                                            if owns_session {
                                                let _ = sess.close().await;
                                            }
                                            return;
                                        }
                                        let dir_c = dir_label.clone();
                                        let send_once = |target_sess: Session, target_files: Vec<PathBuf>| {
                                            let dname = device_name.clone();
                                            let em = emit_s.clone();
                                            let cf = cfg_s.clone();
                                            let dl = dir_c.clone();
                                            let cflag = cancelled_flag.clone();
                                            let slot = active_task_slot.clone();
                                            async move {
                                                if cflag.load(Ordering::Acquire) {
                                                    return (None, None, true);
                                                }
                                                let mishare = MiShare::new(target_sess, dname);
                                                let task = mishare.send_files(target_files);
                                                *lock_unpoisoned(&slot) = Some(task.clone());
                                                if cflag.load(Ordering::Acquire) {
                                                    task.cancel();
                                                }
                                                let mut events = task.subscribe();
                                                let mut failed_err = None;
                                                let mut completed = None;
                                                let mut was_cancelled = false;
                                                let mut speed_tracker = TransferSpeedTracker::new();
                                                while let Ok(ev) = events.recv().await {
                                                    if cflag.load(Ordering::Acquire) {
                                                        was_cancelled = true;
                                                        if matches!(
                                                            ev,
                                                            TransferEvent::Cancelled
                                                                | TransferEvent::Failed(_)
                                                                | TransferEvent::Complete(_)
                                                        ) {
                                                            break;
                                                        }
                                                        continue;
                                                    }
                                                    let speed_bps = speed_tracker.observe(&ev);
                                                    match ev {
                                                        TransferEvent::Failed(ref err) => {
                                                            failed_err = Some(err.clone());
                                                            break;
                                                        }
                                                        TransferEvent::Cancelled => {
                                                            was_cancelled = true;
                                                            break;
                                                        }
                                                        TransferEvent::Complete(ref summary) => {
                                                            completed = Some(summary.clone());
                                                            let sp = lock_unpoisoned(&cf).show_transfer_popup;
                                                            em(DaemonEvent::TransferUpdated(Some(
                                                                map_transfer_event(&dl, &ev, sp, Some(key), speed_bps),
                                                            )));
                                                            break;
                                                        }
                                                        _ => {
                                                            let sp = lock_unpoisoned(&cf).show_transfer_popup;
                                                            em(DaemonEvent::TransferUpdated(Some(
                                                                map_transfer_event(&dl, &ev, sp, Some(key), speed_bps),
                                                            )));
                                                        }
                                                    }
                                                }
                                                *lock_unpoisoned(&slot) = None;
                                                (completed, failed_err, was_cancelled || cflag.load(Ordering::Acquire))
                                            }
                                        };
                                        let (mut completed, mut err, mut was_cancelled) =
                                            send_once(sess.clone(), files.clone()).await;
                                        if owns_session {
                                            let _ = sess.close().await;
                                        } else if !was_cancelled
                                            && !cancelled_flag.load(Ordering::Acquire)
                                            && let Some(ref first_err) = err
                                        {
                                            tracing::warn!("send on cached session failed ({first_err}); retrying on fresh session");
                                            let fresh_res = tokio::select! {
                                                biased;
                                                _ = wait_cancelled(&mut cancel_rx) => {
                                                    was_cancelled = true;
                                                    None
                                                }
                                                res = Session::connect(&acc, &ep, ConnectOptions { device_name: device_name.clone(), ..Default::default() }) => res.ok(),
                                            };
                                            if let Some(fresh) = fresh_res {
                                                let res = send_once(fresh.clone(), files).await;
                                                completed = res.0;
                                                err = res.1;
                                                was_cancelled = res.2;
                                                let _ = fresh.close().await;
                                            }
                                        }
                                        if was_cancelled || cancelled_flag.load(Ordering::Acquire) {
                                            // If cancelled externally (not via CancelTransfer which already emitted),
                                            // emit a clean cancelled snapshot.
                                            if !cancelled_flag.load(Ordering::Acquire) {
                                                emit_s(DaemonEvent::Log(format!("已取消发送：{first_name}")));
                                                emit_s(DaemonEvent::TransferUpdated(Some(TransferSnapshot {
                                                    direction: dir_label,
                                                    filename: first_name,
                                                    transferred: 0,
                                                    total: 1,
                                                    speed_bps: None,
                                                    status: "已取消发送".into(),
                                                    done: true,
                                                    failed: false,
                                                    cancelled: true,
                                                    show_popup: lock_unpoisoned(&cfg_s).show_transfer_popup,
                                                    peer_key: Some(key),
                                                })));
                                            }
                                            return;
                                        }
                                        if let Some(summary) = completed {
                                            let rec_name = summary
                                                .files
                                                .first()
                                                .map(|f| f.info.name.clone())
                                                .unwrap_or_else(|| first_name.clone());
                                            let rec_path = summary
                                                .files
                                                .first()
                                                .map(|f| f.path.clone())
                                                .unwrap_or_else(|| first_path.clone());
                                            record_history(
                                                &hist_s,
                                                &emit_s,
                                                TransferRecord::new(
                                                    ep.name.clone(),
                                                    rec_name,
                                                    rec_path,
                                                    summary.files.len().max(total_file_count),
                                                    summary.bytes,
                                                    true,
                                                    false,
                                                    "",
                                                ),
                                            );
                                        } else if let Some(err_msg) = err {
                                            tracing::error!("MiShare send failed: {err_msg}");
                                            emit_s(DaemonEvent::Log(format!("发送失败：{err_msg}")));
                                            emit_s(DaemonEvent::TransferUpdated(Some(TransferSnapshot {
                                                direction: dir_label,
                                                filename: first_name.clone(),
                                                transferred: 0,
                                                total: 1,
                                                speed_bps: None,
                                                status: err_msg.clone(),
                                                done: true,
                                                failed: true,
                                                cancelled: false,
                                                show_popup: lock_unpoisoned(&cfg_s).show_transfer_popup,
                                                peer_key: Some(key),
                                            })));
                                            record_history(
                                                &hist_s,
                                                &emit_s,
                                                TransferRecord::new(
                                                    ep.name.clone(),
                                                    first_name,
                                                    first_path,
                                                    total_file_count,
                                                    0,
                                                    true,
                                                    true,
                                                    err_msg,
                                                ),
                                            );
                                        }
                                    });
                                }
                                DaemonCommand::CancelTransfer => {
                                    let show_popup = lock_unpoisoned(&cfg).show_transfer_popup;
                                    let cancelled_sends: Vec<ActiveSendHandle> = {
                                        let mut g = lock_unpoisoned(&active_sends);
                                        std::mem::take(&mut *g)
                                    };
                                    if !cancelled_sends.is_empty() {
                                        let last = cancelled_sends.last().cloned();
                                        for h in cancelled_sends {
                                            h.cancelled.store(true, Ordering::Release);
                                            let _ = h.cancel_tx.send(true);
                                            if let Some(task) = lock_unpoisoned(&h.active_task).clone() {
                                                task.cancel();
                                            }
                                        }
                                        if let Some(last) = last {
                                            tracing::info!(
                                                "[mishare send] user cancelled active send: {} ({})",
                                                last.dir_label,
                                                last.filename
                                            );
                                            emit(DaemonEvent::Log(format!(
                                                "已取消发送：{}",
                                                last.filename
                                            )));
                                            emit(DaemonEvent::TransferUpdated(Some(TransferSnapshot {
                                                direction: last.dir_label,
                                                filename: last.filename,
                                                transferred: 0,
                                                total: 1,
                                                speed_bps: None,
                                                status: "已取消发送".into(),
                                                done: true,
                                                failed: false,
                                                cancelled: true,
                                                show_popup,
                                                peer_key: Some(last.peer_key),
                                            })));
                                        }
                                        continue;
                                    }
                                    let cancelled_recvs: Vec<ActiveReceiveHandle> = {
                                        let mut g = lock_unpoisoned(&active_receives);
                                        std::mem::take(&mut *g)
                                    };
                                    if !cancelled_recvs.is_empty() {
                                        let last = cancelled_recvs.last().cloned();
                                        for h in cancelled_recvs {
                                            h.cancelled.store(true, Ordering::Release);
                                            h.task.cancel();
                                        }
                                        if let Some(last) = last {
                                            tracing::info!(
                                                "[mishare receive] user cancelled active receive: {}",
                                                last.dir_label
                                            );
                                            emit(DaemonEvent::Log(format!(
                                                "已取消当前接收：{}",
                                                last.dir_label
                                            )));
                                            emit(DaemonEvent::TransferUpdated(Some(TransferSnapshot {
                                                direction: last.dir_label,
                                                filename: "已取消接收".into(),
                                                transferred: 0,
                                                total: 1,
                                                speed_bps: None,
                                                status: "已取消接收".into(),
                                                done: true,
                                                failed: false,
                                                cancelled: true,
                                                show_popup,
                                                peer_key: Some(last.peer_key),
                                            })));
                                        }
                                        continue;
                                    }
                                    emit(DaemonEvent::TransferUpdated(None));
                                }
                                DaemonCommand::UpdateConfig(mut new_cfg) => {
                                    let (
                                        autostart_changed,
                                        shell_changed,
                                        high_speed_changed,
                                        name_changed,
                                        auto_download_enabled_now,
                                    ) = {
                                        let mut g = lock_unpoisoned(&cfg);
                                        let a = g.auto_start != new_cfg.auto_start;
                                        let s = g.show_shell_menu != new_cfg.show_shell_menu;
                                        let hs = g.high_speed_transfer != new_cfg.high_speed_transfer;
                                        let nm = g.device_name != new_cfg.device_name;
                                        let ad_now = !g.auto_download_updates && new_cfg.auto_download_updates;
                                        // Preserve latest window positions & update check timestamp owned by
                                        // daemon so concurrent GUI edits never clobber them.
                                        new_cfg.github_token = crate::updater::normalize_github_token(
                                            new_cfg.github_token.as_deref(),
                                        );
                                        new_cfg.settings_window_pos = g.settings_window_pos.or(new_cfg.settings_window_pos);
                                        new_cfg.send_window_pos = g.send_window_pos.or(new_cfg.send_window_pos);
                                        new_cfg.last_update_check_secs =
                                            g.last_update_check_secs.max(new_cfg.last_update_check_secs);
                                        *g = new_cfg.clone();
                                        (a, s, hs, nm, ad_now)
                                    };
                                    let saved_name = new_cfg.device_name.clone();
                                    let saved_hs = new_cfg.high_speed_transfer;
                                    if let Some(ref host) = plugin_host {
                                        host.sync_config(&new_cfg);
                                    }
                                    emit(DaemonEvent::ConfigUpdated(new_cfg.clone()));
                                    tokio::task::spawn_blocking(move || {
                                        let _ = new_cfg.save();
                                        if autostart_changed {
                                            let _ = crate::autostart::set_enabled(new_cfg.auto_start);
                                        }
                                        if shell_changed {
                                            let _ = crate::shell_menu::set_enabled(new_cfg.show_shell_menu);
                                        }
                                    });
                                    if auto_download_enabled_now
                                        && lock_unpoisoned(&update_state).phase
                                            == crate::updater::UpdatePhase::Available
                                    {
                                        spawn_update_download(
                                            update_state.clone(),
                                            latest_release.clone(),
                                            update_busy.clone(),
                                            emit.clone(),
                                        );
                                    }
                                    if name_changed
                                        && let Some((_, acc)) = &active_account
                                    {
                                        let acc_cloud = acc.clone();
                                        let next_name = saved_name.clone();
                                        tokio::spawn(async move {
                                            match tokio::time::timeout(
                                                Duration::from_secs(10),
                                                acc_cloud.sync_cloud_device_name(&next_name),
                                            )
                                            .await
                                            {
                                                Ok(Ok(_)) => tracing::info!(
                                                    "[cloud] synced renamed device_name={next_name:?} to Xiaomi cloud"
                                                ),
                                                Ok(Err(err)) => tracing::warn!(
                                                    "[cloud] rename updateDevice failed: {err:#}"
                                                ),
                                                Err(_) => tracing::warn!(
                                                    "[cloud] rename updateDevice timed out"
                                                ),
                                            }
                                        });
                                    }
                                    if (high_speed_changed || name_changed) && service_running {
                                        let reconnect_eps: Vec<DeviceEndpoint> = sessions
                                            .values()
                                            .map(|p| p.endpoint.clone())
                                            .collect();
                                        let keys: Vec<PeerKey> = sessions.keys().copied().collect();
                                        for key in keys {
                                            if let Some(peer) = sessions.remove(&key) {
                                                let s = peer.abort_workers();
                                                lock_unpoisoned(&cb_state.peers).remove(&key);
                                                tokio::spawn(async move {
                                                    let _ = s.close().await;
                                                });
                                            }
                                        }
                                        connecting.clear();
                                        connect_backoff.clear();
                                        broadcast_connected(&sessions, &emit);
                                        sync_plugin_host(&plugin_host, &devices_by_instance, &sessions);
                                        if let Some((_, acc)) = &active_account {
                                            let mut unique: BTreeMap<PeerKey, DeviceEndpoint> = devices_by_instance
                                                .values()
                                                .map(|e| ((e.ip, e.port), e.clone()))
                                                .collect();
                                            for ep in reconnect_eps {
                                                unique.entry((ep.ip, ep.port)).or_insert(ep);
                                            }
                                            for ep in unique.into_values() {
                                                schedule_connect(ep, acc, &cfg, &sessions, &mut connecting, &connect_backoff, &connect_done_tx, true);
                                            }
                                        }
                                        if high_speed_changed {
                                            emit(DaemonEvent::Log(if saved_hs {
                                                "已开启「高速传输（Wi-Fi 直连 P2P）」，正在重新协商设备连接…".into()
                                            } else {
                                                "已切换为局域网直传模式（最快响应），正在重新协商设备连接…".into()
                                            }));
                                        } else {
                                            emit(DaemonEvent::Log(format!(
                                                "设备名称已更新为「{saved_name}」，正在同步至云端并刷新设备连接…"
                                            )));
                                        }
                                    } else {
                                        emit(DaemonEvent::Log("设置已保存并实时生效。".into()));
                                    }
                                }
                                DaemonCommand::UpdateWindowPos { is_send, pos } => {
                                    let snapshot_cfg = {
                                        let mut g = lock_unpoisoned(&cfg);
                                        if is_send {
                                            g.send_window_pos = Some(pos);
                                        } else {
                                            g.settings_window_pos = Some(pos);
                                        }
                                        g.clone()
                                    };
                                    tokio::task::spawn_blocking(move || {
                                        let _ = snapshot_cfg.save();
                                    });
                                }
                                DaemonCommand::ClearHistory => {
                                    let snapshot_hist = {
                                        let mut g = lock_unpoisoned(&history);
                                        g.clear();
                                        g.clone()
                                    };
                                    emit(DaemonEvent::HistoryUpdated(Vec::new()));
                                    tokio::task::spawn_blocking(move || {
                                        let _ = snapshot_hist.save();
                                    });
                                    emit(DaemonEvent::Log("已清空传输历史记录。".into()));
                                }
                                DaemonCommand::DeleteHistoryEntry(id) => {
                                    let (records, snapshot_hist) = {
                                        let mut g = lock_unpoisoned(&history);
                                        g.records.retain(|r| r.id != id);
                                        (g.records.clone(), g.clone())
                                    };
                                    emit(DaemonEvent::HistoryUpdated(records));
                                    tokio::task::spawn_blocking(move || {
                                        let _ = snapshot_hist.save();
                                    });
                                }
                                DaemonCommand::CheckForUpdates => {
                                    spawn_update_check(
                                        cfg.clone(),
                                        update_state.clone(),
                                        latest_release.clone(),
                                        update_busy.clone(),
                                        emit.clone(),
                                        true,
                                    );
                                }
                                DaemonCommand::DownloadUpdate => {
                                    spawn_update_download(
                                        update_state.clone(),
                                        latest_release.clone(),
                                        update_busy.clone(),
                                        emit.clone(),
                                    );
                                }
                                DaemonCommand::InstallUpdate => {
                                    let staged = std::env::current_exe().ok().and_then(|exe| {
                                        crate::updater::load_valid_staged_update(
                                            crate::updater::current_version(),
                                            &exe,
                                        )
                                    });
                                    let Some(staged) = staged else {
                                        let mut snap = lock_unpoisoned(&update_state);
                                        snap.phase = crate::updater::UpdatePhase::Failed;
                                        snap.staged_ready = false;
                                        snap.error = Some("未找到已校验的更新文件，请重新检查更新".into());
                                        emit(DaemonEvent::UpdateStateChanged(snap.clone()));
                                        continue;
                                    };
                                    {
                                        let mut snap = lock_unpoisoned(&update_state);
                                        snap.phase = crate::updater::UpdatePhase::Applying;
                                        snap.error = None;
                                        emit(DaemonEvent::UpdateStateChanged(snap.clone()));
                                    }
                                    match crate::updater::spawn_apply_update_helper(&staged, &[]) {
                                        Ok(()) => {
                                            emit(DaemonEvent::Log(format!(
                                                "正在重启并安装 HyperDrop v{}…",
                                                staged.version
                                            )));
                                            crate::ipc::remove_endpoint();
                                            emit(DaemonEvent::Quit);
                                            if let Some(ref host) = plugin_host {
                                                host.shutdown();
                                            }
                                            crate::tray::request_daemon_tray_exit();
                                            if let Some(h) = qr_abort.take() { h.abort(); }
                                            for h in std::mem::take(&mut *lock_unpoisoned(&active_sends)) {
                                                h.cancelled.store(true, Ordering::Release);
                                                let _ = h.cancel_tx.send(true);
                                                if let Some(task) = lock_unpoisoned(&h.active_task).clone() {
                                                    task.cancel();
                                                }
                                            }
                                            for h in std::mem::take(&mut *lock_unpoisoned(&active_receives)) {
                                                h.cancelled.store(true, Ordering::Release);
                                                h.task.cancel();
                                            }
                                            let keys: Vec<PeerKey> = sessions.keys().copied().collect();
                                            for key in keys {
                                                if let Some(peer) = sessions.remove(&key) {
                                                    let s = peer.abort_workers();
                                                    let _ = s.close().await;
                                                }
                                            }
                                            lock_unpoisoned(&cb_state.peers).clear();
                                            let _ = tokio::task::spawn_blocking(
                                                hyperdrop_core::transport::p2p_win::flush_parked_p2p_guard,
                                            )
                                            .await;
                                            break;
                                        }
                                        Err(err) => {
                                            let mut snap = lock_unpoisoned(&update_state);
                                            snap.phase = crate::updater::UpdatePhase::ReadyToInstall;
                                            snap.staged_ready = true;
                                            snap.error = Some(format!("{err:#}"));
                                            emit(DaemonEvent::UpdateStateChanged(snap.clone()));
                                            emit(DaemonEvent::Log(format!("启动更新安装失败：{err:#}")));
                                        }
                                    }
                                }
                                DaemonCommand::RefreshPlugins => {
                                    spawn_plugin_refresh(
                                        cfg.clone(),
                                        plugin_catalog.clone(),
                                        plugin_state.clone(),
                                        plugin_busy.clone(),
                                        emit.clone(),
                                    );
                                }
                                DaemonCommand::InstallPlugin(plugin_id) => {
                                    spawn_plugin_install(
                                        plugin_id,
                                        plugin_catalog.clone(),
                                        plugin_state.clone(),
                                        plugin_busy.clone(),
                                        emit.clone(),
                                    );
                                }
                                DaemonCommand::ImportPluginZip { plugin_id, zip_path } => {
                                    spawn_plugin_import_zip(
                                        plugin_id,
                                        zip_path,
                                        plugin_catalog.clone(),
                                        plugin_state.clone(),
                                        plugin_busy.clone(),
                                        emit.clone(),
                                    );
                                }
                                DaemonCommand::UninstallPlugin(plugin_id) => {
                                    spawn_plugin_uninstall(
                                        plugin_id,
                                        plugin_catalog.clone(),
                                        plugin_state.clone(),
                                        plugin_busy.clone(),
                                        emit.clone(),
                                    );
                                }
                                DaemonCommand::LaunchMirror { peer, package } => {
                                    let Some(ref host) = plugin_host else {
                                        let msg = "后台插件 IPC 宿主未就绪，请重启 HyperDrop 后重试。".to_string();
                                        let mut snap = lock_unpoisoned(&plugin_state);
                                        snap.notice = Some((false, msg.clone()));
                                        emit(DaemonEvent::PluginsUpdated(snap.clone()));
                                        emit(DaemonEvent::Log(msg));
                                        continue;
                                    };
                                    let Some(exe) = crate::plugins::resolve_plugin_executable(
                                        hyperdrop_plugin_ipc::MIRROR_PLUGIN_ID,
                                    ) else {
                                        let msg = "尚未安装「妙享桌面 · 手机投屏」插件，请先在扩展插件页安装或导入插件包。".to_string();
                                        let mut snap = lock_unpoisoned(&plugin_state);
                                        snap.notice = Some((false, msg.clone()));
                                        emit(DaemonEvent::PluginsUpdated(snap.clone()));
                                        emit(DaemonEvent::Log(msg));
                                        continue;
                                    };
                                    let effective_peer = peer.or_else(|| {
                                        sessions.values().next().map(|p| p.endpoint.clone())
                                    });
                                    match crate::plugin_host::spawn_mirror_plugin(
                                        host,
                                        &exe,
                                        effective_peer.as_ref(),
                                        package.as_deref(),
                                    ) {
                                        Ok(()) => {
                                            let msg = match &effective_peer {
                                                Some(ep) => format!("已启动「妙享桌面」独立投屏窗口（目标设备：{}）。", ep.name),
                                                None => "已启动「妙享桌面」独立投屏窗口，请在窗口内选择设备。".into(),
                                            };
                                            let mut snap = lock_unpoisoned(&plugin_state);
                                            snap.notice = Some((true, msg.clone()));
                                            emit(DaemonEvent::PluginsUpdated(snap.clone()));
                                            emit(DaemonEvent::Log(msg));
                                        }
                                        Err(err) => {
                                            let msg = format!("启动「妙享桌面」插件失败：{err:#}");
                                            let mut snap = lock_unpoisoned(&plugin_state);
                                            snap.notice = Some((false, msg.clone()));
                                            emit(DaemonEvent::PluginsUpdated(snap.clone()));
                                            emit(DaemonEvent::Log(msg));
                                        }
                                    }
                                }
                                DaemonCommand::RingPhone { peer_key, enabled } => {
                                    let Some(peer) = sessions.get(&peer_key) else {
                                        emit(DaemonEvent::Log("响铃失败：目标设备未连接。".into()));
                                        continue;
                                    };
                                    let peer_name = peer.endpoint.name.clone();
                                    let Some(ctrl) = peer.phone_control.clone() else {
                                        emit(DaemonEvent::Log(format!(
                                            "{peer_name} 当前不支持远程响铃控制。"
                                        )));
                                        continue;
                                    };
                                    let emit_r = emit.clone();
                                    tokio::spawn(async move {
                                        match ctrl.set_ringing(enabled).await {
                                            Ok(()) => emit_r(DaemonEvent::Log(if enabled {
                                                format!("已触发 {peer_name} 响铃寻机。")
                                            } else {
                                                format!("已停止 {peer_name} 响铃。")
                                            })),
                                            Err(err) => emit_r(DaemonEvent::Log(format!(
                                                "{peer_name} 响铃控制失败：{err:#}"
                                            ))),
                                        }
                                    });
                                }
                                DaemonCommand::StartService => {
                                    if !service_running {
                                        service_running = true;
                                        emit(DaemonEvent::SessionState("后台服务运行中，正在监听附近设备…".into()));
                                        emit(DaemonEvent::Log("独立纯 Rust 协议后台服务已启动（多设备同时在线 + 代理直连绕过）。".into()));
                                        mdns_watcher.sync_interfaces(false);
                                        mdns_watcher.refresh();
                                    }
                                    if let Some((_, acc)) = &active_account {
                                        let unique: BTreeMap<PeerKey, DeviceEndpoint> = devices_by_instance
                                            .values()
                                            .map(|e| ((e.ip, e.port), e.clone()))
                                            .collect();
                                        for ep in unique.into_values() {
                                            schedule_connect(ep, acc, &cfg, &sessions, &mut connecting, &connect_backoff, &connect_done_tx, false);
                                        }
                                    }
                                }
                                DaemonCommand::Shutdown => {
                                    emit(DaemonEvent::Quit);
                                    if let Some(ref host) = plugin_host {
                                        host.shutdown();
                                    }
                                    if let Some(h) = qr_abort.take() { h.abort(); }
                                    for h in std::mem::take(&mut *lock_unpoisoned(&active_sends)) {
                                        h.cancelled.store(true, Ordering::Release);
                                        let _ = h.cancel_tx.send(true);
                                        if let Some(task) = lock_unpoisoned(&h.active_task).clone() {
                                            task.cancel();
                                        }
                                    }
                                    for h in std::mem::take(&mut *lock_unpoisoned(&active_receives)) {
                                        h.cancelled.store(true, Ordering::Release);
                                        h.task.cancel();
                                    }
                                    let keys: Vec<PeerKey> = sessions.keys().copied().collect();
                                    for key in keys {
                                        if let Some(peer) = sessions.remove(&key) {
                                            let s = peer.abort_workers();
                                            let _ = s.close().await;
                                        }
                                    }
                                    lock_unpoisoned(&cb_state.peers).clear();
                                    let _ = tokio::task::spawn_blocking(
                                        hyperdrop_core::transport::p2p_win::flush_parked_p2p_guard,
                                    )
                                    .await;
                                    break;
                                }
                            }
                        }
                    }
                }
            });
        })
        .expect("spawn runtime thread");

    DaemonHandle {
        tx: cmd_tx,
        rx: evt_rx,
        is_remote_ipc: false,
    }
}

struct AtomicFlagGuard(Arc<AtomicBool>);
impl Drop for AtomicFlagGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn spawn_plugin_refresh<F>(
    cfg: Arc<Mutex<AppConfig>>,
    plugin_catalog: Arc<Mutex<Vec<hyperdrop_plugin_ipc::PluginCatalogEntry>>>,
    plugin_state: Arc<Mutex<crate::plugins::PluginCenterSnapshot>>,
    plugin_busy: Arc<AtomicBool>,
    emit: F,
) where
    F: Fn(DaemonEvent) + Send + Sync + Clone + 'static,
{
    if plugin_busy.swap(true, Ordering::AcqRel) {
        return;
    }
    tokio::spawn(async move {
        let _guard = AtomicFlagGuard(plugin_busy);
        {
            let mut snap = lock_unpoisoned(&plugin_state);
            snap.refreshing = true;
            snap.notice = Some((true, "正在同步官方插件目录与本地安装状态…".into()));
            emit(DaemonEvent::PluginsUpdated(snap.clone()));
        }
        let github_token = lock_unpoisoned(&cfg).github_token.clone();
        let now = crate::updater::now_unix_secs();
        match crate::plugins::fetch_remote_catalog(github_token.as_deref()).await {
            Ok((catalog, soft_notice)) => {
                *lock_unpoisoned(&plugin_catalog) = catalog.clone();
                let notice = match soft_notice {
                    Some(msg) => Some((true, msg)),
                    None => Some((true, "已刷新官方插件目录（plugins-v1）及本地状态。".into())),
                };
                let next =
                    crate::plugins::PluginCenterSnapshot::scan_local(&catalog, Some(now), notice);
                *lock_unpoisoned(&plugin_state) = next.clone();
                emit(DaemonEvent::PluginsUpdated(next));
            }
            Err(err) => {
                let catalog = lock_unpoisoned(&plugin_catalog).clone();
                let msg = format!("刷新远程插件目录失败（仍可使用本地插件）：{err:#}");
                let next = crate::plugins::PluginCenterSnapshot::scan_local(
                    &catalog,
                    Some(now),
                    Some((false, msg.clone())),
                );
                *lock_unpoisoned(&plugin_state) = next.clone();
                emit(DaemonEvent::PluginsUpdated(next));
                emit(DaemonEvent::Log(msg));
            }
        }
    });
}

fn spawn_plugin_install<F>(
    plugin_id: String,
    plugin_catalog: Arc<Mutex<Vec<hyperdrop_plugin_ipc::PluginCatalogEntry>>>,
    plugin_state: Arc<Mutex<crate::plugins::PluginCenterSnapshot>>,
    plugin_busy: Arc<AtomicBool>,
    emit: F,
) where
    F: Fn(DaemonEvent) + Send + Sync + Clone + 'static,
{
    if plugin_busy.swap(true, Ordering::AcqRel) {
        return;
    }
    tokio::spawn(async move {
        let _guard = AtomicFlagGuard(plugin_busy);
        let catalog = lock_unpoisoned(&plugin_catalog).clone();
        let Some(entry) = catalog.iter().find(|e| e.id == plugin_id).cloned() else {
            let mut snap = lock_unpoisoned(&plugin_state);
            snap.notice = Some((false, format!("未找到插件：{plugin_id}")));
            emit(DaemonEvent::PluginsUpdated(snap.clone()));
            return;
        };
        {
            let mut snap = lock_unpoisoned(&plugin_state);
            if let Some(item) = snap.find_mut(&plugin_id) {
                item.state = crate::plugins::PluginInstallState::Downloading {
                    downloaded_bytes: 0,
                    total_bytes: entry.size_bytes,
                };
            }
            snap.notice = Some((true, format!("正在下载并校验「{}」插件包…", entry.name)));
            emit(DaemonEvent::PluginsUpdated(snap.clone()));
        }

        let state_p = plugin_state.clone();
        let emit_p = emit.clone();
        let pid_p = plugin_id.clone();
        let res = crate::plugins::download_and_install_plugin(&entry, move |dl, total| {
            let mut snap = lock_unpoisoned(&state_p);
            if let Some(item) = snap.find_mut(&pid_p) {
                item.state = crate::plugins::PluginInstallState::Downloading {
                    downloaded_bytes: dl,
                    total_bytes: total,
                };
            }
            emit_p(DaemonEvent::PluginsUpdated(snap.clone()));
        })
        .await;

        let checked = lock_unpoisoned(&plugin_state).last_checked_secs;
        match res {
            Ok(manifest) => {
                let msg = format!(
                    "插件「{}」v{} 已通过 SHA-256 校验并安装就绪。",
                    manifest.name, manifest.version
                );
                let next = crate::plugins::PluginCenterSnapshot::scan_local(
                    &catalog,
                    checked,
                    Some((true, msg.clone())),
                );
                *lock_unpoisoned(&plugin_state) = next.clone();
                emit(DaemonEvent::PluginsUpdated(next));
                emit(DaemonEvent::Log(msg));
            }
            Err(err) => {
                let msg = format!("安装插件「{}」失败：{err:#}", entry.name);
                let mut next = crate::plugins::PluginCenterSnapshot::scan_local(
                    &catalog,
                    checked,
                    Some((false, msg.clone())),
                );
                if let Some(item) = next.find_mut(&plugin_id)
                    && !item.is_ready()
                {
                    item.state = crate::plugins::PluginInstallState::Failed {
                        message: format!("{err:#}"),
                    };
                }
                *lock_unpoisoned(&plugin_state) = next.clone();
                emit(DaemonEvent::PluginsUpdated(next));
                emit(DaemonEvent::Log(msg));
            }
        }
    });
}

fn spawn_plugin_import_zip<F>(
    plugin_id: String,
    zip_path: PathBuf,
    plugin_catalog: Arc<Mutex<Vec<hyperdrop_plugin_ipc::PluginCatalogEntry>>>,
    plugin_state: Arc<Mutex<crate::plugins::PluginCenterSnapshot>>,
    plugin_busy: Arc<AtomicBool>,
    emit: F,
) where
    F: Fn(DaemonEvent) + Send + Sync + Clone + 'static,
{
    if plugin_busy.swap(true, Ordering::AcqRel) {
        return;
    }
    tokio::spawn(async move {
        let _guard = AtomicFlagGuard(plugin_busy);
        let catalog = lock_unpoisoned(&plugin_catalog).clone();
        let Some(entry) = catalog.iter().find(|e| e.id == plugin_id).cloned() else {
            let mut snap = lock_unpoisoned(&plugin_state);
            snap.notice = Some((false, format!("未找到目标插件定义：{plugin_id}")));
            emit(DaemonEvent::PluginsUpdated(snap.clone()));
            return;
        };
        {
            let mut snap = lock_unpoisoned(&plugin_state);
            if let Some(item) = snap.find_mut(&plugin_id) {
                item.state = crate::plugins::PluginInstallState::Installing;
            }
            snap.notice = Some((true, format!("正在解压并校验本地插件包：{}…", zip_path.display())));
            emit(DaemonEvent::PluginsUpdated(snap.clone()));
        }

        let entry_c = entry.clone();
        let res = tokio::task::spawn_blocking(move || {
            crate::plugins::install_plugin_from_local_zip(&entry_c, &zip_path)
        })
        .await
        .map_err(|e| anyhow::anyhow!("解压线程异常退出：{e}"))
        .and_then(|r| r);

        let checked = lock_unpoisoned(&plugin_state).last_checked_secs;
        match res {
            Ok(manifest) => {
                let msg = format!(
                    "已从本地压缩包安装「{}」v{}，现可直接启动。",
                    manifest.name, manifest.version
                );
                let next = crate::plugins::PluginCenterSnapshot::scan_local(
                    &catalog,
                    checked,
                    Some((true, msg.clone())),
                );
                *lock_unpoisoned(&plugin_state) = next.clone();
                emit(DaemonEvent::PluginsUpdated(next));
                emit(DaemonEvent::Log(msg));
            }
            Err(err) => {
                let msg = format!("导入本地插件包失败：{err:#}");
                let next = crate::plugins::PluginCenterSnapshot::scan_local(
                    &catalog,
                    checked,
                    Some((false, msg.clone())),
                );
                *lock_unpoisoned(&plugin_state) = next.clone();
                emit(DaemonEvent::PluginsUpdated(next));
                emit(DaemonEvent::Log(msg));
            }
        }
    });
}

fn spawn_plugin_uninstall<F>(
    plugin_id: String,
    plugin_catalog: Arc<Mutex<Vec<hyperdrop_plugin_ipc::PluginCatalogEntry>>>,
    plugin_state: Arc<Mutex<crate::plugins::PluginCenterSnapshot>>,
    plugin_busy: Arc<AtomicBool>,
    emit: F,
) where
    F: Fn(DaemonEvent) + Send + Sync + Clone + 'static,
{
    if plugin_busy.swap(true, Ordering::AcqRel) {
        return;
    }
    tokio::spawn(async move {
        let _guard = AtomicFlagGuard(plugin_busy);
        let catalog = lock_unpoisoned(&plugin_catalog).clone();
        let pid_c = plugin_id.clone();
        let res = tokio::task::spawn_blocking(move || crate::plugins::uninstall_plugin(&pid_c))
            .await
            .map_err(|e| anyhow::anyhow!("卸载线程异常退出：{e}"))
            .and_then(|r| r);
        let checked = lock_unpoisoned(&plugin_state).last_checked_secs;
        let notice = match res {
            Ok(()) => {
                let msg = format!("已卸载插件目录（{plugin_id}）。");
                emit(DaemonEvent::Log(msg.clone()));
                Some((true, msg))
            }
            Err(err) => {
                let msg = format!("{err:#}");
                emit(DaemonEvent::Log(msg.clone()));
                Some((false, msg))
            }
        };
        let next = crate::plugins::PluginCenterSnapshot::scan_local(&catalog, checked, notice);
        *lock_unpoisoned(&plugin_state) = next.clone();
        emit(DaemonEvent::PluginsUpdated(next));
    });
}

fn spawn_update_check<F>(
    cfg: Arc<Mutex<AppConfig>>,
    update_state: Arc<Mutex<crate::updater::UpdateSnapshot>>,
    latest_release: Arc<Mutex<Option<crate::updater::ReleaseInfo>>>,
    update_busy: Arc<AtomicBool>,
    emit: F,
    manual: bool,
) where
    F: Fn(DaemonEvent) + Send + Sync + Clone + 'static,
{
    if update_busy.swap(true, Ordering::AcqRel) {
        return;
    }
    tokio::spawn(async move {
        let _guard = AtomicFlagGuard(update_busy);
        let prev_snapshot = lock_unpoisoned(&update_state).clone();
        {
            let mut snap = lock_unpoisoned(&update_state);
            snap.phase = crate::updater::UpdatePhase::Checking;
            snap.error = None;
            emit(DaemonEvent::UpdateStateChanged(snap.clone()));
        }

        let current_ver = crate::updater::current_version();
        let github_token = lock_unpoisoned(&cfg).github_token.clone();
        match crate::updater::check_latest_release(current_ver, github_token.as_deref()).await {
            Ok(maybe_release) => {
                let now = crate::updater::now_unix_secs();
                let (saved_cfg, auto_download) = {
                    let mut g = lock_unpoisoned(&cfg);
                    g.last_update_check_secs = Some(now);
                    (g.clone(), g.auto_download_updates)
                };
                emit(DaemonEvent::ConfigUpdated(saved_cfg.clone()));
                tokio::task::spawn_blocking(move || {
                    let _ = saved_cfg.save();
                });

                let Some(info) = maybe_release else {
                    *lock_unpoisoned(&latest_release) = None;
                    let mut snap = lock_unpoisoned(&update_state);
                    snap.phase = crate::updater::UpdatePhase::UpToDate;
                    snap.latest_version = None;
                    snap.release_url = None;
                    snap.release_notes = None;
                    snap.download_url = None;
                    snap.expected_sha256 = None;
                    snap.downloaded_bytes = 0;
                    snap.total_bytes = 0;
                    snap.last_checked_secs = Some(now);
                    snap.error = None;
                    snap.staged_ready = false;
                    emit(DaemonEvent::UpdateStateChanged(snap.clone()));
                    if manual {
                        emit(DaemonEvent::Log(format!(
                            "当前已是最新版本（HyperDrop v{current_ver}）。"
                        )));
                    }
                    return;
                };

                // If this exact version is already downloaded & SHA-256 verified, mark ready directly.
                if let Ok(exe) = std::env::current_exe()
                    && let Some(staged) =
                        crate::updater::load_valid_staged_update(current_ver, &exe)
                    && staged.version == info.version
                {
                    let mut snap = lock_unpoisoned(&update_state);
                    snap.phase = crate::updater::UpdatePhase::ReadyToInstall;
                    snap.latest_version = Some(staged.version.clone());
                    snap.release_url = Some(staged.release_url.clone());
                    snap.release_notes =
                        (!staged.release_notes.is_empty()).then(|| staged.release_notes.clone());
                    snap.expected_sha256 = Some(staged.sha256.clone());
                    snap.last_checked_secs = Some(now);
                    snap.error = None;
                    snap.staged_ready = true;
                    emit(DaemonEvent::UpdateStateChanged(snap.clone()));
                    return;
                }

                *lock_unpoisoned(&latest_release) = Some(info.clone());
                {
                    let mut snap = lock_unpoisoned(&update_state);
                    snap.phase = crate::updater::UpdatePhase::Available;
                    snap.latest_version = Some(info.version.clone());
                    snap.release_url = Some(info.release_url.clone());
                    snap.release_notes = (!info.notes.is_empty()).then(|| info.notes.clone());
                    snap.download_url = Some(info.download_url.clone());
                    snap.expected_sha256 = Some(info.expected_sha256.clone());
                    snap.downloaded_bytes = 0;
                    snap.total_bytes = info.asset_size;
                    snap.last_checked_secs = Some(now);
                    snap.error = None;
                    snap.staged_ready = false;
                    emit(DaemonEvent::UpdateStateChanged(snap.clone()));
                }
                emit(DaemonEvent::Log(format!(
                    "发现新版本 HyperDrop v{}。",
                    info.version
                )));

                if auto_download {
                    run_update_download_inner(info, &update_state, &emit).await;
                }
            }
            Err(err) => {
                if manual {
                    let mut snap = lock_unpoisoned(&update_state);
                    snap.phase = crate::updater::UpdatePhase::Failed;
                    snap.error = Some(format!("{err:#}"));
                    emit(DaemonEvent::UpdateStateChanged(snap.clone()));
                    emit(DaemonEvent::Log(format!("检查更新失败：{err:#}")));
                } else {
                    tracing::debug!("[updater] background daily check skipped/failed: {err:#}");
                    let mut snap = lock_unpoisoned(&update_state);
                    *snap = prev_snapshot;
                    emit(DaemonEvent::UpdateStateChanged(snap.clone()));
                }
            }
        }
    });
}

fn spawn_update_download<F>(
    update_state: Arc<Mutex<crate::updater::UpdateSnapshot>>,
    latest_release: Arc<Mutex<Option<crate::updater::ReleaseInfo>>>,
    update_busy: Arc<AtomicBool>,
    emit: F,
) where
    F: Fn(DaemonEvent) + Send + Sync + Clone + 'static,
{
    let Some(info) = lock_unpoisoned(&latest_release).clone() else {
        return;
    };
    if update_busy.swap(true, Ordering::AcqRel) {
        return;
    }
    tokio::spawn(async move {
        let _guard = AtomicFlagGuard(update_busy);
        run_update_download_inner(info, &update_state, &emit).await;
    });
}

async fn run_update_download_inner<F>(
    info: crate::updater::ReleaseInfo,
    update_state: &Arc<Mutex<crate::updater::UpdateSnapshot>>,
    emit: &F,
) where
    F: Fn(DaemonEvent) + Send + Sync + Clone + 'static,
{
    let Ok(target_exe) = std::env::current_exe() else {
        let mut snap = lock_unpoisoned(update_state);
        snap.phase = crate::updater::UpdatePhase::Failed;
        snap.error = Some("无法获取当前程序路径".into());
        emit(DaemonEvent::UpdateStateChanged(snap.clone()));
        return;
    };

    {
        let mut snap = lock_unpoisoned(update_state);
        snap.phase = crate::updater::UpdatePhase::Downloading;
        snap.downloaded_bytes = 0;
        snap.total_bytes = info.asset_size;
        snap.error = None;
        emit(DaemonEvent::UpdateStateChanged(snap.clone()));
    }
    emit(DaemonEvent::Log(format!(
        "正在后台下载 HyperDrop v{}…",
        info.version
    )));

    let state_prog = update_state.clone();
    let emit_prog = emit.clone();
    match crate::updater::download_and_stage_update(&info, &target_exe, move |done, total| {
        let mut snap = lock_unpoisoned(&state_prog);
        snap.phase = crate::updater::UpdatePhase::Downloading;
        snap.downloaded_bytes = done;
        snap.total_bytes = total;
        emit_prog(DaemonEvent::UpdateStateChanged(snap.clone()));
    })
    .await
    {
        Ok(staged) => {
            let mut snap = lock_unpoisoned(update_state);
            snap.phase = crate::updater::UpdatePhase::ReadyToInstall;
            snap.latest_version = Some(staged.version.clone());
            snap.downloaded_bytes = snap.total_bytes;
            snap.error = None;
            snap.staged_ready = true;
            emit(DaemonEvent::UpdateStateChanged(snap.clone()));
            emit(DaemonEvent::Log(format!(
                "HyperDrop v{} 已下载并完成 SHA-256 校验，将在下次打开时生效（也可立即重启更新）。",
                staged.version
            )));
        }
        Err(err) => {
            let mut snap = lock_unpoisoned(update_state);
            snap.phase = crate::updater::UpdatePhase::Failed;
            snap.error = Some(format!("{err:#}"));
            emit(DaemonEvent::UpdateStateChanged(snap.clone()));
            emit(DaemonEvent::Log(format!("下载更新失败：{err:#}")));
        }
    }
}

/// Recursively expand directories into regular files (capped at 500 files for safety).
pub fn expand_send_paths(inputs: Vec<PathBuf>) -> Vec<PathBuf> {
    const MAX_FILES: usize = 500;
    let mut out = Vec::new();
    let mut stack = inputs;
    stack.reverse();
    while let Some(path) = stack.pop() {
        if out.len() >= MAX_FILES {
            break;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_file() {
            out.push(path);
        } else if meta.is_dir()
            && let Ok(entries) = std::fs::read_dir(&path)
        {
            let mut children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            children.sort();
            for c in children.into_iter().rev() {
                stack.push(c);
            }
        }
    }
    out
}

fn record_history<F>(history: &Arc<Mutex<TransferHistory>>, emit: &F, record: TransferRecord)
where
    F: Fn(DaemonEvent),
{
    let snapshot = {
        let mut g = lock_unpoisoned(history);
        g.push(record);
        g.clone()
    };
    emit(DaemonEvent::HistoryUpdated(snapshot.records.clone()));
    tokio::task::spawn_blocking(move || {
        let _ = snapshot.save();
    });
}

#[allow(clippy::too_many_arguments)]
fn spawn_peer_workers<F>(
    key: PeerKey,
    session: &Session,
    peer_label: String,
    device_name: String,
    cfg: Arc<Mutex<AppConfig>>,
    history: Arc<Mutex<TransferHistory>>,
    cb_state: SharedClipboardState,
    active_receives: Arc<Mutex<Vec<ActiveReceiveHandle>>>,
    next_transfer_id: Arc<AtomicU64>,
    emit: F,
) -> (tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>)
where
    F: Fn(DaemonEvent) + Send + Sync + Clone + 'static,
{
    // 1. Per-device MiShare receive loop.
    let mishare = MiShare::new(session.clone(), device_name);
    let sess_r = session.clone();
    let cfg_r = cfg.clone();
    let hist_r = history.clone();
    let emit_r = emit.clone();
    let peer_r = peer_label.clone();
    let receive_task = tokio::spawn(async move {
        let dir_label = format!("来自 {peer_r}");
        loop {
            if sess_r.is_closed() {
                break;
            }
            let cfg_dir = cfg_r.clone();
            let task = mishare.receive_files_with_dir_resolver(
                move || {
                    let dir = lock_unpoisoned(&cfg_dir).receive_dir.clone();
                    let _ = std::fs::create_dir_all(&dir);
                    dir
                },
                true,
            );
            let mut events = task.subscribe();
            let mut session_ended = false;
            let recv_cancelled = Arc::new(AtomicBool::new(false));
            let mut active_guard: Option<ActiveReceiveGuard> = None;
            let mut speed_tracker = TransferSpeedTracker::new();
            while let Ok(ev) = events.recv().await {
                if matches!(ev, TransferEvent::WaitingForIncoming | TransferEvent::Preparing) {
                    continue;
                }
                if recv_cancelled.load(Ordering::Acquire) {
                    if matches!(
                        ev,
                        TransferEvent::Cancelled
                            | TransferEvent::Failed(_)
                            | TransferEvent::Complete(_)
                    ) {
                        break;
                    }
                    continue;
                }
                if active_guard.is_none()
                    && matches!(
                        ev,
                        TransferEvent::Offer(_)
                            | TransferEvent::Progress { .. }
                            | TransferEvent::FileComplete(_)
                    )
                {
                    let rid = next_transfer_id.fetch_add(1, Ordering::Relaxed);
                    lock_unpoisoned(&active_receives).push(ActiveReceiveHandle {
                        id: rid,
                        dir_label: dir_label.clone(),
                        peer_key: key,
                        cancelled: recv_cancelled.clone(),
                        task: task.clone(),
                    });
                    active_guard = Some(ActiveReceiveGuard {
                        id: rid,
                        receives: active_receives.clone(),
                    });
                }
                let speed_bps = speed_tracker.observe(&ev);
                let show_popup = lock_unpoisoned(&cfg_r).show_transfer_popup;
                if let TransferEvent::Failed(ref err) = ev {
                    if sess_r.is_closed()
                        || err.contains("connection is closed")
                        || err.contains("inbound channel wait interrupted")
                    {
                        tracing::info!("MiShare receive stopped cleanly ({peer_r}): {err}");
                        session_ended = true;
                        break;
                    }
                    let (cur_dest, high_speed) = {
                        let g = lock_unpoisoned(&cfg_r);
                        (g.receive_dir.clone(), g.high_speed_transfer)
                    };
                    let err_display = if !high_speed
                        && err.contains("SDK media association timed out")
                    {
                        format!(
                            "{err}（若路由器存在 AP 隔离或入站被拦截，可点击「一键放行防火墙」或在「传输与剪贴板」中开启「高速传输（Wi-Fi 直连 P2P）」）"
                        )
                    } else {
                        err.clone()
                    };
                    tracing::error!("MiShare receive failed ({peer_r}): {err_display}");
                    emit_r(DaemonEvent::Log(format!("接收失败 ({peer_r})：{err_display}")));
                    let mut snap = map_transfer_event(&dir_label, &ev, show_popup, Some(key), speed_bps);
                    snap.status = err_display.clone();
                    emit_r(DaemonEvent::TransferUpdated(Some(snap)));
                    record_history(
                        &hist_r,
                        &emit_r,
                        TransferRecord::new(
                            peer_r.clone(),
                            "接收失败",
                            cur_dest,
                            1,
                            0,
                            false,
                            true,
                            err_display,
                        ),
                    );
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    break;
                }
                emit_r(DaemonEvent::TransferUpdated(Some(map_transfer_event(
                    &dir_label,
                    &ev,
                    show_popup,
                    Some(key),
                    speed_bps,
                ))));
                if let TransferEvent::Complete(ref summary) = ev {
                    let cur_dest = lock_unpoisoned(&cfg_r).receive_dir.clone();
                    let rec_name = summary
                        .files
                        .first()
                        .map(|f| f.info.name.clone())
                        .unwrap_or_else(|| "已接收文件".into());
                    let rec_path = summary
                        .files
                        .first()
                        .map(|f| f.path.clone())
                        .unwrap_or_else(|| cur_dest.clone());
                    let open_dir = summary
                        .files
                        .first()
                        .and_then(|f| f.path.parent().map(|p| p.to_path_buf()))
                        .unwrap_or(cur_dest);
                    record_history(
                        &hist_r,
                        &emit_r,
                        TransferRecord::new(
                            peer_r.clone(),
                            rec_name,
                            rec_path,
                            summary.files.len(),
                            summary.bytes,
                            false,
                            false,
                            "",
                        ),
                    );
                    if lock_unpoisoned(&cfg_r).auto_open_folder_on_receive {
                        let _ = open::that(&open_dir);
                    }
                    break;
                }
                if matches!(ev, TransferEvent::Cancelled) {
                    break;
                }
            }
            if session_ended || sess_r.is_closed() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    });

    // 2. Per-device UniversalClipboard inbound listener (registers into shared pool for outbound broadcast).
    let sess_cb = session.clone();
    let cb_task = tokio::spawn(async move {
        let Ok(cb) = Clipboard::open_with_cache(&sess_cb, &cb_state.cache_dir).await else {
            emit(DaemonEvent::Log(format!(
                "剪贴板通道未就绪 ({peer_label})，请确认对端已开启跨设备剪贴板。"
            )));
            return;
        };
        lock_unpoisoned(&cb_state.peers).insert(key, (peer_label.clone(), cb.clone()));
        emit(DaemonEvent::Log(format!("跨设备剪贴板通道已连接：{peer_label}")));

        let mut incoming = cb.subscribe();
        while let Ok(content) = incoming.recv().await {
            if sess_cb.is_closed() {
                break;
            }
            if !lock_unpoisoned(&cfg).clipboard_sync_enabled {
                continue;
            }
            if let Some(text) = content.text {
                {
                    let mut guard = lock_unpoisoned(&cb_state.last_text);
                    if *guard == text {
                        continue;
                    }
                    *guard = text.clone();
                }
                let (preview, meta) = clip_text_preview(&text);
                if let Ok(mut sys_cb) = arboard::Clipboard::new() {
                    let _ = sys_cb.set_text(text.clone());
                }
                #[cfg(windows)]
                cb_state
                    .last_seq
                    .store(unsafe { GetClipboardSequenceNumber() }, Ordering::Release);
                emit(DaemonEvent::Log(format!("已同步来自 {peer_label} 的文本剪贴板。")));
                if lock_unpoisoned(&cfg).show_clipboard_popup {
                    emit(DaemonEvent::ClipboardToast {
                        direction: format!("{peer_label} → 电脑"),
                        preview,
                        kind: "text".into(),
                        meta,
                        thumb_path: None,
                    });
                }
                // Relay to any other connected peer (e.g. Phone -> PC -> Tablet) without echoing back.
                let others: Vec<Clipboard> = lock_unpoisoned(&cb_state.peers)
                    .iter()
                    .filter(|(k, _)| **k != key)
                    .map(|(_, (_, c))| c.clone())
                    .collect();
                for other in others {
                    let _ = other.send_text(&text).await;
                }
            } else if let Some(first_img) = content.files.first()
                && first_img.mime_type.starts_with("image/")
                && let Ok(bytes) = std::fs::read(&first_img.path)
                && let Ok(img) = image::load_from_memory(&bytes)
            {
                let rgba = img.to_rgba8();
                let w = rgba.width();
                let h = rgba.height();
                let raw = rgba.into_raw();
                let digest = image_hash(w as usize, h as usize, &raw);
                if cb_state.last_img_hash.swap(digest, Ordering::AcqRel) == digest {
                    continue;
                }
                *lock_unpoisoned(&cb_state.last_text) = String::new();
                let data = arboard::ImageData {
                    width: w as usize,
                    height: h as usize,
                    bytes: std::borrow::Cow::Owned(raw),
                };
                if let Ok(mut sys_cb) = arboard::Clipboard::new() {
                    let _ = sys_cb.set_image(data);
                }
                #[cfg(windows)]
                cb_state
                    .last_seq
                    .store(unsafe { GetClipboardSequenceNumber() }, Ordering::Release);
                emit(DaemonEvent::Log(format!("已同步来自 {peer_label} 的图片剪贴板。")));
                if lock_unpoisoned(&cfg).show_clipboard_popup {
                    emit(DaemonEvent::ClipboardToast {
                        direction: format!("{peer_label} → 电脑"),
                        preview: format!("图片 · {w}×{h}"),
                        kind: "image".into(),
                        meta: format!("{} · 已写入系统剪贴板", format_bytes(bytes.len() as u64)),
                        thumb_path: Some(first_img.path.to_string_lossy().into_owned()),
                    });
                }
                let others: Vec<Clipboard> = lock_unpoisoned(&cb_state.peers)
                    .iter()
                    .filter(|(k, _)| **k != key)
                    .map(|(_, (_, c))| c.clone())
                    .collect();
                for other in others {
                    let _ = other
                        .publish(&ClipboardContent {
                            text: None,
                            html: None,
                            files: vec![ClipboardFile {
                                path: first_img.path.clone(),
                                mime_type: first_img.mime_type.clone(),
                            }],
                        })
                        .await;
                }
            } else if !content.files.is_empty() {
                let count = content.files.len();
                let first_name = content.files[0]
                    .path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "文件".into());
                emit(DaemonEvent::Log(format!(
                    "收到来自 {peer_label} 的 {count} 个剪贴板文件。"
                )));
                if lock_unpoisoned(&cfg).show_clipboard_popup {
                    emit(DaemonEvent::ClipboardToast {
                        direction: format!("{peer_label} → 电脑"),
                        preview: if count > 1 {
                            format!("{first_name} 等 {count} 个文件")
                        } else {
                            first_name
                        },
                        kind: "file".into(),
                        meta: "已接收至剪贴板缓存".into(),
                        thumb_path: None,
                    });
                }
            }
        }
        lock_unpoisoned(&cb_state.peers).remove(&key);
    });

    (receive_task, cb_task)
}

/// Single centralized OS clipboard watcher broadcasting changes to every connected peer.
fn spawn_central_clipboard_watcher<F>(
    cb_state: SharedClipboardState,
    cfg: Arc<Mutex<AppConfig>>,
    emit: F,
) -> tokio::task::JoinHandle<()>
where
    F: Fn(DaemonEvent) + Send + Sync + Clone + 'static,
{
    tokio::spawn(async move {
        #[cfg(windows)]
        let poll_ms = 600;
        #[cfg(not(windows))]
        let poll_ms = 1400;

        let mut poll = tokio::time::interval(Duration::from_millis(poll_ms));
        let mut cached_cb: Option<arboard::Clipboard> = None;
        loop {
            poll.tick().await;
            if !lock_unpoisoned(&cfg).clipboard_sync_enabled {
                continue;
            }
            let targets: Vec<(String, Clipboard)> = lock_unpoisoned(&cb_state.peers)
                .values()
                .cloned()
                .collect();
            if targets.is_empty() {
                continue;
            }
            #[cfg(windows)]
            {
                let seq = unsafe { GetClipboardSequenceNumber() };
                if seq != 0 && seq == cb_state.last_seq.load(Ordering::Acquire) {
                    continue;
                }
                cb_state.last_seq.store(seq, Ordering::Release);
            }
            if cached_cb.is_none() {
                cached_cb = arboard::Clipboard::new().ok();
            }
            let Some(sys_cb) = cached_cb.as_mut() else {
                continue;
            };
            if let Ok(txt) = sys_cb.get_text()
                && !txt.is_empty()
            {
                let changed = {
                    let mut guard = lock_unpoisoned(&cb_state.last_text);
                    if *guard != txt {
                        *guard = txt.clone();
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    let mut sent_names = Vec::new();
                    for (name, cb) in &targets {
                        if cb.send_text(&txt).await.is_ok() {
                            sent_names.push(name.clone());
                        }
                    }
                    if !sent_names.is_empty() {
                        let target_label = if sent_names.len() == 1 {
                            sent_names[0].clone()
                        } else {
                            format!("{} 台设备", sent_names.len())
                        };
                        emit(DaemonEvent::Log(format!("已同步文本剪贴板至 {target_label}。")));
                        if lock_unpoisoned(&cfg).show_clipboard_popup {
                            let (preview, meta) = clip_text_preview(&txt);
                            emit(DaemonEvent::ClipboardToast {
                                direction: format!("电脑 → {target_label}"),
                                preview,
                                kind: "text".into(),
                                meta,
                                thumb_path: None,
                            });
                        }
                    }
                }
                continue;
            }
            if let Ok(img) = sys_cb.get_image() {
                let raw = img.bytes.into_owned();
                let digest = image_hash(img.width, img.height, &raw);
                if digest != cb_state.last_img_hash.load(Ordering::Acquire) {
                    cb_state.last_img_hash.store(digest, Ordering::Release);
                    *lock_unpoisoned(&cb_state.last_text) = String::new();
                    let w = img.width as u32;
                    let he = img.height as u32;
                    let tmp = cb_state.cache_dir.join(format!("clip-{digest}.png"));
                    if let Some(buf) = image::RgbaImage::from_raw(w, he, raw)
                        && buf.save(&tmp).is_ok()
                    {
                        let byte_len = std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
                        prune_clipboard_cache(&cb_state.cache_dir);
                        let mut sent_names = Vec::new();
                        for (name, cb) in &targets {
                            if cb
                                .publish(&ClipboardContent {
                                    text: None,
                                    html: None,
                                    files: vec![ClipboardFile {
                                        path: tmp.clone(),
                                        mime_type: "image/png".into(),
                                    }],
                                })
                                .await
                                .is_ok()
                            {
                                sent_names.push(name.clone());
                            }
                        }
                        if !sent_names.is_empty() {
                            let target_label = if sent_names.len() == 1 {
                                sent_names[0].clone()
                            } else {
                                format!("{} 台设备", sent_names.len())
                            };
                            emit(DaemonEvent::Log(format!("已同步图片剪贴板至 {target_label}。")));
                            if lock_unpoisoned(&cfg).show_clipboard_popup {
                                emit(DaemonEvent::ClipboardToast {
                                    direction: format!("电脑 → {target_label}"),
                                    preview: format!("图片 · {w}×{he}"),
                                    kind: "image".into(),
                                    meta: format!("{} · 已同步至对端", format_bytes(byte_len)),
                                    thumb_path: Some(tmp.to_string_lossy().into_owned()),
                                });
                            }
                        }
                    }
                }
            }
        }
    })
}

/// Sliding-window real-time transfer rate estimator (bytes/sec) over a 1.5s window.
#[derive(Debug)]
struct TransferSpeedTracker {
    window: Duration,
    samples: VecDeque<(Instant, u64)>,
    last_speed_bps: Option<u64>,
}

impl TransferSpeedTracker {
    fn new() -> Self {
        Self {
            window: Duration::from_millis(1500),
            samples: VecDeque::with_capacity(32),
            last_speed_bps: None,
        }
    }

    fn reset(&mut self) {
        self.samples.clear();
        self.last_speed_bps = None;
    }

    fn observe(&mut self, ev: &TransferEvent) -> Option<u64> {
        self.observe_at(Instant::now(), ev)
    }

    fn observe_at(&mut self, now: Instant, ev: &TransferEvent) -> Option<u64> {
        match ev {
            TransferEvent::Preparing
            | TransferEvent::WaitingForIncoming
            | TransferEvent::WaitingForPhone
            | TransferEvent::Offer(_) => {
                self.reset();
                None
            }
            TransferEvent::Progress { transferred, .. } => self.record_at(now, *transferred),
            TransferEvent::FileComplete(_) => self.last_speed_bps,
            TransferEvent::Complete(_) | TransferEvent::Cancelled | TransferEvent::Failed(_) => {
                self.reset();
                None
            }
        }
    }

    fn record_at(&mut self, now: Instant, transferred: u64) -> Option<u64> {
        if let Some(&(prev_t, prev_b)) = self.samples.back() {
            if transferred < prev_b {
                self.reset();
            } else if now < prev_t {
                return self.last_speed_bps;
            }
        }
        self.samples.push_back((now, transferred));

        while self.samples.len() > 2 {
            let next_t = self.samples[1].0;
            if now.saturating_duration_since(next_t) >= self.window {
                self.samples.pop_front();
            } else {
                break;
            }
        }

        if let Some(&(old_t, old_b)) = self.samples.front() {
            let dt = now.saturating_duration_since(old_t);
            if dt >= Duration::from_millis(50) {
                let db = transferred.saturating_sub(old_b);
                let bps = ((db as f64) / dt.as_secs_f64()).round() as u64;
                self.last_speed_bps = Some(bps);
            }
        }
        self.last_speed_bps
    }
}

fn map_transfer_event(
    direction: &str,
    ev: &TransferEvent,
    show_popup: bool,
    peer_key: Option<PeerKey>,
    speed_bps: Option<u64>,
) -> TransferSnapshot {
    match ev {
        TransferEvent::Preparing => TransferSnapshot {
            direction: direction.into(),
            filename: "正在准备…".into(),
            transferred: 0,
            total: 1,
            speed_bps: None,
            status: "准备中".into(),
            done: false,
            failed: false,
            cancelled: false,
            show_popup,
            peer_key,
        },
        TransferEvent::WaitingForIncoming => TransferSnapshot {
            direction: direction.into(),
            filename: "等待对端发送".into(),
            transferred: 0,
            total: 1,
            speed_bps: None,
            status: "等待中".into(),
            done: false,
            failed: false,
            cancelled: false,
            show_popup,
            peer_key,
        },
        TransferEvent::WaitingForPhone => TransferSnapshot {
            direction: direction.into(),
            filename: "等待对端确认接收…".into(),
            transferred: 0,
            total: 1,
            speed_bps: None,
            status: "等待确认".into(),
            done: false,
            failed: false,
            cancelled: false,
            show_popup,
            peer_key,
        },
        TransferEvent::Offer(files) => TransferSnapshot {
            direction: direction.into(),
            filename: files
                .first()
                .map(|f| f.name.clone())
                .unwrap_or_else(|| "文件".into()),
            transferred: 0,
            total: files.iter().map(|f| f.size).sum::<u64>().max(1),
            speed_bps: None,
            status: format!("共 {} 个文件", files.len()),
            done: false,
            failed: false,
            cancelled: false,
            show_popup,
            peer_key,
        },
        TransferEvent::Progress {
            filename,
            transferred,
            total,
            file_index,
            file_count,
        } => TransferSnapshot {
            direction: direction.into(),
            filename: filename.clone(),
            transferred: *transferred,
            total: (*total).max(1),
            speed_bps,
            status: format!("正在传输 ({file_index}/{file_count})"),
            done: false,
            failed: false,
            cancelled: false,
            show_popup,
            peer_key,
        },
        TransferEvent::FileComplete(f) => TransferSnapshot {
            direction: direction.into(),
            filename: f.info.name.clone(),
            transferred: f.info.size,
            total: f.info.size.max(1),
            speed_bps,
            status: "文件已完成".into(),
            done: false,
            failed: false,
            cancelled: false,
            show_popup,
            peer_key,
        },
        TransferEvent::Complete(s) => TransferSnapshot {
            direction: direction.into(),
            filename: format!("已完成 {} 个文件", s.files.len()),
            transferred: s.bytes,
            total: s.bytes.max(1),
            speed_bps: None,
            status: "传输完成".into(),
            done: true,
            failed: false,
            cancelled: false,
            show_popup,
            peer_key,
        },
        TransferEvent::Cancelled => TransferSnapshot {
            direction: direction.into(),
            filename: "已取消".into(),
            transferred: 0,
            total: 1,
            speed_bps: None,
            status: "已取消".into(),
            done: true,
            failed: false,
            cancelled: true,
            show_popup,
            peer_key,
        },
        TransferEvent::Failed(e) => TransferSnapshot {
            direction: direction.into(),
            filename: "传输失败".into(),
            transferred: 0,
            total: 1,
            speed_bps: None,
            status: e.clone(),
            done: true,
            failed: true,
            cancelled: false,
            show_popup,
            peer_key,
        },
    }
}

fn clip_text_preview(text: &str) -> (String, String) {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let total_chars = normalized.chars().count();
    let lines: Vec<&str> = normalized
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let joined = if lines.is_empty() {
        normalized.trim().to_string()
    } else if lines.len() <= 3 {
        lines.join("\n")
    } else {
        format!("{}\n{}\n{}…", lines[0], lines[1], lines[2])
    };
    let chars: Vec<char> = joined.chars().collect();
    let preview = if chars.len() <= 140 {
        joined
    } else {
        let head: String = chars[..139].iter().collect();
        format!("{head}…")
    };
    let line_note = if lines.len() > 1 {
        format!("共 {total_chars} 字符 · {} 行", lines.len())
    } else {
        format!("共 {total_chars} 字符")
    };
    (preview, line_note)
}

pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

pub fn format_speed(bytes_per_sec: u64) -> String {
    if bytes_per_sec < 1024 {
        format!("{bytes_per_sec} B/s")
    } else if bytes_per_sec < 1024 * 1024 {
        format!("{:.1} KB/s", bytes_per_sec as f64 / 1024.0)
    } else if bytes_per_sec < 1024 * 1024 * 1024 {
        format!("{:.1} MB/s", bytes_per_sec as f64 / (1024.0 * 1024.0))
    } else {
        format!(
            "{:.2} GB/s",
            bytes_per_sec as f64 / (1024.0 * 1024.0 * 1024.0)
        )
    }
}

fn image_hash(width: usize, height: usize, bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    width.hash(&mut h);
    height.hash(&mut h);
    bytes.len().hash(&mut h);
    bytes[..bytes.len().min(4096)].hash(&mut h);
    if bytes.len() > 4096 {
        bytes[bytes.len() - 1024..].hash(&mut h);
    }
    h.finish()
}

fn prune_clipboard_cache(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if let Ok(meta) = entry.metadata()
            && meta.is_file()
        {
            let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
            files.push((path, meta.len(), mtime));
        }
    }
    let cutoff = std::time::SystemTime::now()
        .checked_sub(Duration::from_secs(24 * 3600))
        .unwrap_or(std::time::UNIX_EPOCH);
    files.sort_by(|a, b| b.2.cmp(&a.2));
    let mut total_bytes: u64 = 0;
    for (idx, (path, size, mtime)) in files.into_iter().enumerate() {
        if idx >= 20 || total_bytes + size > 32 * 1024 * 1024 || mtime < cutoff {
            let _ = std::fs::remove_file(path);
        } else {
            total_bytes = total_bytes.saturating_add(size);
        }
    }
}

#[cfg(windows)]
#[link(name = "user32")]
unsafe extern "system" {
    fn GetClipboardSequenceNumber() -> u32;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expand_send_paths_recursively_collects_regular_files() {
        let root = std::env::temp_dir().join(format!("mh-expand-{}", uuid::Uuid::new_v4()));
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let f1 = root.join("a.txt");
        let f2 = sub.join("b.txt");
        std::fs::write(&f1, b"1").unwrap();
        std::fs::write(&f2, b"22").unwrap();
        let expanded = expand_send_paths(vec![root.clone()]);
        assert_eq!(expanded.len(), 2);
        assert!(expanded.contains(&f1));
        assert!(expanded.contains(&f2));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn clip_text_preview_caps_lines_and_reports_count() {
        let (preview, meta) = clip_text_preview("line1\nline2\nline3\nline4");
        assert!(preview.contains("line1\nline2\nline3…"));
        assert!(!preview.contains("line4"));
        assert!(meta.contains("4 行"));
    }

    #[test]
    fn cancelled_transfer_event_maps_as_non_failed_cancelled_snapshot() {
        let snap = map_transfer_event(
            "发送 → Xiaomi 17 Pro",
            &TransferEvent::Cancelled,
            true,
            None,
            None,
        );
        assert!(snap.done);
        assert!(!snap.failed);
        assert!(snap.cancelled);
        assert!(snap.speed_bps.is_none());
    }

    #[test]
    fn speed_tracker_computes_sliding_window_rate_and_resets_cleanly() {
        let mut tracker = TransferSpeedTracker::new();
        let t0 = Instant::now();
        let mib = 1024 * 1024;

        // First progress sample anchors the window without emitting a burst spike.
        let p0 = TransferEvent::Progress {
            filename: "rom.zip".into(),
            transferred: 5 * mib,
            total: 1000 * mib,
            file_index: 1,
            file_count: 1,
        };
        assert_eq!(tracker.observe_at(t0, &p0), None);

        // 100ms later, +6 MiB => ~60 MiB/s.
        let p1 = TransferEvent::Progress {
            filename: "rom.zip".into(),
            transferred: 11 * mib,
            total: 1000 * mib,
            file_index: 1,
            file_count: 1,
        };
        let speed1 = tracker
            .observe_at(t0 + Duration::from_millis(100), &p1)
            .expect("speed after 100ms");
        assert!((speed1 as i64 - (60 * mib) as i64).abs() < mib as i64);

        // After 2.5s of steady 20 MiB/s, the 1.5s sliding window drops old 60 MiB/s samples.
        let mut bytes = 11 * mib;
        let mut last = None;
        for step in 1..=25 {
            bytes += 2 * mib; // 2 MiB per 100ms = 20 MiB/s
            let ev = TransferEvent::Progress {
                filename: "rom.zip".into(),
                transferred: bytes,
                total: 1000 * mib,
                file_index: 1,
                file_count: 1,
            };
            last = tracker.observe_at(t0 + Duration::from_millis(100 + step * 100), &ev);
        }
        let steady = last.expect("steady speed");
        assert!((steady as i64 - (20 * mib) as i64).abs() < mib as i64);

        // Terminal events clear speed.
        assert_eq!(
            tracker.observe_at(t0 + Duration::from_secs(3), &TransferEvent::Cancelled),
            None
        );
    }

    #[test]
    fn format_speed_formats_units_cleanly() {
        assert_eq!(format_speed(512), "512 B/s");
        assert_eq!(format_speed(1536), "1.5 KB/s");
        assert_eq!(format_speed(64 * 1024 * 1024 + 819 * 1024), "64.8 MB/s");
        assert_eq!(format_speed(1024 * 1024 * 1024), "1.00 GB/s");
    }

    #[test]
    fn quit_event_and_cancel_command_roundtrip_json() {
        let ev_json = serde_json::to_string(&DaemonEvent::Quit).unwrap();
        assert!(matches!(
            serde_json::from_str::<DaemonEvent>(&ev_json).unwrap(),
            DaemonEvent::Quit
        ));
        let cmd_json = serde_json::to_string(&DaemonCommand::CancelTransfer).unwrap();
        assert!(matches!(
            serde_json::from_str::<DaemonCommand>(&cmd_json).unwrap(),
            DaemonCommand::CancelTransfer
        ));
    }
}
