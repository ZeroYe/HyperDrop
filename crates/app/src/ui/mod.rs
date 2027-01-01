//! NekoDrop-inspired GPUI + gpui-kit desktop UI for HyperDrop (Windows x64).
//! Architecture:
//! - Custom non-swallowing chrome bar (only the empty drag spacer carries WindowControlArea::Drag)
//! - Collapsible left navigation rail separating Home (Radar/Drop/Recent) from Settings categories
//! - Standalone compact Send Files window (`--send-ui`) with zero Settings clutter
//! - Native async `cx.prompt_for_paths` pickers (zero synchronous `rfd` deadlocks on Windows)
//! - Executor-agnostic lock-free `WakeSignal` bridging daemon IPC to GPUI foreground tasks

mod home;
mod plugins;
mod radar;
mod recipient_modal;
mod send;
mod settings;
mod theme;
mod wake;

use crate::{
    daemon::{DaemonCommand, DaemonEvent, DaemonHandle, TransferSnapshot, WakeCallback},
    diagnostics::{self, DiagnosticReport},
    single_instance::InstanceGuard,
    tray::{AppTray, TrayAction, TrayState},
    win32_window,
};
use anyhow::Result;
use gpui_kit::{
    App, AppContext as _, Bounds, ClipboardItem, Context, Entity, ExternalPaths, Image,
    ImageFormat, InteractiveElement as _, IntoElement, KeyDownEvent, ObjectFit,
    ParentElement as _, PathPromptOptions, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, StyledImage as _, Subscription, Task, TaskExt as _, TitlebarOptions, Window,
    WindowBounds, WindowControlArea, WindowOptions, div, img, point,
    prelude::FluentBuilder as _, px, size,
    component::{
        StyledExt as _, h_flex,
        input::{InputEvent, InputState},
        scroll::ScrollableElement as _,
        v_flex,
    },
};
use hyperdrop_core::{
    AccountRecord, AppConfig, CloudPcDevice, TransferRecord, config::ThemePreference,
    discovery::DeviceEndpoint,
};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use theme::{AppAssets, AppIcon, Palette};
use wake::WakeSignal;

pub const MAIN_WINDOW_TITLE: &str = "HyperDrop";
pub const SEND_WINDOW_TITLE: &str = "用 HyperDrop 发送";

const MAIN_DEFAULT_W: f32 = 860.0;
const MAIN_DEFAULT_H: f32 = 620.0;
const SEND_W: f32 = 432.0;
const SEND_H_CONTEXT: f32 = 560.0;
const SEND_H_INAPP: f32 = 595.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceViewMode {
    Hub,
    List,
    Radar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavPage {
    Home,
    TransferHub,
    Plugins,
    General,
    Transfer,
    Account,
    History,
    Diagnostics,
    About,
}

impl NavPage {
    pub fn slug(self) -> &'static str {
        match self {
            NavPage::Home => "home",
            NavPage::TransferHub => "files",
            NavPage::Plugins => "plugins",
            NavPage::General => "settings",
            NavPage::Transfer => "transfer",
            NavPage::Account => "account",
            NavPage::History => "history",
            NavPage::Diagnostics => "diagnostics",
            NavPage::About => "about",
        }
    }

    pub fn from_slug(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "files" | "file-transfer" | "share" => NavPage::TransferHub,
            "plugins" | "plugin" | "extensions" => NavPage::Plugins,
            "settings" | "general" => NavPage::General,
            "transfer" | "clipboard" => NavPage::Transfer,
            "account" | "login" => NavPage::Account,
            "history" => NavPage::History,
            "diagnostics" | "logs" => NavPage::Diagnostics,
            "about" => NavPage::About,
            _ => NavPage::Home,
        }
    }

    pub fn is_settings_page(self) -> bool {
        matches!(
            self,
            NavPage::General
                | NavPage::Transfer
                | NavPage::Account
                | NavPage::Diagnostics
                | NavPage::About
        )
    }

    pub fn header_title(self) -> &'static str {
        match self {
            NavPage::Home => "设备",
            NavPage::TransferHub => "文件互传",
            NavPage::Plugins => "扩展插件",
            NavPage::History => "传输历史",
            NavPage::General
            | NavPage::Transfer
            | NavPage::Account
            | NavPage::Diagnostics
            | NavPage::About => "设置",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendUiMode {
    ContextMenu,
    InApp,
}

#[derive(Clone, Debug)]
pub enum WindowKind {
    Main(NavPage),
    Send {
        files: Vec<PathBuf>,
        mode: SendUiMode,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecentTab {
    Received,
    Sent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryFilter {
    All,
    Received,
    Sent,
}

/// Per-device last failure detail surfaced via an inline warning badge on device cards
/// (modeled on oplus-connect-gui's click-to-inspect failure feedback).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceIssue {
    pub title: String,
    pub detail: String,
}

pub struct HyperDropApp {
    pub(crate) is_send_window: bool,
    pub(crate) page: NavPage,
    pub(crate) last_settings_page: NavPage,
    pub(crate) device_view: DeviceViewMode,
    pub(crate) config: AppConfig,
    pub(crate) account: Option<AccountRecord>,
    pub(crate) avatar_image: Option<Arc<Image>>,
    pub(crate) avatar_loaded_path: Option<PathBuf>,
    pub(crate) qr_image: Option<Arc<Image>>,
    pub(crate) show_qr_panel: bool,
    pub(crate) qr_status: String,
    pub(crate) session_status: String,
    pub(crate) devices: Vec<DeviceEndpoint>,
    pub(crate) connected_peers: Vec<(std::net::Ipv4Addr, u16)>,
    pub(crate) phone_statuses: std::collections::BTreeMap<(std::net::Ipv4Addr, u16), hyperdrop_core::PhoneStatus>,
    pub(crate) selected_peer: Option<(std::net::Ipv4Addr, u16)>,
    pub(crate) peer_errors: std::collections::BTreeMap<(std::net::Ipv4Addr, u16), DeviceIssue>,
    pub(crate) inspecting_peer_error: Option<(std::net::Ipv4Addr, u16)>,
    pub(crate) recipient_modal: Option<recipient_modal::RecipientModalState>,
    pub(crate) history: Vec<TransferRecord>,
    pub(crate) recent_tab: RecentTab,
    pub(crate) history_filter: HistoryFilter,
    pub(crate) selected_history_idx: Option<usize>,
    pub(crate) history_notice: Option<String>,
    pub(crate) send_queue: Vec<PathBuf>,
    pub(crate) send_mode: SendUiMode,
    pub(crate) send_awaiting_result: bool,
    pub(crate) send_result_overlay: Option<(bool, String)>,
    pub(crate) inline_notice: Option<String>,
    pub(crate) transfer: Option<TransferSnapshot>,
    pub(crate) update: crate::updater::UpdateSnapshot,
    pub(crate) plugins: crate::plugins::PluginCenterSnapshot,
    pub(crate) logs: VecDeque<String>,
    pub(crate) logs_text_cache: SharedString,
    pub(crate) daemon: Option<DaemonHandle>,
    pub(crate) tray: Option<AppTray>,
    pub(crate) preview_mode: bool,
    pub(crate) diag_report: Option<DiagnosticReport>,
    pub(crate) diag_copied: bool,
    pub(crate) diag_loading: bool,
    pub(crate) diag_generation: u64,
    pub(crate) diag_current_run_only: bool,
    #[cfg(target_os = "windows")]
    pub(crate) fw_configuring: bool,
    #[cfg(target_os = "windows")]
    pub(crate) fw_notice: Option<(bool, String)>,
    pub(crate) cloud_busy: bool,
    pub(crate) cloud_notice: Option<(bool, String)>,
    pub(crate) cloud_pcs: Vec<CloudPcDevice>,
    pub(crate) cloud_pcs_loaded: bool,
    pub(crate) logs_dir: PathBuf,
    pub(crate) data_dir: PathBuf,
    pub(crate) device_name_input: Entity<InputState>,
    pub(crate) path_input: Entity<InputState>,
    pub(crate) github_token_input: Entity<InputState>,
    pub(crate) dir_presets: Vec<(&'static str, PathBuf)>,
    pub(crate) dir_exists: bool,
    _window_visible: Arc<AtomicBool>,
    pub(crate) last_outer_pos: Option<[f32; 2]>,
    _subscriptions: Vec<Subscription>,
    _bg_tasks: Vec<Task<()>>,
}

impl HyperDropApp {
    pub fn new(
        config: AppConfig,
        kind: WindowKind,
        preview_step: Option<u8>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        theme::apply_theme(
            config.theme_mode,
            config.accent_color,
            config.card_radius,
            Some(window),
            cx,
        );

        let preview_mode = preview_step.is_some();
        let (is_send_window, initial_page, initial_files, send_mode) = match kind {
            WindowKind::Main(p) => (false, p, Vec::new(), SendUiMode::InApp),
            WindowKind::Send { files, mode } => (true, NavPage::Home, files, mode),
        };
        let last_settings_page = if initial_page.is_settings_page() {
            initial_page
        } else {
            NavPage::General
        };
        let device_view = if config.prefer_list_view {
            DeviceViewMode::List
        } else {
            DeviceViewMode::Hub
        };

        let initial_dev_name = config.device_name.clone();
        let device_name_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("输入电脑显示名称")
                .default_value(initial_dev_name)
        });

        let initial_path = config.receive_dir.display().to_string();
        let path_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("选择或输入接收文件夹路径")
                .default_value(initial_path)
        });

        let initial_github_token = config.github_token.clone().unwrap_or_default();
        let github_token_input = cx.new(|cx| {
            InputState::new(window, cx)
                .masked(true)
                .placeholder("可选：填写只读 PAT（ghp_... / github_pat_...）")
                .default_value(initial_github_token)
        });

        let mut subscriptions = vec![
            cx.subscribe_in(&device_name_input, window, {
                let input = device_name_input.clone();
                move |this, _, ev: &InputEvent, _window, cx| match ev {
                    InputEvent::Change => {
                        let val = input.read(cx).value().trim().to_string();
                        if !val.is_empty() {
                            this.config.device_name = val;
                        }
                    }
                    InputEvent::Blur | InputEvent::PressEnter { .. } => {
                        this.save_config();
                        cx.notify();
                    }
                    _ => {}
                }
            }),
            cx.subscribe_in(&path_input, window, {
                let input = path_input.clone();
                move |this, _, ev: &InputEvent, _window, cx| match ev {
                    InputEvent::Change => {
                        let val = input.read(cx).value().to_string();
                        this.config.receive_dir = PathBuf::from(&val);
                        this.dir_exists = this.config.receive_dir.exists();
                        cx.notify();
                    }
                    InputEvent::Blur | InputEvent::PressEnter { .. } => {
                        this.save_config();
                        cx.notify();
                    }
                    _ => {}
                }
            }),
            cx.subscribe_in(&github_token_input, window, {
                let input = github_token_input.clone();
                move |this, _, ev: &InputEvent, _window, cx| match ev {
                    InputEvent::Change => {
                        let val = input.read(cx).value().to_string();
                        let next = crate::updater::normalize_github_token(Some(val.as_str()));
                        let cleared = this.config.github_token.is_some() && next.is_none();
                        this.config.github_token = next;
                        if cleared {
                            this.save_config();
                            cx.notify();
                        }
                    }
                    InputEvent::Blur => {
                        this.save_config();
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => {
                        this.save_github_token_and_check(cx);
                    }
                    _ => {}
                }
            }),
            cx.observe_window_appearance(window, |this, window, cx| {
                if this.config.theme_mode == ThemePreference::System {
                    theme::apply_theme(
                        this.config.theme_mode,
                        this.config.accent_color,
                        this.config.card_radius,
                        Some(window),
                        cx,
                    );
                    cx.notify();
                }
            }),
        ];

        let _ = &mut subscriptions;

        let (account, qr_status, session_status, devices, connected_peers, history, qr_image) =
            if preview_mode {
                build_preview_fixture()
            } else {
                (
                    None,
                    "点击下方按钮生成二维码，使用小米手机/平板扫码登录".into(),
                    "正在连接后台服务…".into(),
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                    None,
                )
            };

        let wake_signal = WakeSignal::new();
        let wake_cb: WakeCallback = {
            let sig = wake_signal.clone();
            Arc::new(move || sig.notify())
        };

        let window_visible = Arc::new(AtomicBool::new(true));
        let (daemon, tray) = if preview_mode {
            (None, None)
        } else {
            match crate::ipc::ensure_daemon_and_connect(wake_cb.clone(), is_send_window) {
                Ok(h) => {
                    let _ = h.tx.try_send(DaemonCommand::StartService);
                    (Some(h), None)
                }
                Err(e) => {
                    tracing::warn!(
                        "daemon IPC unavailable ({e:#}); falling back to embedded runtime"
                    );
                    let h = crate::daemon::spawn_daemon_with_sink(
                        config.clone(),
                        |_| {},
                        Some((wake_cb.clone(), window_visible.clone())),
                    );
                    let _ = h.tx.try_send(DaemonCommand::StartService);
                    let embedded_tray = if !is_send_window {
                        AppTray::new(
                            wake_cb.clone(),
                            TrayState {
                                show_tray: config.show_tray_icon,
                                clipboard_enabled: config.clipboard_sync_enabled,
                                auto_open_folder: config.auto_open_folder_on_receive,
                            },
                        )
                        .ok()
                    } else {
                        None
                    };
                    (Some(h), embedded_tray)
                }
            }
        };

        // Wake the event pump once immediately so initial IPC snapshot drains on frame 1.
        wake_signal.notify();

        let event_task = cx.spawn_in(window, async move |this, cx| {
            loop {
                wake_signal.notified().await;
                let alive = this.update_in(cx, |app, window, cx| {
                    app.drain_events(window, cx);
                });
                if alive.is_err() {
                    break;
                }
            }
        });

        #[cfg(target_os = "windows")]
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(60))
                .await;
            let _ = this.update_in(cx, |_, _, _| {
                win32_window::apply_app_icon_to_current_process_windows(&[
                    MAIN_WINDOW_TITLE,
                    SEND_WINDOW_TITLE,
                ]);
            });
        })
        .detach();

        let dir_exists = config.receive_dir.exists();
        let dir_presets = build_dir_presets();
        let logs_dir = hyperdrop_core::paths::logs_dir();
        let data_dir = hyperdrop_core::paths::data_dir();

        let initial_update = if preview_mode {
            crate::updater::UpdateSnapshot {
                last_checked_secs: Some(
                    crate::updater::now_unix_secs().saturating_sub(6 * 3600),
                ),
                ..Default::default()
            }
        } else {
            let staged = std::env::current_exe().ok().and_then(|exe| {
                crate::updater::load_valid_staged_update(
                    crate::updater::current_version(),
                    &exe,
                )
            });
            crate::updater::UpdateSnapshot::initial(
                config.last_update_check_secs,
                staged.as_ref(),
            )
        };

        let initial_transfer = match preview_step {
            Some(8) => Some(TransferSnapshot {
                direction: "来自 Xiaomi 17 Pro".into(),
                filename: "fuxi-ota_full-OS4.0.2.0.XMCCNXM-user-17.0-20261227.zip".into(),
                transferred: 1_048_576_000,
                total: 7_484_115_353,
                speed_bps: Some(67_947_724),
                status: "正在传输 (1/1)".into(),
                done: false,
                failed: false,
                cancelled: false,
                show_popup: true,
                peer_key: Some((std::net::Ipv4Addr::new(192, 168, 1, 24), 51888)),
            }),
            Some(9) => Some(TransferSnapshot {
                direction: "发送 → Xiaomi 17 Pro".into(),
                filename: "fuxi-ota_full-OS4.0.2.0.XMCCNXM-user-17.0-20261227.zip".into(),
                transferred: 5_089_198_440,
                total: 7_484_115_353,
                speed_bps: Some(61_236_838),
                status: "正在传输 (1/1)".into(),
                done: false,
                failed: false,
                cancelled: false,
                show_popup: true,
                peer_key: Some((std::net::Ipv4Addr::new(192, 168, 1, 24), 51888)),
            }),
            _ => None,
        };

        let initial_plugins = if preview_mode {
            crate::plugins::PluginCenterSnapshot::demo_preview()
        } else {
            crate::plugins::PluginCenterSnapshot::default()
        };

        let mut initial_phone_statuses = std::collections::BTreeMap::new();
        if preview_mode {
            initial_phone_statuses.insert(
                (std::net::Ipv4Addr::new(192, 168, 1, 24), 51888),
                hyperdrop_core::PhoneStatus {
                    battery: Some(hyperdrop_core::Battery {
                        percent: 86,
                        charging: true,
                    }),
                    ringing: Some(false),
                },
            );
            initial_phone_statuses.insert(
                (std::net::Ipv4Addr::new(192, 168, 1, 25), 51888),
                hyperdrop_core::PhoneStatus {
                    battery: Some(hyperdrop_core::Battery {
                        percent: 64,
                        charging: false,
                    }),
                    ringing: None,
                },
            );
        }

        let mut app = Self {
            is_send_window,
            page: initial_page,
            last_settings_page,
            device_view,
            config,
            account,
            avatar_image: None,
            avatar_loaded_path: None,
            qr_image,
            show_qr_panel: false,
            qr_status,
            session_status,
            devices: devices.clone(),
            connected_peers,
            phone_statuses: initial_phone_statuses,
            selected_peer: devices.first().map(|d| (d.ip, d.port)),
            peer_errors: std::collections::BTreeMap::new(),
            inspecting_peer_error: None,
            recipient_modal: None,
            history,
            recent_tab: RecentTab::Received,
            history_filter: HistoryFilter::All,
            selected_history_idx: None,
            history_notice: None,
            send_queue: initial_files,
            send_mode,
            send_awaiting_result: false,
            send_result_overlay: None,
            inline_notice: None,
            transfer: initial_transfer,
            update: initial_update,
            plugins: initial_plugins,
            logs: VecDeque::new(),
            logs_text_cache: SharedString::default(),
            daemon,
            tray,
            preview_mode,
            diag_report: None,
            diag_copied: false,
            diag_loading: false,
            diag_generation: 0,
            diag_current_run_only: true,
            #[cfg(target_os = "windows")]
            fw_configuring: false,
            #[cfg(target_os = "windows")]
            fw_notice: None,
            cloud_busy: false,
            cloud_notice: None,
            cloud_pcs: Vec::new(),
            cloud_pcs_loaded: false,
            logs_dir,
            data_dir,
            device_name_input,
            path_input,
            github_token_input,
            dir_presets,
            dir_exists,
            _window_visible: window_visible,
            last_outer_pos: None,
            _subscriptions: subscriptions,
            _bg_tasks: vec![event_task],
        };

        if initial_page == NavPage::Diagnostics {
            app.run_diagnostics(window, cx);
        }
        if initial_page == NavPage::Account && !preview_mode && app.account.is_none() {
            app.start_qr_login(cx);
        }

        app
    }

    pub(crate) fn palette(&self, window: &Window) -> Palette {
        let is_dark = theme::resolve_is_dark(self.config.theme_mode, Some(window.appearance()));
        Palette::build(is_dark, self.config.accent_color, self.config.card_radius)
    }

    fn rebuild_logs_text_cache(&mut self) {
        if self.logs.is_empty() {
            self.logs_text_cache = SharedString::default();
            return;
        }
        let mut buf = String::new();
        for (i, line) in self.logs.iter().rev().take(60).enumerate() {
            if i > 0 {
                buf.push('\n');
            }
            buf.push_str(line);
        }
        self.logs_text_cache = SharedString::from(buf);
    }

    fn drain_events(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut drained = Vec::new();
        if let Some(d) = &self.daemon {
            while let Ok(ev) = d.rx.try_recv() {
                drained.push(ev);
            }
        }
        let mut changed = !drained.is_empty();
        let mut logs_dirty = false;
        for ev in drained {
            if matches!(ev, DaemonEvent::Quit) {
                self.apply_daemon_event(ev, window, cx);
                return;
            }
            if matches!(ev, DaemonEvent::Log(_)) {
                logs_dirty = true;
            }
            self.apply_daemon_event(ev, window, cx);
        }
        if logs_dirty {
            self.rebuild_logs_text_cache();
        }

        let mut tray_actions = Vec::new();
        if let Some(t) = &self.tray {
            while let Some(act) = t.poll_action() {
                tray_actions.push(act);
            }
        }
        for act in tray_actions {
            changed = true;
            match act {
                TrayAction::OpenHome => {
                    self.navigate_to(NavPage::Home, window, cx);
                    window.activate_window();
                }
                TrayAction::OpenSend => crate::ipc::spawn_send_window(&[]),
                TrayAction::OpenSettings => {
                    self.navigate_to(NavPage::General, window, cx);
                    window.activate_window();
                }
                TrayAction::OpenDiagnostics => {
                    self.navigate_to(NavPage::Diagnostics, window, cx);
                    window.activate_window();
                }
                TrayAction::ToggleClipboard => {
                    self.config.clipboard_sync_enabled = !self.config.clipboard_sync_enabled;
                    self.save_config();
                }
                TrayAction::ToggleAutoOpenFolder => {
                    self.config.auto_open_folder_on_receive =
                        !self.config.auto_open_folder_on_receive;
                    self.save_config();
                }
                TrayAction::Quit => {
                    self.send_cmd(DaemonCommand::Shutdown);
                    self.daemon = None;
                    self.tray = None;
                    window.remove_window();
                    cx.quit();
                    return;
                }
            }
        }

        if changed {
            cx.notify();
        }
    }

    fn apply_daemon_event(
        &mut self,
        ev: DaemonEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            DaemonEvent::AccountUpdated(acc) => {
                if acc.is_some() {
                    self.show_qr_panel = false;
                }
                let changed = self.account.as_ref().map(|a| &a.id) != acc.as_ref().map(|a| &a.id);
                if changed {
                    self.cloud_pcs.clear();
                    self.cloud_pcs_loaded = false;
                }
                self.account = acc;
                self.sync_avatar_image();
            }
            DaemonEvent::QrReady { png_bytes } => {
                self.qr_image = Some(Arc::new(Image::from_bytes(ImageFormat::Png, png_bytes)));
            }
            DaemonEvent::QrStatus(s) => self.qr_status = s,
            DaemonEvent::CloudPcsUpdated(pcs) => {
                self.cloud_pcs = pcs;
                self.cloud_pcs_loaded = true;
                self.cloud_busy = false;
            }
            DaemonEvent::CloudActionResult { ok, message } => {
                self.cloud_busy = false;
                self.cloud_notice = Some((ok, message));
            }
            DaemonEvent::DevicesUpdated(d) => {
                prune_device_ui_state(
                    &d,
                    &mut self.selected_peer,
                    &mut self.peer_errors,
                    &mut self.inspecting_peer_error,
                );
                if self.selected_peer.is_none() && !d.is_empty() {
                    let preferred = d
                        .iter()
                        .find(|dev| self.connected_peers.contains(&(dev.ip, dev.port)))
                        .or_else(|| d.first());
                    self.selected_peer = preferred.map(|dev| (dev.ip, dev.port));
                }
                self.devices = d;
            }
            DaemonEvent::ConnectedPeersUpdated(peers) => self.connected_peers = peers,
            DaemonEvent::PhoneStatusesUpdated(statuses) => {
                self.phone_statuses = statuses.into_iter().collect();
            }
            DaemonEvent::HistoryUpdated(records) => self.history = records,
            DaemonEvent::ConfigUpdated(cfg) => {
                let appearance_changed = self.config.theme_mode != cfg.theme_mode
                    || self.config.accent_color != cfg.accent_color
                    || self.config.card_radius != cfg.card_radius;
                let dir_changed = self.config.receive_dir != cfg.receive_dir;
                let name_changed = self.config.device_name != cfg.device_name;
                let token_changed = self.config.github_token != cfg.github_token;
                self.config = cfg;
                self.dir_exists = self.config.receive_dir.exists();
                if appearance_changed {
                    theme::apply_theme(
                        self.config.theme_mode,
                        self.config.accent_color,
                        self.config.card_radius,
                        Some(window),
                        cx,
                    );
                }
                if dir_changed {
                    let text = self.config.receive_dir.display().to_string();
                    self.path_input.update(cx, |s, cx| {
                        s.set_value(text, window, cx);
                    });
                }
                if name_changed {
                    let name = self.config.device_name.clone();
                    self.device_name_input.update(cx, |s, cx| {
                        s.set_value(name, window, cx);
                    });
                }
                if token_changed {
                    let token = self.config.github_token.clone().unwrap_or_default();
                    self.github_token_input.update(cx, |s, cx| {
                        s.set_value(token, window, cx);
                    });
                }
                if let Some(t) = &self.tray {
                    t.apply_state(TrayState {
                        show_tray: self.config.show_tray_icon,
                        clipboard_enabled: self.config.clipboard_sync_enabled,
                        auto_open_folder: self.config.auto_open_folder_on_receive,
                    });
                }
            }
            DaemonEvent::NavigateTo(slug) => {
                if !self.is_send_window {
                    let target = NavPage::from_slug(&slug);
                    self.navigate_to(target, window, cx);
                    window.activate_window();
                }
            }
            DaemonEvent::AppendSendFiles(files) => {
                if self.is_send_window {
                    for p in files {
                        if !self.send_queue.contains(&p) {
                            self.send_queue.push(p);
                        }
                    }
                    window.activate_window();
                }
            }
            DaemonEvent::SessionState(s) => self.session_status = s,
            DaemonEvent::TransferUpdated(tr) => {
                if let Some(ref snap) = tr
                    && let Some(pk) = snap.peer_key
                {
                    if snap.done && snap.failed {
                        self.peer_errors.insert(
                            pk,
                            DeviceIssue {
                                title: format!("{}失败", snap.direction),
                                detail: snap.status.clone(),
                            },
                        );
                    } else if !snap.failed && !snap.cancelled {
                        self.peer_errors.remove(&pk);
                        if self.inspecting_peer_error == Some(pk) {
                            self.inspecting_peer_error = None;
                        }
                    }
                }
                if let Some(ref snap) = tr
                    && snap.done
                {
                    if self.send_awaiting_result {
                        self.send_awaiting_result = false;
                        if snap.cancelled {
                            self.send_result_overlay = None;
                        } else if snap.failed {
                            self.send_result_overlay =
                                Some((false, format!("发送失败：{}", snap.status)));
                        } else {
                            self.send_queue.clear();
                            self.send_result_overlay =
                                Some((true, format!("{} · 传输完成", snap.direction)));
                        }
                    }
                    // Auto-clear completed/cancelled transfer banner cleanly.
                    let delay = if snap.cancelled {
                        Duration::from_secs(3)
                    } else {
                        Duration::from_secs(4)
                    };
                    let clear_task = cx.spawn_in(window, async move |this, cx| {
                        cx.background_executor().timer(delay).await;
                        let _ = this.update(cx, |app, cx| {
                            if app.transfer.as_ref().is_some_and(|t| t.done) {
                                app.transfer = None;
                                cx.notify();
                            }
                        });
                    });
                    clear_task.detach();
                }
                self.transfer = tr;
            }
            DaemonEvent::UpdateStateChanged(upd) => {
                if let Some(ts) = upd.last_checked_secs {
                    self.config.last_update_check_secs =
                        self.config.last_update_check_secs.max(Some(ts));
                }
                self.update = upd;
            }
            DaemonEvent::PluginsUpdated(plugs) => {
                self.plugins = plugs;
            }
            DaemonEvent::ClipboardToast { .. } => {}
            DaemonEvent::Log(l) => {
                self.logs.push_back(l);
                while self.logs.len() > 250 {
                    self.logs.pop_front();
                }
            }
            DaemonEvent::Quit => {
                if !self.preview_mode {
                    let origin = window.bounds().origin;
                    let pos = [f32::from(origin.x), f32::from(origin.y)];
                    if pos[0].is_finite() && pos[1].is_finite() {
                        let _ = AppConfig::save_window_pos(self.is_send_window, pos);
                    }
                }
                self.daemon = None;
                self.tray = None;
                window.remove_window();
                cx.quit();
            }
        }
    }

    fn sync_avatar_image(&mut self) {
        let desired = self.account.as_ref().and_then(|a| a.avatar_path.clone());
        if desired == self.avatar_loaded_path {
            return;
        }
        self.avatar_loaded_path = desired.clone();
        self.avatar_image = desired.and_then(|p| {
            let bytes = std::fs::read(&p).ok()?;
            let fmt = match p
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .as_deref()
            {
                Some("png") => ImageFormat::Png,
                Some("webp") => ImageFormat::Webp,
                Some("gif") => ImageFormat::Gif,
                _ => ImageFormat::Jpeg,
            };
            Some(Arc::new(Image::from_bytes(fmt, bytes)))
        });
    }

    pub(crate) fn send_cmd(&self, cmd: DaemonCommand) {
        if let Some(d) = &self.daemon {
            let _ = d.tx.try_send(cmd);
        }
    }

    pub(crate) fn save_config(&mut self) {
        self.dir_exists = self.config.receive_dir.exists();
        if let Some(t) = &self.tray {
            t.apply_state(TrayState {
                show_tray: self.config.show_tray_icon,
                clipboard_enabled: self.config.clipboard_sync_enabled,
                auto_open_folder: self.config.auto_open_folder_on_receive,
            });
        }
        if !self.preview_mode {
            if self.daemon.is_some() {
                self.send_cmd(DaemonCommand::UpdateConfig(self.config.clone()));
            } else {
                let _ = self.config.save();
            }
        }
    }

    pub(crate) fn navigate_to(
        &mut self,
        target: NavPage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.page = target;
        if target.is_settings_page() {
            self.last_settings_page = target;
        }
        if target != NavPage::History {
            self.selected_history_idx = None;
            self.history_notice = None;
        }
        if target == NavPage::Diagnostics {
            self.run_diagnostics(window, cx);
        }
        if target == NavPage::Account && !self.preview_mode {
            if self.account.is_none() && self.qr_image.is_none() {
                self.start_qr_login(cx);
            } else if self.account.is_some() && !self.cloud_pcs_loaded && !self.cloud_busy {
                self.fetch_cloud_pcs(cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn set_device_view(&mut self, view: DeviceViewMode, cx: &mut Context<Self>) {
        if self.device_view != view {
            self.device_view = view;
            self.config.prefer_list_view = matches!(view, DeviceViewMode::List);
            self.save_config();
            cx.notify();
        }
    }

    pub(crate) fn filtered_history_records(&self) -> Vec<TransferRecord> {
        self.history
            .iter()
            .filter(|r| match self.history_filter {
                HistoryFilter::All => true,
                HistoryFilter::Received => !r.is_sent,
                HistoryFilter::Sent => r.is_sent,
            })
            .cloned()
            .collect()
    }

    pub(crate) fn delete_history_entry(&mut self, id: String, cx: &mut Context<Self>) {
        self.history.retain(|r| r.id != id);
        let remaining = self.filtered_history_records().len();
        self.selected_history_idx = match self.selected_history_idx {
            Some(_) if remaining == 0 => None,
            Some(idx) => Some(idx.min(remaining - 1)),
            None => None,
        };
        self.history_notice = Some("已删除该条传输记录".into());
        if !self.preview_mode {
            self.send_cmd(DaemonCommand::DeleteHistoryEntry(id));
        }
        cx.notify();
    }

    fn handle_app_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.recipient_modal.is_some() {
            recipient_modal::handle_modal_key_down(self, event, window, cx);
            return;
        }
        if self.is_send_window || self.page != NavPage::History {
            return;
        }
        let filtered = self.filtered_history_records();
        if filtered.is_empty() {
            self.selected_history_idx = None;
            return;
        }
        let key = event.keystroke.key.as_str();
        let ctrl_or_cmd = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
        match key {
            "up" | "k" => {
                let next = match self.selected_history_idx {
                    Some(i) => i.saturating_sub(1),
                    None => filtered.len().saturating_sub(1),
                };
                self.selected_history_idx = Some(next);
                self.history_notice = None;
                cx.stop_propagation();
                cx.notify();
            }
            "down" | "j" => {
                let next = match self.selected_history_idx {
                    Some(i) => (i + 1).min(filtered.len() - 1),
                    None => 0,
                };
                self.selected_history_idx = Some(next);
                self.history_notice = None;
                cx.stop_propagation();
                cx.notify();
            }
            "enter" => {
                if let Some(idx) = self.selected_history_idx
                    && let Some(rec) = filtered.get(idx)
                {
                    if !rec.failed && rec.path.exists() {
                        cx.open_with_system(&rec.path);
                        self.history_notice = Some(format!("已打开：{}", rec.display_title()));
                    } else {
                        let copy_text = rec.path.display().to_string();
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_text));
                        self.history_notice = Some(format!("已复制路径：{}", rec.display_title()));
                    }
                    cx.stop_propagation();
                    cx.notify();
                }
            }
            "c" if ctrl_or_cmd => {
                if let Some(idx) = self.selected_history_idx
                    && let Some(rec) = filtered.get(idx)
                {
                    let copy_text = rec.path.display().to_string();
                    cx.write_to_clipboard(ClipboardItem::new_string(copy_text));
                    self.history_notice = Some(format!("已复制文件路径：{}", rec.display_title()));
                    cx.stop_propagation();
                    cx.notify();
                }
            }
            "delete" | "backspace" => {
                if let Some(idx) = self.selected_history_idx
                    && let Some(rec) = filtered.get(idx)
                {
                    let id = rec.id.clone();
                    self.delete_history_entry(id, cx);
                    cx.stop_propagation();
                }
            }
            "escape" => {
                if self.selected_history_idx.is_some() {
                    self.selected_history_idx = None;
                    self.history_notice = None;
                    cx.stop_propagation();
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    pub(crate) fn set_theme_mode(
        &mut self,
        mode: ThemePreference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.config.theme_mode = mode;
        theme::apply_theme(
            self.config.theme_mode,
            self.config.accent_color,
            self.config.card_radius,
            Some(window),
            cx,
        );
        self.save_config();
        cx.notify();
    }

    fn cycle_theme_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = match self.config.theme_mode {
            ThemePreference::System => ThemePreference::Light,
            ThemePreference::Light => ThemePreference::Dark,
            ThemePreference::Dark => ThemePreference::System,
        };
        self.set_theme_mode(next, window, cx);
    }

    pub(crate) fn set_receive_dir(
        &mut self,
        dir: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.config.receive_dir = dir.clone();
        self.dir_exists = dir.exists();
        let text = dir.display().to_string();
        self.path_input.update(cx, |state, cx| {
            state.set_value(text, window, cx);
        });
        self.save_config();
        cx.notify();
    }

    pub(crate) fn pick_receive_dir_async(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择文件接收目录".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = this.update_in(cx, |app, window, cx| {
                    app.set_receive_dir(dir, window, cx);
                });
            }
        })
        .detach();
    }

    pub(crate) fn pick_files_async(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        send_target: Option<DeviceEndpoint>,
    ) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("选择要发送的文件".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && !paths.is_empty()
            {
                let _ = this.update_in(cx, |app, window, cx| {
                    if let Some(dev) = send_target {
                        app.send_dropped_files_to_device(dev, &paths, window, cx);
                    } else {
                        app.add_paths_to_queue(&paths, cx);
                    }
                });
            }
        })
        .detach();
    }

    pub(crate) fn pick_folders_async(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        send_target: Option<DeviceEndpoint>,
    ) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("选择要发送的文件夹".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && !paths.is_empty()
            {
                let _ = this.update_in(cx, |app, window, cx| {
                    if let Some(dev) = send_target {
                        app.send_dropped_files_to_device(dev, &paths, window, cx);
                    } else {
                        app.add_paths_to_queue(&paths, cx);
                    }
                });
            }
        })
        .detach();
    }

    pub(crate) fn add_paths_to_queue(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let mut added = 0usize;
        for p in paths {
            if !self.send_queue.contains(p) {
                self.send_queue.push(p.clone());
                added += 1;
            }
        }
        if added > 0 {
            self.inline_notice = None;
            self.send_result_overlay = None;
            cx.notify();
        }
    }

    pub(crate) fn handle_general_file_drop(
        &mut self,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        // When logged in and multiple devices are available in the main window, prompt to pick
        // the target device (matching oplus-connect-gui's non-card drop interaction).
        if !self.is_send_window && self.account.is_some() && self.devices.len() >= 2 {
            let targets =
                recipient_modal::sort_targets_connected_first(&self.devices, &self.connected_peers);
            let selected_idx = self
                .selected_peer
                .and_then(|sel| targets.iter().position(|d| (d.ip, d.port) == sel))
                .unwrap_or(0);
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            if let Some(mut old) = self.recipient_modal.take() {
                old.cleanup_temp_dir();
            }
            self.recipient_modal = Some(recipient_modal::RecipientModalState {
                focus_handle: focus,
                targets,
                selected_idx,
                kind: recipient_modal::RecipientModalKind::Files {
                    paths: paths.to_vec(),
                },
            });
            cx.notify();
            return;
        }
        self.add_paths_to_queue(paths, cx);
    }

    pub(crate) fn open_clipboard_image_review(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (images, temp_dir) = if self.preview_mode {
            (recipient_modal::build_demo_preview_images(), None)
        } else {
            let clip_text = cx.read_from_clipboard().and_then(|i| i.text());
            match recipient_modal::stage_clipboard_images(clip_text.as_deref()) {
                Some(pair) => pair,
                None => {
                    self.inline_notice =
                        Some("剪贴板中未检测到图片，可先截图或复制图片文件后再试。".into());
                    cx.notify();
                    return;
                }
            }
        };
        if images.is_empty() {
            self.inline_notice = Some("剪贴板中未检测到可发送的图片。".into());
            cx.notify();
            return;
        }
        let targets =
            recipient_modal::sort_targets_connected_first(&self.devices, &self.connected_peers);
        let selected_idx = self
            .selected_peer
            .and_then(|sel| targets.iter().position(|d| (d.ip, d.port) == sel))
            .unwrap_or(0);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        if let Some(mut old) = self.recipient_modal.take() {
            old.cleanup_temp_dir();
        }
        self.inline_notice = None;
        self.recipient_modal = Some(recipient_modal::RecipientModalState {
            focus_handle: focus,
            targets,
            selected_idx,
            kind: recipient_modal::RecipientModalKind::ClipboardImages {
                images,
                page: 0,
                temp_dir,
            },
        });
        cx.notify();
    }

    pub(crate) fn confirm_recipient_modal(&mut self, target_idx: usize, cx: &mut Context<Self>) {
        let Some(modal) = self.recipient_modal.take() else {
            return;
        };
        let Some(dev) = modal.targets.get(target_idx).cloned() else {
            cx.notify();
            return;
        };
        let files = modal.paths();
        self.selected_peer = Some((dev.ip, dev.port));
        self.dispatch_send(dev, files, cx);
    }

    pub(crate) fn stage_recipient_modal_files(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = self.recipient_modal.take() else {
            return;
        };
        let files = modal.paths();
        self.add_paths_to_queue(&files, cx);
        cx.notify();
    }

    pub(crate) fn cancel_recipient_modal(&mut self, cx: &mut Context<Self>) {
        if let Some(mut modal) = self.recipient_modal.take() {
            modal.cleanup_temp_dir();
            cx.notify();
        }
    }

    pub(crate) fn paste_from_clipboard_into_queue(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let clip_text = cx.read_from_clipboard().and_then(|i| i.text());
        if let Some((images, temp_dir)) = recipient_modal::stage_clipboard_images(clip_text.as_deref())
            && !images.is_empty()
        {
            let targets =
                recipient_modal::sort_targets_connected_first(&self.devices, &self.connected_peers);
            let selected_idx = self
                .selected_peer
                .and_then(|sel| targets.iter().position(|d| (d.ip, d.port) == sel))
                .unwrap_or(0);
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            if let Some(mut old) = self.recipient_modal.take() {
                old.cleanup_temp_dir();
            }
            self.inline_notice = None;
            self.recipient_modal = Some(recipient_modal::RecipientModalState {
                focus_handle: focus,
                targets,
                selected_idx,
                kind: recipient_modal::RecipientModalKind::ClipboardImages {
                    images,
                    page: 0,
                    temp_dir,
                },
            });
            cx.notify();
            return;
        }
        let Some(text) = clip_text else {
            self.inline_notice =
                Some("剪贴板为空或暂不支持该格式，可复制图片、文件路径或文本后再粘贴。".into());
            cx.notify();
            return;
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            self.inline_notice = Some("剪贴板文本为空。".into());
            cx.notify();
            return;
        }
        let mut existing_paths = Vec::new();
        for line in trimmed.lines() {
            let candidate = line
                .trim()
                .trim_matches('"')
                .strip_prefix("file://")
                .unwrap_or_else(|| line.trim().trim_matches('"'));
            let p = PathBuf::from(candidate);
            if p.exists() {
                existing_paths.push(p);
            }
        }
        if !existing_paths.is_empty() {
            self.handle_general_file_drop(&existing_paths, window, cx);
            return;
        }
        // Save clipboard text as a temporary UTF-8 note file so it can be sent cleanly via MiShare.
        let note_path = std::env::temp_dir().join("HyperDrop剪贴板文本.txt");
        if std::fs::write(&note_path, trimmed.as_bytes()).is_ok() {
            if !self.send_queue.contains(&note_path) {
                self.send_queue.push(note_path);
            }
            self.inline_notice = Some("已将剪贴板文本打包为「HyperDrop剪贴板文本.txt」，点击上方设备即可发送。".into());
        } else {
            self.inline_notice = Some("无法创建剪贴板临时文本文件。".into());
        }
        cx.notify();
    }

    pub(crate) fn trigger_device_send(
        &mut self,
        dev: DeviceEndpoint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.account.is_none() {
            if self.is_send_window {
                crate::ipc::spawn_main_window("account");
            } else {
                self.navigate_to(NavPage::Account, window, cx);
                self.start_qr_login(cx);
            }
            return;
        }
        if self.send_queue.is_empty() {
            self.pick_files_async(window, cx, Some(dev));
            return;
        }
        let files = self.send_queue.clone();
        self.dispatch_send(dev, files, cx);
    }

    pub(crate) fn send_dropped_files_to_device(
        &mut self,
        dev: DeviceEndpoint,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        if self.account.is_none() {
            self.add_paths_to_queue(paths, cx);
            if !self.is_send_window {
                self.navigate_to(NavPage::Account, window, cx);
                self.start_qr_login(cx);
            }
            return;
        }
        self.dispatch_send(dev, paths.to_vec(), cx);
    }

    fn dispatch_send(
        &mut self,
        dev: DeviceEndpoint,
        files: Vec<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if files.is_empty() {
            return;
        }
        self.send_awaiting_result = true;
        self.send_result_overlay = None;
        self.inline_notice = None;
        if self.preview_mode {
            let name = files[0]
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "文件".into());
            self.transfer = Some(TransferSnapshot {
                direction: format!("发送 → {}", dev.name),
                filename: name,
                transferred: 5_089_198_440,
                total: 7_484_115_353,
                speed_bps: Some(67_947_724),
                status: "预览模式演示中".into(),
                done: false,
                failed: false,
                cancelled: false,
                show_popup: true,
                peer_key: Some((dev.ip, dev.port)),
            });
        } else {
            self.send_cmd(DaemonCommand::SendFiles(dev, files));
        }
        cx.notify();
    }

    pub(crate) fn cancel_transfer(&mut self, cx: &mut Context<Self>) {
        self.send_awaiting_result = false;
        if self.preview_mode {
            if let Some(ref mut tr) = self.transfer {
                let label = if tr.direction.starts_with("发送") {
                    "已取消发送"
                } else {
                    "已取消接收"
                };
                tr.status = label.into();
                tr.done = true;
                tr.failed = false;
                tr.cancelled = true;
            }
        } else {
            self.send_cmd(DaemonCommand::CancelTransfer);
        }
        cx.notify();
    }

    pub(crate) fn refresh_devices(&mut self) {
        self.send_cmd(DaemonCommand::RefreshDevices);
    }

    pub(crate) fn connect_device(&mut self, dev: DeviceEndpoint) {
        self.send_cmd(DaemonCommand::ConnectDevice(dev));
    }

    pub(crate) fn start_qr_login(&mut self, cx: &mut Context<Self>) {
        self.show_qr_panel = true;
        if !self.preview_mode {
            self.qr_image = None;
            self.qr_status = "正在申请小米账号登录二维码…".into();
            self.send_cmd(DaemonCommand::StartQrLogin);
        }
        cx.notify();
    }

    pub(crate) fn cancel_qr_login(&mut self, cx: &mut Context<Self>) {
        self.show_qr_panel = false;
        self.send_cmd(DaemonCommand::CancelQrLogin);
        cx.notify();
    }

    pub(crate) fn logout(&mut self, cx: &mut Context<Self>) {
        self.show_qr_panel = false;
        self.qr_image = None;
        self.account = None;
        self.cloud_busy = false;
        self.cloud_notice = None;
        self.cloud_pcs.clear();
        self.cloud_pcs_loaded = false;
        self.connected_peers.clear();
        self.send_cmd(DaemonCommand::Logout);
        cx.notify();
    }

    pub(crate) fn fetch_cloud_pcs(&mut self, cx: &mut Context<Self>) {
        if self.cloud_busy {
            return;
        }
        if self.preview_mode {
            self.cloud_pcs = vec![CloudPcDevice {
                did: "preview-current".into(),
                origin_did: "win-preview".into(),
                device_type: 4,
                display_name: self.config.device_name.clone(),
                is_current: true,
                biz_code: 1,
            }];
            self.cloud_pcs_loaded = true;
            cx.notify();
            return;
        }
        self.cloud_busy = true;
        self.cloud_notice = Some((true, "正在拉取小米云端电脑设备列表…".into()));
        self.send_cmd(DaemonCommand::FetchCloudPcs);
        cx.notify();
    }

    pub(crate) fn delete_cloud_pc(&mut self, pc: &CloudPcDevice, cx: &mut Context<Self>) {
        if self.cloud_busy || pc.is_current {
            return;
        }
        if self.preview_mode {
            self.cloud_pcs.retain(|p| p.did != pc.did);
            self.cloud_notice = Some((true, "预览模式：已模拟从云端移除该电脑。".into()));
            cx.notify();
            return;
        }
        self.cloud_busy = true;
        let label = if pc.display_name.trim().is_empty() {
            "未命名电脑"
        } else {
            pc.display_name.trim()
        };
        self.cloud_notice = Some((true, format!("正在从小米云端删除「{label}」…")));
        self.send_cmd(DaemonCommand::DeleteCloudPc {
            biz_code: pc.biz_code,
            did: pc.did.clone(),
            origin_did: pc.origin_did.clone(),
            device_type: pc.device_type,
        });
        cx.notify();
    }

    pub(crate) fn sync_cloud_device_name(&mut self, cx: &mut Context<Self>) {
        if self.cloud_busy {
            return;
        }
        if self.preview_mode {
            self.cloud_notice = Some((
                true,
                format!("预览模式：已模拟同步本机名称「{}」到小米云端。", self.config.device_name),
            ));
            cx.notify();
            return;
        }
        self.cloud_busy = true;
        self.cloud_notice = Some((true, "正在同步本机显示名称到小米云端…".into()));
        self.send_cmd(DaemonCommand::SyncCloudDeviceName);
        cx.notify();
    }

    pub(crate) fn cleanup_cloud_duplicates(&mut self, cx: &mut Context<Self>) {
        if self.cloud_busy {
            return;
        }
        if self.preview_mode {
            self.cloud_notice = Some((
                true,
                "预览模式：已模拟清理云端重复的「我的小米笔记本」残留设备。".into(),
            ));
            cx.notify();
            return;
        }
        self.cloud_busy = true;
        self.cloud_notice = Some((true, "正在查询并清理小米云端重复电脑设备…".into()));
        self.send_cmd(DaemonCommand::CleanupCloudDuplicates);
        cx.notify();
    }

    pub(crate) fn clear_history(&mut self, cx: &mut Context<Self>) {
        self.history.clear();
        self.send_cmd(DaemonCommand::ClearHistory);
        cx.notify();
    }

    pub(crate) fn has_pending_update(&self) -> bool {
        matches!(
            self.update.phase,
            crate::updater::UpdatePhase::Available | crate::updater::UpdatePhase::ReadyToInstall
        )
    }

    pub(crate) fn save_github_token_and_check(&mut self, cx: &mut Context<Self>) {
        let raw = self.github_token_input.read(cx).value().to_string();
        self.config.github_token = crate::updater::normalize_github_token(Some(raw.as_str()));
        self.save_config();
        self.check_for_updates(cx);
    }

    pub(crate) fn check_for_updates(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.update.phase,
            crate::updater::UpdatePhase::Checking
                | crate::updater::UpdatePhase::Downloading
                | crate::updater::UpdatePhase::Applying
        ) {
            return;
        }
        let raw_token = self.github_token_input.read(cx).value().to_string();
        let normalized_token = crate::updater::normalize_github_token(Some(raw_token.as_str()));
        if self.config.github_token != normalized_token {
            self.config.github_token = normalized_token;
            self.save_config();
        }
        if self.preview_mode {
            let now = crate::updater::now_unix_secs();
            self.update.last_checked_secs = Some(now);
            self.config.last_update_check_secs = Some(now);
            self.update.phase = crate::updater::UpdatePhase::UpToDate;
            self.update.error = None;
            cx.notify();
            return;
        }
        self.update.phase = crate::updater::UpdatePhase::Checking;
        self.update.error = None;
        self.send_cmd(DaemonCommand::CheckForUpdates);
        cx.notify();
    }

    pub(crate) fn download_update(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.update.phase,
            crate::updater::UpdatePhase::Downloading | crate::updater::UpdatePhase::Applying
        ) {
            return;
        }
        if self.preview_mode {
            self.update.phase = crate::updater::UpdatePhase::ReadyToInstall;
            self.update.staged_ready = true;
            cx.notify();
            return;
        }
        self.update.phase = crate::updater::UpdatePhase::Downloading;
        self.update.error = None;
        self.send_cmd(DaemonCommand::DownloadUpdate);
        cx.notify();
    }

    pub(crate) fn install_update(&mut self, cx: &mut Context<Self>) {
        if self.update.phase == crate::updater::UpdatePhase::Applying {
            return;
        }
        if self.preview_mode {
            self.update.phase = crate::updater::UpdatePhase::Applying;
            cx.notify();
            return;
        }
        self.update.phase = crate::updater::UpdatePhase::Applying;
        self.update.error = None;
        self.send_cmd(DaemonCommand::InstallUpdate);
        cx.notify();
    }

    pub(crate) fn is_mirror_plugin_ready(&self) -> bool {
        self.plugins
            .is_plugin_ready(hyperdrop_plugin_ipc::MIRROR_PLUGIN_ID)
    }

    pub(crate) fn refresh_plugins(&mut self, cx: &mut Context<Self>) {
        if self.plugins.refreshing {
            return;
        }
        if self.preview_mode {
            self.plugins.notice = Some((
                true,
                "预览模式：已模拟刷新官方插件目录（plugins-v1）及本地状态。".into(),
            ));
            cx.notify();
            return;
        }
        self.plugins.refreshing = true;
        self.send_cmd(DaemonCommand::RefreshPlugins);
        cx.notify();
    }

    pub(crate) fn install_plugin(&mut self, plugin_id: String, cx: &mut Context<Self>) {
        if self.preview_mode {
            self.plugins.notice = Some((true, format!("预览模式：已模拟安装插件 {plugin_id}。")));
            cx.notify();
            return;
        }
        self.send_cmd(DaemonCommand::InstallPlugin(plugin_id));
        cx.notify();
    }

    pub(crate) fn uninstall_plugin(&mut self, plugin_id: String, cx: &mut Context<Self>) {
        if self.preview_mode {
            self.plugins.notice = Some((true, format!("预览模式：已模拟卸载插件 {plugin_id}。")));
            cx.notify();
            return;
        }
        self.send_cmd(DaemonCommand::UninstallPlugin(plugin_id));
        cx.notify();
    }

    pub(crate) fn pick_plugin_zip_async(
        &mut self,
        plugin_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.preview_mode {
            self.plugins.notice = Some((
                true,
                "预览模式：可选择本地构建的 HyperDrop-v*-plugin-mirror-win64.zip 压缩包离线安装。".into(),
            ));
            cx.notify();
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择插件 ZIP 压缩包".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(zip_path) = paths.into_iter().next()
            {
                let _ = this.update(cx, |app, cx| {
                    app.send_cmd(DaemonCommand::ImportPluginZip {
                        plugin_id: plugin_id.clone(),
                        zip_path,
                    });
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(crate) fn launch_mirror(
        &mut self,
        peer: Option<DeviceEndpoint>,
        package: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.preview_mode {
            let label = peer
                .as_ref()
                .map(|p| format!("（目标设备：{}）", p.name))
                .unwrap_or_default();
            self.plugins.notice = Some((
                true,
                format!("预览模式：已模拟启动「妙享桌面」独立投屏窗口{label}。"),
            ));
            cx.notify();
            return;
        }
        self.send_cmd(DaemonCommand::LaunchMirror { peer, package });
        cx.notify();
    }

    pub(crate) fn toggle_ring_phone(
        &mut self,
        peer_key: (std::net::Ipv4Addr, u16),
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if self.preview_mode {
            if let Some(st) = self.phone_statuses.get_mut(&peer_key) {
                st.ringing = Some(enabled);
            }
            self.inline_notice = Some(if enabled {
                "预览模式：已模拟让手机响铃寻机。".into()
            } else {
                "预览模式：已停止手机响铃。".into()
            });
            cx.notify();
            return;
        }
        self.send_cmd(DaemonCommand::RingPhone { peer_key, enabled });
        cx.notify();
    }

    pub(crate) fn select_peer(
        &mut self,
        peer_key: (std::net::Ipv4Addr, u16),
        cx: &mut Context<Self>,
    ) {
        if self.selected_peer != Some(peer_key) {
            self.selected_peer = Some(peer_key);
            cx.notify();
        }
    }

    pub(crate) fn toggle_inspect_peer_error(
        &mut self,
        peer_key: (std::net::Ipv4Addr, u16),
        cx: &mut Context<Self>,
    ) {
        if self.inspecting_peer_error == Some(peer_key) {
            self.inspecting_peer_error = None;
        } else {
            self.selected_peer = Some(peer_key);
            self.inspecting_peer_error = Some(peer_key);
        }
        cx.notify();
    }

    pub(crate) fn dismiss_peer_error(
        &mut self,
        peer_key: (std::net::Ipv4Addr, u16),
        cx: &mut Context<Self>,
    ) {
        self.peer_errors.remove(&peer_key);
        if self.inspecting_peer_error == Some(peer_key) {
            self.inspecting_peer_error = None;
        }
        cx.notify();
    }

    pub(crate) fn run_diagnostics(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.diag_copied = false;
        if self.preview_mode {
            self.diag_report = Some(diagnostics::demo_report());
            self.diag_loading = false;
            cx.notify();
            return;
        }
        self.diag_generation = self.diag_generation.wrapping_add(1);
        let generation = self.diag_generation;
        let cfg = self.config.clone();
        let current_run_only = self.diag_current_run_only;
        self.diag_loading = true;
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        if std::thread::Builder::new()
            .name("hyperdrop-diag".into())
            .spawn(move || {
                let report = diagnostics::run_diagnostics_with_scope(&cfg, current_run_only);
                let _ = tx.send(report);
            })
            .is_err()
        {
            self.diag_loading = false;
            cx.notify();
            return;
        }

        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update(cx, |app, cx| {
                if app.diag_generation == generation {
                    if let Ok(report) = res {
                        app.diag_report = Some(report);
                    }
                    app.diag_loading = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn set_diag_scope(
        &mut self,
        current_run_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.diag_current_run_only == current_run_only && self.diag_report.is_some() {
            return;
        }
        self.diag_current_run_only = current_run_only;
        self.run_diagnostics(window, cx);
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn configure_firewall(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.fw_configuring {
            return;
        }
        if self.preview_mode {
            self.fw_notice = Some((
                true,
                "预览模式：已模拟放行专用与公用网络（含 P2P 热点）TCP/UDP 入站规则。".into(),
            ));
            cx.notify();
            return;
        }
        self.fw_configuring = true;
        self.fw_notice = Some((
            true,
            "请在系统管理员（UAC）授权弹窗中点击「是」完成防火墙配置…".into(),
        ));
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        if std::thread::Builder::new()
            .name("hyperdrop-fw-uac".into())
            .spawn(move || {
                let outcome = crate::firewall::configure_windows_firewall();
                let _ = tx.send(outcome);
            })
            .is_err()
        {
            self.fw_configuring = false;
            self.fw_notice = Some((false, "无法启动防火墙配置线程，请重试。".into()));
            cx.notify();
            return;
        }

        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update_in(cx, |app, window, cx| {
                app.fw_configuring = false;
                match res {
                    Ok(crate::firewall::FirewallOutcome::Configured { removed_blocks }) => {
                        let msg = if removed_blocks > 0 {
                            format!(
                                "防火墙已放行专用与公用网络（含 P2P 直连热点）TCP/UDP 入站，并自动清理 {removed_blocks} 条冲突阻止规则。"
                            )
                        } else {
                            "防火墙已放行专用与公用网络（含 P2P 直连热点）TCP/UDP 入站规则。".into()
                        };
                        app.fw_notice = Some((true, msg));
                        app.run_diagnostics(window, cx);
                    }
                    Ok(crate::firewall::FirewallOutcome::Cancelled) => {
                        app.fw_notice = Some((false, "已取消管理员授权，防火墙规则未修改。".into()));
                    }
                    Ok(crate::firewall::FirewallOutcome::Failed(err)) => {
                        app.fw_notice = Some((false, err));
                        app.run_diagnostics(window, cx);
                    }
                    Err(_) => {
                        app.fw_notice = Some((false, "防火墙配置任务异常中断，请重试。".into()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn persist_window_pos(&mut self, window: &Window) {
        if self.preview_mode {
            return;
        }
        let origin = window.bounds().origin;
        let pos = [f32::from(origin.x), f32::from(origin.y)];
        if !pos[0].is_finite() || !pos[1].is_finite() {
            return;
        }
        if self.last_outer_pos == Some(pos) {
            return;
        }
        self.last_outer_pos = Some(pos);
        if self.daemon.is_some() {
            self.send_cmd(DaemonCommand::UpdateWindowPos {
                is_send: self.is_send_window,
                pos,
            });
        } else {
            let _ = AppConfig::save_window_pos(self.is_send_window, pos);
        }
    }

    fn render_window_controls(&self, pal: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let theme_icon = match self.config.theme_mode {
            ThemePreference::System => AppIcon::Monitor,
            ThemePreference::Light => AppIcon::Sun,
            ThemePreference::Dark => AppIcon::Moon,
        };

        #[allow(unused_mut)]
        let mut right = h_flex().flex_shrink_0().h_full().items_center().gap(px(4.0)).child(
            div()
                .id("chrome-theme-cycle")
                .h(px(28.0))
                .w(px(28.0))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(move |s| s.bg(pal.subtle_btn_hover))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.cycle_theme_mode(window, cx);
                }))
                .child(
                    theme::icon(theme_icon)
                        .size(px(14.0))
                        .text_color(pal.text_secondary),
                ),
        );

        #[cfg(target_os = "windows")]
        {
            right = right
                .child(
                    div()
                        .id("chrome-win-min")
                        .h(px(28.0))
                        .w(px(28.0))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .window_control_area(WindowControlArea::Min)
                        .hover(move |s| s.bg(pal.subtle_btn_hover))
                        .child(
                            theme::icon(AppIcon::WindowMinimize)
                                .size(px(12.5))
                                .text_color(pal.text_secondary),
                        ),
                )
                .child(
                    div()
                        .id("chrome-win-close")
                        .h(px(28.0))
                        .w(px(28.0))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .window_control_area(WindowControlArea::Close)
                        .hover(move |s| s.bg(pal.red_soft).text_color(pal.red))
                        .child(
                            theme::icon(AppIcon::WindowClose)
                                .size(px(12.5))
                                .text_color(pal.text_secondary),
                        ),
                );
        }

        #[cfg(not(target_os = "windows"))]
        {
            right = right
                .child(
                    div()
                        .id("chrome-lin-min")
                        .h(px(28.0))
                        .w(px(28.0))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(move |s| s.bg(pal.subtle_btn_hover))
                        .on_click(|_, window, _| window.minimize_window())
                        .child(
                            theme::icon(AppIcon::Minus)
                                .size(px(13.0))
                                .text_color(pal.text_secondary),
                        ),
                )
                .child(
                    div()
                        .id("chrome-lin-close")
                        .h(px(28.0))
                        .w(px(28.0))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(move |s| s.bg(pal.red_soft).text_color(pal.red))
                        .on_click(|_, window, _| window.remove_window())
                        .child(
                            theme::icon(AppIcon::X)
                                .size(px(13.0))
                                .text_color(pal.text_secondary),
                        ),
                );
        }

        right
    }

    /// Compact titlebar strictly for the standalone `--send-ui` window.
    fn render_send_chrome_bar(&self, pal: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .w_full()
            .h(px(44.0))
            .flex_shrink_0()
            .bg(pal.list_canvas)
            .border_b_1()
            .border_color(pal.divider)
            .items_center()
            .px(px(12.0))
            .gap(px(8.0))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .h(px(22.0))
                            .w(px(22.0))
                            .rounded(px(6.0))
                            .bg(pal.accent)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                theme::icon(AppIcon::Zap)
                                    .size(px(13.0))
                                    .text_color(pal.accent_fg),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_semibold()
                            .text_color(pal.text_primary)
                            .child(SEND_WINDOW_TITLE),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag),
            )
            .child(self.render_window_controls(pal, cx))
    }

    /// Full-height seamless left sidebar modeled directly on oplus-connect-gui's WindowFrame:
    /// pure white (light) / dark slate (dark), top brand drag header, 4 clean core workspace
    /// tabs with neutral selection pills, and a single Settings entry anchored at the bottom.
    fn render_sidebar(&self, pal: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let online_count = self.connected_peers.len();
        let staged_count = self.send_queue.len();
        let settings_active = self.page.is_settings_page();
        let settings_dot = if self.has_pending_update() {
            Some(if self.update.staged_ready {
                pal.green
            } else {
                pal.accent
            })
        } else if self.account.is_none() {
            Some(pal.amber)
        } else {
            None
        };
        let status_dot_color = if self.account.is_none() {
            pal.amber
        } else if online_count > 0 {
            pal.green
        } else {
            pal.text_muted
        };

        let nav_item = |page: NavPage,
                        icon_name: AppIcon,
                        label: &'static str,
                        badge_count: Option<usize>,
                        cx: &mut Context<Self>| {
            let selected = self.page == page;
            let text_col = if selected {
                pal.text_primary
            } else {
                pal.text_secondary
            };
            let icon_col = if selected {
                pal.text_primary
            } else {
                pal.text_secondary
            };

            h_flex()
                .id(SharedString::from(format!("nav-{}", page.slug())))
                .w_full()
                .h(px(theme::SIDEBAR_ITEM_HEIGHT_PX))
                .px(px(theme::SIDEBAR_PADDING_X_PX))
                .rounded(px(theme::RADIUS_CARD_SM))
                .bg(if selected {
                    pal.selection_overlay
                } else {
                    gpui_kit::transparent_black()
                })
                .items_center()
                .justify_between()
                .cursor_pointer()
                .when(!selected, |el| el.hover(move |s| s.bg(pal.subtle_btn_bg)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.navigate_to(page, window, cx);
                }))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(10.0))
                        .child(
                            div()
                                .size(px(20.0))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    theme::icon(icon_name)
                                        .size(px(17.0))
                                        .text_color(icon_col),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(theme::FONT_BODY))
                                .when(selected, |el| el.font_semibold())
                                .text_color(text_col)
                                .child(label),
                        ),
                )
                .when_some(badge_count, |el, count| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .pr(px(2.0))
                            .text_size(px(11.5))
                            .font_medium()
                            .text_color(if selected {
                                pal.text_primary
                            } else {
                                pal.text_muted
                            })
                            .child(if count > 99 {
                                "99+".to_string()
                            } else {
                                count.to_string()
                            }),
                    )
                })
        };

        v_flex()
            .w(px(theme::SIDEBAR_WIDTH_PX))
            .h_full()
            .flex_shrink_0()
            .bg(pal.sidebar_bg)
            .border_r_1()
            .border_color(pal.divider)
            .pb(px(theme::SIDEBAR_PADDING_X_PX))
            .justify_between()
            .child(
                v_flex()
                    .w_full()
                    .child(
                        // Top brand header integrated into the sidebar drag strip
                        h_flex()
                            .id("sidebar-brand-header")
                            .w_full()
                            .h(px(theme::PAGE_HEADER_HEIGHT_PX))
                            .flex_shrink_0()
                            .pl(px(18.0))
                            .pr(px(14.0))
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .window_control_area(WindowControlArea::Drag)
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(9.0))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .size(px(22.0))
                                            .flex_shrink_0()
                                            .rounded(px(6.5))
                                            .bg(pal.accent)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                theme::icon(AppIcon::Zap)
                                                    .size(px(13.0))
                                                    .text_color(pal.accent_fg),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_size(px(14.5))
                                            .font_semibold()
                                            .text_color(pal.text_primary)
                                            .child(MAIN_WINDOW_TITLE),
                                    ),
                            )
                            .child(
                                div()
                                    .size(px(7.0))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(status_dot_color),
                            ),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .px(px(theme::SIDEBAR_PADDING_X_PX))
                            .gap(px(4.0))
                            .child(nav_item(
                                NavPage::Home,
                                AppIcon::Monitor,
                                "设备",
                                (online_count > 0).then_some(online_count),
                                cx,
                            ))
                            .child(nav_item(
                                NavPage::TransferHub,
                                AppIcon::ArrowLeftRight,
                                "文件互传",
                                (staged_count > 0).then_some(staged_count),
                                cx,
                            ))
                            .child(nav_item(
                                NavPage::Plugins,
                                AppIcon::Blocks,
                                "扩展插件",
                                None,
                                cx,
                            ))
                            .child(nav_item(
                                NavPage::History,
                                AppIcon::Clock,
                                "传输历史",
                                None,
                                cx,
                            )),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .px(px(theme::SIDEBAR_PADDING_X_PX))
                    .child(
                        h_flex()
                            .id("sidebar-settings-footer")
                            .w_full()
                            .h(px(theme::SIDEBAR_ITEM_HEIGHT_PX))
                            .px(px(theme::SIDEBAR_PADDING_X_PX))
                            .rounded(px(theme::RADIUS_CARD_SM))
                            .bg(if settings_active {
                                pal.selection_overlay
                            } else {
                                gpui_kit::transparent_black()
                            })
                            .items_center()
                            .justify_between()
                            .cursor_pointer()
                            .when(!settings_active, |el| {
                                el.hover(move |s| s.bg(pal.subtle_btn_bg))
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                let target = if this.account.is_none()
                                    && !this.page.is_settings_page()
                                {
                                    NavPage::Account
                                } else {
                                    this.last_settings_page
                                };
                                this.navigate_to(target, window, cx);
                            }))
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(10.0))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .size(px(20.0))
                                            .flex_shrink_0()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(
                                                theme::icon(AppIcon::Settings)
                                                    .size(px(17.0))
                                                    .text_color(if settings_active {
                                                        pal.text_primary
                                                    } else {
                                                        pal.text_secondary
                                                    }),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(theme::FONT_BODY))
                                            .when(settings_active, |el| el.font_semibold())
                                            .text_color(if settings_active {
                                                pal.text_primary
                                            } else {
                                                pal.text_secondary
                                            })
                                            .child("设置"),
                                    ),
                            )
                            .when_some(settings_dot, |el, dot| {
                                el.child(
                                    div()
                                        .size(px(7.0))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .bg(dot),
                                )
                            }),
                    ),
            )
    }

    /// Unified 52px page header (oplus-connect `PageLayout::bar`) carrying the bold page title,
    /// drag area, contextual page action pills, and native window controls.
    fn render_main_header(&self, pal: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let header_tools: gpui_kit::AnyElement = match self.page {
            NavPage::Home => {
                let cur = self.device_view;
                let seg = |id: &'static str, label: &'static str, mode: DeviceViewMode, cx: &mut Context<Self>| {
                    let selected = cur == mode;
                    div()
                        .id(id)
                        .h(px(26.0))
                        .px(px(11.0))
                        .rounded_full()
                        .bg(if selected {
                            pal.segmented_active_bg
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .when(selected && !pal.is_dark, |el| {
                            el.shadow(vec![gpui_kit::BoxShadow {
                                color: pal.shadow_sm,
                                blur_radius: px(3.0),
                                spread_radius: px(0.0),
                                offset: point(px(0.0), px(1.0)),
                                inset: false,
                            }])
                        })
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_size(px(12.0))
                        .when(selected, |el| el.font_semibold())
                        .text_color(if selected {
                            pal.text_primary
                        } else {
                            pal.text_secondary
                        })
                        .when(!selected, |el| el.hover(move |s| s.text_color(pal.text_primary)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_device_view(mode, cx);
                        }))
                        .child(label)
                };

                h_flex()
                    .h(px(32.0))
                    .p(px(3.0))
                    .rounded_full()
                    .bg(pal.list_control)
                    .items_center()
                    .gap(px(2.0))
                    .child(seg("hdr-view-hub", "中心", DeviceViewMode::Hub, cx))
                    .child(seg("hdr-view-list", "列表", DeviceViewMode::List, cx))
                    .child(seg("hdr-view-radar", "雷达", DeviceViewMode::Radar, cx))
                    .into_any_element()
            }
            NavPage::TransferHub => {
                let recv_dir = self.config.receive_dir.clone();
                h_flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(header_icon_btn(
                        "hdr-ft-clip-img",
                        AppIcon::ImageUp,
                        pal,
                        cx.listener(|this, _, window, cx| {
                            this.open_clipboard_image_review(window, cx);
                        }),
                    ))
                    .child(header_pill_btn(
                        "hdr-ft-send-files",
                        AppIcon::FileUp,
                        "发文件",
                        pal,
                        cx.listener(|this, _, window, cx| {
                            this.pick_files_async(window, cx, None);
                        }),
                    ))
                    .child(header_pill_btn(
                        "hdr-ft-send-folder",
                        AppIcon::FolderUp,
                        "发文件夹",
                        pal,
                        cx.listener(|this, _, window, cx| {
                            this.pick_folders_async(window, cx, None);
                        }),
                    ))
                    .child(header_pill_btn(
                        "hdr-ft-open-dir",
                        AppIcon::FolderOpen,
                        "接收目录",
                        pal,
                        move |_, _, cx| {
                            let _ = std::fs::create_dir_all(&recv_dir);
                            cx.open_with_system(&recv_dir);
                        },
                    ))
                    .into_any_element()
            }
            NavPage::Plugins => {
                let refreshing = self.plugins.refreshing;
                h_flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(header_pill_btn(
                        "hdr-plug-import",
                        AppIcon::FolderOpen,
                        "导入本地包",
                        pal,
                        cx.listener(|this, _, window, cx| {
                            this.pick_plugin_zip_async(
                                hyperdrop_plugin_ipc::MIRROR_PLUGIN_ID.to_string(),
                                window,
                                cx,
                            );
                        }),
                    ))
                    .child(header_pill_btn(
                        "hdr-plug-refresh",
                        AppIcon::RefreshCw,
                        if refreshing { "刷新中…" } else { "刷新目录" },
                        pal,
                        cx.listener(|this, _, _, cx| {
                            this.refresh_plugins(cx);
                        }),
                    ))
                    .into_any_element()
            }
            NavPage::History => {
                let recv_dir = self.config.receive_dir.clone();
                let has_history = !self.history.is_empty();
                h_flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(header_pill_btn(
                        "hdr-hist-open-dir",
                        AppIcon::FolderOpen,
                        "接收目录",
                        pal,
                        move |_, _, cx| {
                            let _ = std::fs::create_dir_all(&recv_dir);
                            cx.open_with_system(&recv_dir);
                        },
                    ))
                    .when(has_history, |el| {
                        el.child(header_pill_btn(
                            "hdr-hist-clear",
                            AppIcon::Trash,
                            "清空",
                            pal,
                            cx.listener(|this, _, _, cx| {
                                this.clear_history(cx);
                            }),
                        ))
                    })
                    .into_any_element()
            }
            _ => {
                // Consolidated Settings segmented navigation bar
                let cur = self.page;
                let has_update = self.has_pending_update();
                let staged = self.update.staged_ready;
                let tab_btn = |id: &'static str, label: &'static str, target: NavPage, dot: Option<gpui_kit::Hsla>, cx: &mut Context<Self>| {
                    let selected = cur == target;
                    h_flex()
                        .id(id)
                        .h(px(26.0))
                        .px(px(10.0))
                        .rounded_full()
                        .gap(px(5.0))
                        .bg(if selected {
                            pal.segmented_active_bg
                        } else {
                            gpui_kit::transparent_black()
                        })
                        .when(selected && !pal.is_dark, |el| {
                            el.shadow(vec![gpui_kit::BoxShadow {
                                color: pal.shadow_sm,
                                blur_radius: px(3.0),
                                spread_radius: px(0.0),
                                offset: point(px(0.0), px(1.0)),
                                inset: false,
                            }])
                        })
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_size(px(12.0))
                        .when(selected, |el| el.font_semibold())
                        .text_color(if selected {
                            pal.text_primary
                        } else {
                            pal.text_secondary
                        })
                        .when(!selected, |el| el.hover(move |s| s.text_color(pal.text_primary)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.navigate_to(target, window, cx);
                        }))
                        .child(label)
                        .when_some(dot, |el, color| {
                            el.child(div().size(px(6.0)).rounded_full().bg(color))
                        })
                };

                h_flex()
                    .h(px(32.0))
                    .p(px(3.0))
                    .rounded_full()
                    .bg(pal.list_control)
                    .items_center()
                    .gap(px(2.0))
                    .child(tab_btn("set-tab-general", "常规", NavPage::General, None, cx))
                    .child(tab_btn("set-tab-transfer", "传输", NavPage::Transfer, None, cx))
                    .child(tab_btn(
                        "set-tab-account",
                        "账号",
                        NavPage::Account,
                        self.account.is_none().then_some(pal.amber),
                        cx,
                    ))
                    .child(tab_btn("set-tab-diag", "诊断", NavPage::Diagnostics, None, cx))
                    .child(tab_btn(
                        "set-tab-about",
                        "关于",
                        NavPage::About,
                        has_update.then_some(if staged { pal.green } else { pal.accent }),
                        cx,
                    ))
                    .into_any_element()
            }
        };

        h_flex()
            .w_full()
            .h(px(theme::PAGE_HEADER_HEIGHT_PX))
            .flex_shrink_0()
            .pl(px(24.0))
            .pr(px(12.0))
            .items_center()
            .gap(px(10.0))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(theme::FONT_PAGE_TITLE))
                    .font_semibold()
                    .text_color(pal.text_primary)
                    .child(self.page.header_title()),
            )
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag),
            )
            .child(header_tools)
            .child(
                div()
                    .h(px(16.0))
                    .w(px(1.0))
                    .mx(px(2.0))
                    .bg(pal.divider),
            )
            .child(self.render_window_controls(pal, cx))
    }

    /// Bottom-right floating circular refresh FAB modeled on oplus-connect-gui's DeviceDetailView.
    fn render_scan_fab(&self, pal: Palette, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("devices-scan-fab")
            .absolute()
            .right(px(22.0))
            .bottom(px(20.0))
            .size(px(40.0))
            .rounded_full()
            .bg(pal.elevated_bg)
            .border_1()
            .border_color(pal.border)
            .shadow(pal.floating_shadows())
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(move |s| s.bg(pal.card_hover).border_color(pal.accent_border))
            .on_click(cx.listener(|this, _, _, cx| {
                this.send_cmd(DaemonCommand::RefreshDevices);
                this.inline_notice = Some("已触发局域网设备重新扫描".into());
                cx.notify();
            }))
            .child(
                theme::icon(AppIcon::RefreshCw)
                    .size(px(16.5))
                    .text_color(pal.text_secondary),
            )
    }
}

fn header_pill_btn(
    id: &'static str,
    icon_name: AppIcon,
    label: &'static str,
    pal: Palette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    h_flex()
        .id(id)
        .h(px(30.0))
        .px(px(11.0))
        .rounded_full()
        .bg(pal.subtle_btn_bg)
        .items_center()
        .gap(px(5.0))
        .cursor_pointer()
        .whitespace_nowrap()
        .text_size(px(12.0))
        .font_medium()
        .text_color(pal.text_primary)
        .hover(move |s| s.bg(pal.subtle_btn_hover))
        .on_click(on_click)
        .child(
            theme::icon(icon_name)
                .size(px(13.5))
                .text_color(pal.text_secondary),
        )
        .child(label)
}

fn header_icon_btn(
    id: &'static str,
    icon_name: AppIcon,
    pal: Palette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .size(px(30.0))
        .rounded_full()
        .bg(pal.subtle_btn_bg)
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(pal.subtle_btn_hover))
        .on_click(on_click)
        .child(
            theme::icon(icon_name)
                .size(px(14.5))
                .text_color(pal.text_secondary),
        )
}

impl Render for HyperDropApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = self.palette(window);

        if self.is_send_window {
            return v_flex()
                .id("hyperdrop-send-root")
                .relative()
                .size_full()
                .overflow_hidden()
                .bg(pal.list_canvas)
                .text_color(pal.text_primary)
                .font_family(theme::preferred_ui_font())
                .on_drop::<ExternalPaths>(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                    this.handle_general_file_drop(paths.paths(), window, cx);
                }))
                .on_key_down(cx.listener(Self::handle_app_key_down))
                .child(self.render_send_chrome_bar(pal, cx))
                .child(send::render_send_window_body(self, pal, cx))
                .into_any_element();
        }

        let show_ambient_glow = self.page == NavPage::Home
            && self.device_view == DeviceViewMode::Hub
            && !self.devices.is_empty();
        let right_bg = if self.page == NavPage::Home && self.device_view == DeviceViewMode::Hub {
            pal.canvas_bg
        } else {
            pal.list_canvas
        };

        let content: gpui_kit::AnyElement = match self.page {
            NavPage::Home => home::render_devices_hub_page(self, pal, cx).into_any_element(),
            NavPage::TransferHub => home::render_file_transfer_page(self, pal, cx).into_any_element(),
            NavPage::Plugins => plugins::render_plugins_page(self, pal, cx).into_any_element(),
            _ => settings::render_settings_page(self, pal, cx),
        };

        h_flex()
            .id("hyperdrop-root")
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(pal.canvas_bg)
            .text_color(pal.text_primary)
            .font_family(theme::preferred_ui_font())
            .on_drop::<ExternalPaths>(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.handle_general_file_drop(paths.paths(), window, cx);
            }))
            .on_key_down(cx.listener(Self::handle_app_key_down))
            .child(self.render_sidebar(pal, cx))
            .child(
                v_flex()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .bg(right_bg)
                    .when(show_ambient_glow, |pane| {
                        pane.child(
                            img(theme::AMBIENT_GLOW_ASSET_PATH)
                                .absolute()
                                .inset_0()
                                .size_full()
                                .object_fit(ObjectFit::Fill)
                                .when(pal.is_dark, |sky| sky.opacity(0.42)),
                        )
                    })
                    .child(self.render_main_header(pal, cx))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .w_full()
                            .overflow_y_scrollbar()
                            .child(content),
                    )
                    .when(self.page == NavPage::Home, |pane| {
                        pane.child(self.render_scan_fab(pal, cx))
                    }),
            )
            .when_some(
                recipient_modal::render_recipient_modal(self, pal, cx),
                |root, modal| root.child(modal),
            )
            .into_any_element()
    }
}

pub fn run_gui(
    config: AppConfig,
    kind: WindowKind,
    preview_step: Option<u8>,
    instance_guard: Option<InstanceGuard>,
) -> Result<()> {
    let _hold_guard = instance_guard;
    let is_send = matches!(kind, WindowKind::Send { .. });
    let (win_w, win_h, title, saved_pos) = match &kind {
        WindowKind::Main(_) => (
            MAIN_DEFAULT_W,
            MAIN_DEFAULT_H,
            MAIN_WINDOW_TITLE,
            config.settings_window_pos,
        ),
        WindowKind::Send { mode, .. } => {
            let h = match mode {
                SendUiMode::ContextMenu => SEND_H_CONTEXT,
                SendUiMode::InApp => SEND_H_INAPP,
            };
            (SEND_W, h, SEND_WINDOW_TITLE, config.send_window_pos)
        }
    };

    gpui_kit::application()
        .with_assets(AppAssets)
        .run(move |cx: &mut App| {
            gpui_kit::init(cx);
            theme::apply_theme(
                config.theme_mode,
                config.accent_color,
                config.card_radius,
                None,
                cx,
            );

            let win_size = size(px(win_w), px(win_h));
            let clamped = saved_pos
                .filter(|_| preview_step.is_none())
                .and_then(|pos| win32_window::clamp_pos_to_virtual_screen(pos, win_w, win_h));
            let window_bounds = match clamped {
                Some([x, y]) => WindowBounds::Windowed(Bounds::new(point(px(x), px(y)), win_size)),
                None => WindowBounds::centered(None, win_size, cx),
            };

            let min_size = if is_send {
                size(px(410.0), px(480.0))
            } else {
                size(px(680.0), px(500.0))
            };

            let options = WindowOptions {
                window_bounds: Some(window_bounds),
                titlebar: Some(TitlebarOptions {
                    title: Some(SharedString::from(title)),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(14.0), px(14.0))),
                }),
                window_min_size: Some(min_size),
                is_resizable: true,
                is_minimizable: true,
                focus: true,
                show: true,
                ..Default::default()
            };

            let cfg_clone = config.clone();
            let kind_clone = kind.clone();
            gpui_kit::open_window(options, cx, move |window, cx| {
                let view = cx.new(|cx| {
                    HyperDropApp::new(cfg_clone, kind_clone, preview_step, window, cx)
                });
                win32_window::apply_app_icon_to_current_process_windows(&[
                    MAIN_WINDOW_TITLE,
                    SEND_WINDOW_TITLE,
                ]);
                let weak = view.downgrade();
                window.on_window_should_close(cx, move |window, cx| {
                    if let Some(ent) = weak.upgrade() {
                        ent.update(cx, |app, _| {
                            app.persist_window_pos(window);
                            if let Some(d) = &app.daemon
                                && !d.is_remote_ipc
                            {
                                let _ = d.tx.try_send(DaemonCommand::Shutdown);
                            }
                        });
                    }
                    // Closing a GUI window exits only the GUI process; the lightweight
                    // `--daemon` background host stays alive in the system tray / menu bar.
                    cx.quit();
                    true
                });
                view
            })
            .detach_and_log_err(cx);
        });

    drop(_hold_guard);
    Ok(())
}

fn build_dir_presets() -> Vec<(&'static str, PathBuf)> {
    let mut presets = vec![("默认 HyperDrop", hyperdrop_core::paths::default_receive_dir())];
    if let Some(ud) = directories::UserDirs::new() {
        if let Some(dl) = ud.download_dir() {
            presets.push(("下载目录", dl.to_path_buf()));
        }
        if let Some(desk) = ud.desktop_dir() {
            presets.push(("桌面", desk.to_path_buf()));
        }
    }
    presets
}

fn build_preview_fixture() -> (
    Option<AccountRecord>,
    String,
    String,
    Vec<DeviceEndpoint>,
    Vec<(std::net::Ipv4Addr, u16)>,
    Vec<TransferRecord>,
    Option<Arc<Image>>,
) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let demo_acc = AccountRecord {
        id: "demo-pc".into(),
        user_id: "1234567890".into(),
        profile: hyperdrop_core::DeviceProfile::Pc,
        region: hyperdrop_core::ServiceRegion::Cn,
        label: "小米用户".into(),
        avatar_path: None,
    };
    let demo_dev = vec![
        DeviceEndpoint {
            local_ip: std::net::Ipv4Addr::new(192, 168, 1, 10),
            ip: std::net::Ipv4Addr::new(192, 168, 1, 24),
            port: 51888,
            name: "Xiaomi 17 Pro".into(),
            device_type: 1,
            instance: "demo1".into(),
        },
        DeviceEndpoint {
            local_ip: std::net::Ipv4Addr::new(192, 168, 1, 10),
            ip: std::net::Ipv4Addr::new(192, 168, 1, 25),
            port: 51888,
            name: "Xiaomi Pad 7 Pro".into(),
            device_type: 2,
            instance: "demo2".into(),
        },
    ];
    let peers = vec![
        (std::net::Ipv4Addr::new(192, 168, 1, 24), 51888),
        (std::net::Ipv4Addr::new(192, 168, 1, 25), 51888),
    ];
    let sample_dir = Path::new("/tmp");
    let demo_history = vec![
        TransferRecord {
            id: "demo-h1".into(),
            timestamp_secs: now.saturating_sub(180),
            peer_name: "Xiaomi 17 Pro".into(),
            file_name: "IMG_20261221_1420.HEIC".into(),
            path: sample_dir.join("IMG_20261221_1420.HEIC"),
            file_count: 3,
            bytes: 14_820_000,
            is_sent: false,
            failed: false,
            error: String::new(),
        },
        TransferRecord {
            id: "demo-h2".into(),
            timestamp_secs: now.saturating_sub(1400),
            peer_name: "Xiaomi Pad 7 Pro".into(),
            file_name: "产品设计评审.pdf".into(),
            path: sample_dir.join("产品设计评审.pdf"),
            file_count: 1,
            bytes: 5_240_000,
            is_sent: true,
            failed: false,
            error: String::new(),
        },
    ];
    let demo_qr =
        theme::build_demo_qr_png().map(|bytes| Arc::new(Image::from_bytes(ImageFormat::Png, bytes)));
    (
        Some(demo_acc),
        "扫码登录已就绪".into(),
        "已就绪 · 在线 2 台设备".into(),
        demo_dev,
        peers,
        demo_history,
        demo_qr,
    )
}

/// Remove stale selection and error diagnostics when devices leave the LAN discovery list.
pub(crate) fn prune_device_ui_state(
    devices: &[DeviceEndpoint],
    selected_peer: &mut Option<(std::net::Ipv4Addr, u16)>,
    peer_errors: &mut std::collections::BTreeMap<(std::net::Ipv4Addr, u16), DeviceIssue>,
    inspecting_peer_error: &mut Option<(std::net::Ipv4Addr, u16)>,
) {
    let present = |k: &(std::net::Ipv4Addr, u16)| devices.iter().any(|d| (d.ip, d.port) == *k);
    if let Some(sel) = *selected_peer
        && !present(&sel)
    {
        *selected_peer = None;
    }
    peer_errors.retain(|k, _| present(k));
    if let Some(insp) = *inspecting_peer_error
        && !peer_errors.contains_key(&insp)
    {
        *inspecting_peer_error = None;
    }
}

#[cfg(test)]
mod device_state_tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn sample_dev(ip: Ipv4Addr, port: u16, name: &str) -> DeviceEndpoint {
        DeviceEndpoint {
            local_ip: Ipv4Addr::new(192, 168, 1, 10),
            ip,
            port,
            name: name.into(),
            device_type: 1,
            instance: name.into(),
        }
    }

    #[test]
    fn prune_device_ui_state_retains_live_and_clears_departed_peers() {
        let k1 = (Ipv4Addr::new(192, 168, 1, 24), 51888);
        let k2 = (Ipv4Addr::new(192, 168, 1, 25), 51888);
        let mut selected = Some(k2);
        let mut errors = std::collections::BTreeMap::new();
        errors.insert(
            k1,
            DeviceIssue {
                title: "发送失败".into(),
                detail: "对端拒绝接收".into(),
            },
        );
        errors.insert(
            k2,
            DeviceIssue {
                title: "连接失败".into(),
                detail: "握手超时".into(),
            },
        );
        let mut inspecting = Some(k2);

        let remaining = vec![sample_dev(k1.0, k1.1, "Xiaomi 17 Pro")];
        prune_device_ui_state(&remaining, &mut selected, &mut errors, &mut inspecting);

        assert_eq!(selected, None);
        assert_eq!(inspecting, None);
        assert_eq!(errors.len(), 1);
        assert!(errors.contains_key(&k1));
    }
}
