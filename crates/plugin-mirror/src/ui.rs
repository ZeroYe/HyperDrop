//! GPUI Fluent window for `hyperdrop-mirror` (妙享桌面独立插件).
//! Renders live OpenH264-decoded BGRA frames at zero VRAM leak (`window.drop_image`),
//! maps pointer & keyboard inputs to phone canvas coordinates, and provides phone controls.
use crate::{
    audio::{DEFAULT_MIRROR_VOLUME_BP, resolved_config_volume},
    decoder::{DecodedFrame, build_preview_phone_frame},
    ipc_client::{MirrorAction, MirrorRuntimeHandle, UiEvent, WakeSignal, spawn_mirror_runtime},
};
use anyhow::Result;
use gpui_kit::{
    App, AppContext as _, AssetSource, Bounds, Context, FocusHandle, Focusable, Hsla,
    InteractiveElement as _, IntoElement, KeyDownEvent, KeyUpEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ObjectFit, ParentElement as _, Pixels, Render, RenderImage,
    Result as GpuiResult, ScrollDelta, ScrollEvent, SharedString, StatefulInteractiveElement as _,
    Styled as _, StyledImage as _, Task, TaskExt as _, TitlebarOptions, Window, WindowBounds,
    WindowControlArea, WindowOptions,
    assets::{Assets as BaseAssets, IconName as LucideIcon, icon_assets},
    component::{Icon, StyledExt as _, h_flex, v_flex},
    div, img, point, prelude::FluentBuilder as _, px, rgb, rgba, size,
};
use hyperdrop_plugin_ipc::{MirrorScreenInfo, PluginDeviceInfo, PluginPhoneApp};
use std::{borrow::Cow, net::Ipv4Addr, sync::Arc};

const NAV_BACK_PATH: &str = "mirror-nav/back.svg";
const NAV_HOME_PATH: &str = "mirror-nav/home.svg";
const NAV_RECENT_PATH: &str = "mirror-nav/recent.svg";

const NAV_BACK_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="16 16 16 16"><path fill="currentColor" fill-rule="evenodd" d="M28.798,31.403C29.131,30.962 29.044,30.335 28.603,30.002L21.715,24.798C21.185,24.398 21.185,23.602 21.715,23.202L28.603,17.998C29.044,17.665 29.131,17.038 28.798,16.597C28.465,16.156 27.838,16.069 27.397,16.402L20.509,21.606C18.92,22.806 18.92,25.193 20.509,26.393L27.397,31.598C27.838,31.931 28.465,31.843 28.798,31.403Z"/></svg>"#;
const NAV_HOME_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="16 16 16 16"><path fill="currentColor" fill-rule="evenodd" d="M17.117,17.228C16,18.389 16,20.226 16,23.9C16,27.574 16,29.411 17.117,30.572C17.153,30.61 17.19,30.647 17.228,30.683C18.389,31.8 20.226,31.8 23.9,31.8C27.574,31.8 29.411,31.8 30.572,30.683C30.61,30.647 30.647,30.61 30.683,30.572C31.8,29.411 31.8,27.574 31.8,23.9C31.8,20.226 31.8,18.389 30.683,17.228C30.647,17.19 30.61,17.153 30.572,17.117C29.411,16 27.574,16 23.9,16C20.226,16 18.389,16 17.228,17.117C17.19,17.153 17.153,17.19 17.117,17.228ZM18.586,18.586C18,19.172 18,20.114 18,22V25.8C18,27.686 18,28.628 18.586,29.214C19.172,29.8 20.114,29.8 22,29.8H25.8C27.686,29.8 28.628,29.8 29.214,29.214C29.8,28.628 29.8,27.686 29.8,25.8V22C29.8,20.114 29.8,19.172 29.214,18.586C28.628,18 27.686,18 25.8,18H22C20.114,18 19.172,18 18.586,18.586Z"/></svg>"#;
const NAV_RECENT_SVG: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="16 16 16 16"><path fill="currentColor" fill-rule="evenodd" d="M16.5,18C16.5,17.448 16.948,17 17.5,17H30.5C31.052,17 31.5,17.448 31.5,18C31.5,18.552 31.052,19 30.5,19H17.5C16.948,19 16.5,18.552 16.5,18ZM16.5,24C16.5,23.448 16.948,23 17.5,23H30.5C31.052,23 31.5,23.448 31.5,24C31.5,24.552 31.052,25 30.5,25H17.5C16.948,25 16.5,24.552 16.5,24ZM17.5,29C16.948,29 16.5,29.448 16.5,30C16.5,30.552 16.948,31 17.5,31H30.5C31.052,31 31.5,30.552 31.5,30C31.5,29.448 31.052,29 30.5,29H17.5Z"/></svg>"#;

icon_assets!(
    MirrorIcons,
    [
        LayoutGrid,
        Minus,
        Plus,
        RefreshCw,
        Volume2,
        VolumeX,
        WindowClose,
        WindowMinimize,
        X,
    ]
);

#[derive(Clone, Copy, Debug, Default)]
struct MirrorAssets;

impl AssetSource for MirrorAssets {
    fn load(&self, path: &str) -> GpuiResult<Option<Cow<'static, [u8]>>> {
        match path {
            NAV_BACK_PATH => return Ok(Some(Cow::Borrowed(NAV_BACK_SVG))),
            NAV_HOME_PATH => return Ok(Some(Cow::Borrowed(NAV_HOME_SVG))),
            NAV_RECENT_PATH => return Ok(Some(Cow::Borrowed(NAV_RECENT_SVG))),
            _ => {}
        }
        if let Some(bytes) = MirrorIcons.load(path)? {
            return Ok(Some(bytes));
        }
        BaseAssets.load(path)
    }

    fn list(&self, path: &str) -> GpuiResult<Vec<SharedString>> {
        let mut items = BaseAssets.list(path)?;
        if path.is_empty() || path == "mirror-nav" {
            items.push(SharedString::from(NAV_BACK_PATH));
            items.push(SharedString::from(NAV_HOME_PATH));
            items.push(SharedString::from(NAV_RECENT_PATH));
        }
        for extra in MirrorIcons.list(path)? {
            if !items.contains(&extra) {
                items.push(extra);
            }
        }
        Ok(items)
    }
}

fn mirror_icon(name: LucideIcon) -> Icon {
    Icon::empty().path(name.path())
}

const MIRROR_WIN_W: f32 = 430.0;
const MIRROR_WIN_H: f32 = 860.0;
const CHROME_HEIGHT_PX: f32 = 78.0; // 38px top strip + 40px bottom Android nav bar
const MIN_WINDOW_SIDE_PX: f32 = 340.0;
const ANDROID_KEY_HOME: u32 = 3;
const ANDROID_KEY_BACK: u32 = 4;
const ANDROID_KEY_VOLUME_UP: u32 = 24;
const ANDROID_KEY_VOLUME_DOWN: u32 = 25;
const ANDROID_KEY_ENTER: u32 = 66;
const ANDROID_KEY_DEL: u32 = 67;
const ANDROID_KEY_DPAD_UP: u32 = 19;
const ANDROID_KEY_DPAD_DOWN: u32 = 20;
const ANDROID_KEY_DPAD_LEFT: u32 = 21;
const ANDROID_KEY_DPAD_RIGHT: u32 = 22;
const ANDROID_KEY_ESCAPE: u32 = 111;
const ANDROID_KEY_APP_SWITCH: u32 = 187;

pub struct LaunchConfig {
    pub ipc_port: Option<u16>,
    pub peer_ip: Option<Ipv4Addr>,
    pub peer_port: Option<u16>,
    pub peer_name: Option<String>,
    pub package: Option<String>,
    pub preview: bool,
}

#[derive(Clone, Copy)]
struct MirrorPalette {
    shell_bg: Hsla,
    canvas_bg: Hsla,
    bar_bg: Hsla,
    card_bg: Hsla,
    card_hover: Hsla,
    subtle_btn: Hsla,
    subtle_btn_hover: Hsla,
    border: Hsla,
    bezel_border: Hsla,
    text_primary: Hsla,
    text_secondary: Hsla,
    text_muted: Hsla,
    accent: Hsla,
    accent_soft: Hsla,
    red: Hsla,
    red_soft: Hsla,
    green: Hsla,
}

impl MirrorPalette {
    /// Sleek matte dark phone bezel shell inspired by oplus-connect-gui's `cast_window.rs`,
    /// framing mobile screens cleanly without harsh bright bars around dark video/games.
    fn build(_is_dark: bool, accent_rgb: u32) -> Self {
        let accent: Hsla = rgb(accent_rgb).into();
        Self {
            shell_bg: rgb(0x1D1E23).into(),
            canvas_bg: rgb(0x0B0C10).into(),
            bar_bg: rgb(0x1D1E23).into(),
            card_bg: rgb(0x25272E).into(),
            card_hover: rgb(0x2F323B).into(),
            subtle_btn: rgba(0xFFFFFF12).into(),
            subtle_btn_hover: rgba(0xFFFFFF22).into(),
            border: rgba(0xFFFFFF14).into(),
            bezel_border: rgba(0xFFFFFF20).into(),
            text_primary: rgb(0xF5F6F8).into(),
            text_secondary: rgb(0xB4B6C0).into(),
            text_muted: rgb(0x7D808D).into(),
            accent,
            accent_soft: accent.opacity(0.22),
            red: rgb(0xF87171).into(),
            red_soft: rgba(0xEF44442C).into(),
            green: rgb(0x34D399).into(),
        }
    }
}

const TOOLBAR_BUTTON_COUNT: usize = 8;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct MirrorFocusState {
    toolbar_focused: bool,
    toolbar_index: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MirrorKeyDirective {
    ForwardToPhone,
    FocusToolbar,
    FocusVideo,
    ActivateToolbar(usize),
    ConsumeOnly,
}

/// Keyboard focus router separating phone passthrough from local toolbar navigation
/// (modeled on oplus-connect-gui's `cast_window.rs` F6/Esc focus isolation).
fn resolve_mirror_key(
    state: &mut MirrorFocusState,
    key: &str,
    shift: bool,
    is_held: bool,
) -> MirrorKeyDirective {
    if key == "f6" {
        if is_held {
            return MirrorKeyDirective::ConsumeOnly;
        }
        if state.toolbar_focused {
            state.toolbar_focused = false;
            return MirrorKeyDirective::FocusVideo;
        }
        state.toolbar_focused = true;
        return MirrorKeyDirective::FocusToolbar;
    }

    if state.toolbar_focused {
        return match key {
            "escape" => {
                state.toolbar_focused = false;
                MirrorKeyDirective::FocusVideo
            }
            "tab" if shift => {
                state.toolbar_index =
                    (state.toolbar_index + TOOLBAR_BUTTON_COUNT - 1) % TOOLBAR_BUTTON_COUNT;
                MirrorKeyDirective::ConsumeOnly
            }
            "tab" | "right" => {
                state.toolbar_index = (state.toolbar_index + 1) % TOOLBAR_BUTTON_COUNT;
                MirrorKeyDirective::ConsumeOnly
            }
            "left" => {
                state.toolbar_index =
                    (state.toolbar_index + TOOLBAR_BUTTON_COUNT - 1) % TOOLBAR_BUTTON_COUNT;
                MirrorKeyDirective::ConsumeOnly
            }
            "enter" | "space" => MirrorKeyDirective::ActivateToolbar(state.toolbar_index),
            _ => MirrorKeyDirective::ConsumeOnly,
        };
    }

    MirrorKeyDirective::ForwardToPhone
}

struct MirrorApp {
    focus_handle: FocusHandle,
    toolbar_focus_handle: FocusHandle,
    focus_state: MirrorFocusState,
    preview_mode: bool,
    is_dark: bool,
    accent_rgb: u32,
    runtime: Option<MirrorRuntimeHandle>,
    devices: Vec<PluginDeviceInfo>,
    active_peer: Option<(Ipv4Addr, u16, String)>,
    screen_config: Option<MirrorScreenInfo>,
    status_text: String,
    error_text: Option<String>,
    current_frame: Option<Arc<RenderImage>>,
    frame_size: (u32, u32),
    fps: u32,
    volume_bp: u32,
    audio_muted: bool,
    mouse_down: bool,
    last_mouse_move: Option<std::time::Instant>,
    show_apps_drawer: bool,
    recent_apps: Vec<PluginPhoneApp>,
    stage_bounds: Arc<std::sync::Mutex<Bounds<Pixels>>>,
    _pump_task: Option<Task<()>>,
}

impl Focusable for MirrorApp {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl MirrorApp {
    fn new(cfg: LaunchConfig, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let toolbar_focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        let stage_bounds = Arc::new(std::sync::Mutex::new(Bounds::default()));

        if cfg.preview {
            let preview_img = build_preview_phone_frame(540, 1200);
            return Self {
                focus_handle,
                toolbar_focus_handle,
                focus_state: MirrorFocusState::default(),
                preview_mode: true,
                is_dark: false,
                accent_rgb: 0x0F766E,
                runtime: None,
                devices: vec![
                    PluginDeviceInfo {
                        ip: Ipv4Addr::new(192, 168, 1, 24),
                        port: 51888,
                        name: "Xiaomi 17 Pro".into(),
                        device_type: 1,
                        connected: true,
                    },
                    PluginDeviceInfo {
                        ip: Ipv4Addr::new(192, 168, 1, 25),
                        port: 51888,
                        name: "Xiaomi Pad 7 Pro".into(),
                        device_type: 2,
                        connected: true,
                    },
                ],
                active_peer: Some((
                    Ipv4Addr::new(192, 168, 1, 24),
                    51888,
                    "Xiaomi 17 Pro".into(),
                )),
                screen_config: Some(MirrorScreenInfo {
                    screen_id: 0,
                    session_id: 1,
                    width: 1080,
                    height: 2400,
                    real_width: 1080,
                    real_height: 2400,
                    landscape: false,
                    app_name: "主屏幕".into(),
                    supports_volume: true,
                    volume_value: 6000,
                }),
                status_text: "实时投屏中（预览）".into(),
                error_text: None,
                current_frame: Some(preview_img),
                frame_size: (1080, 2400),
                fps: 60,
                volume_bp: DEFAULT_MIRROR_VOLUME_BP,
                audio_muted: false,
                mouse_down: false,
                last_mouse_move: None,
                show_apps_drawer: false,
                recent_apps: vec![
                    PluginPhoneApp {
                        package: "com.tencent.mm".into(),
                        name: "微信".into(),
                    },
                    PluginPhoneApp {
                        package: "tv.danmaku.bili".into(),
                        name: "哔哩哔哩".into(),
                    },
                ],
                stage_bounds,
                _pump_task: None,
            };
        }

        let wake = WakeSignal::new();
        let initial_peer = match (cfg.peer_ip, cfg.peer_port) {
            (Some(ip), Some(port)) => Some((ip, port, cfg.package.clone())),
            _ => None,
        };
        let active_peer = match (cfg.peer_ip, cfg.peer_port) {
            (Some(ip), Some(port)) => Some((
                ip,
                port,
                cfg.peer_name.unwrap_or_else(|| ip.to_string()),
            )),
            _ => None,
        };
        let status_text = if let Some((_, _, ref name)) = active_peer {
            format!("正在连接 {name} 妙享桌面…")
        } else {
            "正在连接 HyperDrop 后台服务…".into()
        };

        let runtime = cfg
            .ipc_port
            .map(|port| spawn_mirror_runtime(port, initial_peer, wake.clone()));
        let error_text = if cfg.ipc_port.is_none() {
            Some("请通过 HyperDrop 扩展插件或设备列表启动妙享桌面".into())
        } else {
            None
        };

        let pump_task = runtime.as_ref().map(|_| {
            let wake = wake.clone();
            cx.spawn_in(window, async move |this, cx| {
                loop {
                    wake.notified().await;
                    let alive = this.update_in(cx, |app, window, cx| {
                        app.drain_runtime(window, cx);
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            })
        });

        Self {
            focus_handle,
            toolbar_focus_handle,
            focus_state: MirrorFocusState::default(),
            preview_mode: false,
            is_dark: false,
            accent_rgb: 0x0F766E,
            runtime,
            devices: Vec::new(),
            active_peer,
            screen_config: None,
            status_text,
            error_text,
            current_frame: None,
            frame_size: (0, 0),
            fps: 0,
            volume_bp: DEFAULT_MIRROR_VOLUME_BP,
            audio_muted: false,
            mouse_down: false,
            last_mouse_move: None,
            show_apps_drawer: false,
            recent_apps: Vec::new(),
            stage_bounds,
            _pump_task: pump_task,
        }
    }

    fn drain_runtime(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut drained = Vec::new();
        let mut next_frame: Option<(DecodedFrame, u32)> = None;
        if let Some(ref rt) = self.runtime {
            while let Ok(ev) = rt.event_rx.try_recv() {
                drained.push(ev);
            }
            next_frame = rt.take_latest_frame();
        }

        let prev_dims = self.active_orientation_dims();
        let mut changed = false;
        for ev in drained {
            changed = true;
            match ev {
                UiEvent::Connected {
                    devices,
                    is_dark,
                    accent_rgb,
                } => {
                    self.devices = devices;
                    self.is_dark = is_dark;
                    self.accent_rgb = accent_rgb;
                    if self.active_peer.is_none() {
                        self.status_text = "请选择要投屏的小米设备".into();
                    }
                }
                UiEvent::DevicesUpdated(devices) => {
                    self.devices = devices;
                }
                UiEvent::MirrorReady { peer_name, config } => {
                    self.error_text = None;
                    if let Some(vol) =
                        resolved_config_volume(config.supports_volume, config.volume_value)
                    {
                        self.volume_bp = vol;
                    }
                    self.status_text = format!("正在接收 {peer_name} 画面…");
                    self.screen_config = Some(config);
                }
                UiEvent::MirrorConfigChanged { config } => {
                    if let Some(vol) =
                        resolved_config_volume(config.supports_volume, config.volume_value)
                    {
                        self.volume_bp = vol;
                    }
                    self.screen_config = Some(config);
                }
                UiEvent::MirrorClosed { reason } => {
                    self.screen_config = None;
                    self.frame_size = (0, 0);
                    self.status_text = format!("投屏已结束：{reason}");
                    if let Some(old) = self.current_frame.take() {
                        let _ = window.drop_image(old);
                    }
                }
                UiEvent::MirrorError(msg) => {
                    self.error_text = Some(msg);
                }
                UiEvent::RecentApps(apps) => {
                    self.recent_apps = apps;
                }
                UiEvent::HostShutdown => {
                    self.status_text = "HyperDrop 后台已退出".into();
                    window.remove_window();
                    cx.quit();
                    return;
                }
            }
        }

        if let Some((frame, fps)) = next_frame {
            if let Some(old) = self.current_frame.replace(frame.image) {
                let _ = window.drop_image(old);
            }
            self.frame_size = (frame.width, frame.height);
            self.fps = fps;
            self.error_text = None;
            if let Some((_, _, ref name)) = self.active_peer {
                self.status_text = format!("{name} · 实时投屏中");
            }
            changed = true;
        }

        let next_dims = self.active_orientation_dims();
        if let (Some(prev), Some(next)) = (prev_dims, next_dims)
            && did_orientation_flip(prev, next)
            && !window.is_maximized()
        {
            self.resize_for_orientation(next, window, cx);
        }

        if changed {
            cx.notify();
        }
    }

    fn active_orientation_dims(&self) -> Option<(u32, u32)> {
        if self.frame_size.0 > 0 && self.frame_size.1 > 0 {
            return Some(self.frame_size);
        }
        self.screen_config.as_ref().and_then(effective_screen_dims)
    }

    fn resize_for_orientation(
        &self,
        video_dims: (u32, u32),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let vp = window.viewport_size();
        let display_size = window
            .display(cx)
            .map(|d| {
                let b = d.bounds();
                (f32::from(b.size.width), f32::from(b.size.height))
            })
            .unwrap_or((1920.0, 1080.0));
        if let Some((rw, rh)) = compute_orientation_window_size(
            (f32::from(vp.width), f32::from(vp.height)),
            video_dims,
            display_size,
        ) {
            window.resize(size(px(rw), px(rh)));
        }
    }

    fn send_action(&self, action: MirrorAction) {
        if let Some(ref rt) = self.runtime {
            rt.send(action);
        }
    }

    fn start_mirror(&mut self, dev: &PluginDeviceInfo, package: Option<String>, cx: &mut Context<Self>) {
        self.active_peer = Some((dev.ip, dev.port, dev.name.clone()));
        self.error_text = None;
        self.show_apps_drawer = false;
        self.status_text = format!("正在连接 {} 妙享桌面…", dev.name);
        if !self.preview_mode {
            self.send_action(MirrorAction::StartMirror {
                peer_ip: dev.ip,
                peer_port: dev.port,
                package,
            });
        }
        cx.notify();
    }

    fn map_window_point_to_phone(&self, pos: gpui_kit::Point<Pixels>) -> Option<(i32, i32)> {
        let bounds = *self.stage_bounds.lock().unwrap_or_else(|e| e.into_inner());
        let (phone_w, phone_h) = self.phone_canvas_size();
        map_point_to_phone_canvas(
            f32::from(pos.x),
            f32::from(pos.y),
            f32::from(bounds.origin.x),
            f32::from(bounds.origin.y),
            f32::from(bounds.size.width),
            f32::from(bounds.size.height),
            phone_w,
            phone_h,
        )
    }

    fn phone_canvas_size(&self) -> (u32, u32) {
        if let Some(ref cfg) = self.screen_config
            && let Some((mut w, mut h)) = effective_screen_dims(cfg)
        {
            if self.frame_size.0 > 0
                && self.frame_size.1 > 0
                && (self.frame_size.0 > self.frame_size.1) != (w > h)
            {
                std::mem::swap(&mut w, &mut h);
            }
            return (w, h);
        }
        if self.frame_size.0 > 0 && self.frame_size.1 > 0 {
            self.frame_size
        } else {
            (1080, 2400)
        }
    }

    fn tap_android_key(&self, code: u32) {
        self.send_action(MirrorAction::Key {
            code,
            down: true,
            meta: 0,
        });
        self.send_action(MirrorAction::Key {
            code,
            down: false,
            meta: 0,
        });
    }

    fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        if self.audio_muted || self.volume_bp == 0 {
            self.audio_muted = false;
            if self.volume_bp == 0 {
                self.volume_bp = DEFAULT_MIRROR_VOLUME_BP;
                if let Some(ref rt) = self.runtime {
                    rt.set_audio_volume_bp(self.volume_bp);
                }
            }
        } else {
            self.audio_muted = true;
        }
        if let Some(ref rt) = self.runtime {
            rt.set_audio_muted(self.audio_muted);
        }
        cx.notify();
    }

    fn adjust_volume(&mut self, delta: i32, cx: &mut Context<Self>) {
        let next = (self.volume_bp as i32 + delta).clamp(0, 10_000) as u32;
        self.volume_bp = next;
        if delta > 0 && self.audio_muted {
            self.audio_muted = false;
            if let Some(ref rt) = self.runtime {
                rt.set_audio_muted(false);
            }
        }
        if let Some(ref rt) = self.runtime {
            rt.set_audio_volume_bp(next);
        }
        if self.screen_config.as_ref().is_some_and(|c| c.supports_volume) {
            self.send_action(MirrorAction::SetVolume(next));
        } else if delta > 0 {
            self.tap_android_key(ANDROID_KEY_VOLUME_UP);
        } else {
            self.tap_android_key(ANDROID_KEY_VOLUME_DOWN);
        }
        cx.notify();
    }

    fn focus_video(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_state.toolbar_focused = false;
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn focus_toolbar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mouse_down = false;
        self.focus_state.toolbar_focused = true;
        self.toolbar_focus_handle.focus(window, cx);
        cx.notify();
    }

    fn toggle_apps_drawer(&mut self, cx: &mut Context<Self>) {
        self.show_apps_drawer = !self.show_apps_drawer;
        if self.show_apps_drawer
            && !self.preview_mode
            && let Some((ip, port, _)) = self.active_peer
        {
            self.send_action(MirrorAction::ListRecentApps {
                peer_ip: ip,
                peer_port: port,
            });
        }
        cx.notify();
    }

    fn activate_toolbar_button(&mut self, idx: usize, cx: &mut Context<Self>) {
        match idx {
            0 => self.tap_android_key(ANDROID_KEY_BACK),
            1 => self.tap_android_key(ANDROID_KEY_HOME),
            2 => self.tap_android_key(ANDROID_KEY_APP_SWITCH),
            3 => self.toggle_mute(cx),
            4 => self.adjust_volume(-800, cx),
            5 => self.adjust_volume(800, cx),
            6 => self.toggle_apps_drawer(cx),
            7 => self.send_action(MirrorAction::RequestKeyframe),
            _ => {}
        }
    }

    fn handle_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        match resolve_mirror_key(
            &mut self.focus_state,
            key,
            ev.keystroke.modifiers.shift,
            ev.is_held,
        ) {
            MirrorKeyDirective::FocusToolbar => {
                self.focus_toolbar(window, cx);
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            MirrorKeyDirective::FocusVideo => {
                self.focus_video(window, cx);
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            MirrorKeyDirective::ActivateToolbar(idx) => {
                self.activate_toolbar_button(idx, cx);
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            MirrorKeyDirective::ConsumeOnly => {
                cx.notify();
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            MirrorKeyDirective::ForwardToPhone => {}
        }

        if self.screen_config.is_none() || self.preview_mode {
            return;
        }
        if let Some(code) = map_key_name_to_android(key) {
            self.send_action(MirrorAction::Key {
                code,
                down: true,
                meta: 0,
            });
            return;
        }
        if !ev.keystroke.modifiers.control
            && !ev.keystroke.modifiers.alt
            && !ev.keystroke.modifiers.platform
            && let Some(ref ch) = ev.keystroke.key_char
            && !ch.is_empty()
            && !ch.chars().all(char::is_control)
        {
            self.send_action(MirrorAction::CommitText(ch.clone()));
        }
    }

    fn handle_key_up(&mut self, ev: &KeyUpEvent, _window: &mut Window, _cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        if self.focus_state.toolbar_focused || key == "f6" {
            return;
        }
        if self.screen_config.is_none() || self.preview_mode {
            return;
        }
        if let Some(code) = map_key_name_to_android(key) {
            self.send_action(MirrorAction::Key {
                code,
                down: false,
                meta: 0,
            });
        }
    }
}

impl Render for MirrorApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (rw, rh) = self.phone_canvas_size();
        if let Some(ref rt) = self.runtime {
            let vp = window.viewport_size();
            let scale = window.scale_factor().max(1.0);
            let stage_h = (f32::from(vp.height) - 88.0).max(320.0);
            let stage_w = f32::from(vp.width).max(320.0);
            let aspect = (rw.max(1) as f32) / (rh.max(1) as f32);
            let drawn_max = if rh >= rw {
                stage_h.min(stage_w / aspect)
            } else {
                stage_w.min(stage_h * aspect)
            };
            let phys_max = (drawn_max * scale).round() as u32;
            rt.set_target_max_dim(phys_max);
        }
        let pal = MirrorPalette::build(self.is_dark, self.accent_rgb);
        let toolbar_focused = self.focus_state.toolbar_focused;
        let focused_btn = toolbar_focused.then_some(self.focus_state.toolbar_index);
        let peer_title = self
            .active_peer
            .as_ref()
            .map(|(_, _, n)| n.as_str())
            .unwrap_or("未连接设备");
        let live_badge = if self.current_frame.is_some() {
            if self.fps > 0 {
                format!("{rw}×{rh} · {} FPS", self.fps)
            } else {
                format!("{rw}×{rh}")
            }
        } else {
            "等待画面".into()
        };

        let muted = self.audio_muted || self.volume_bp == 0;
        let vol_pct = (self.volume_bp / 100).min(100);
        let audio_active = self.preview_mode
            || self.runtime.as_ref().is_some_and(|rt| rt.audio_active());
        let audio_err = self.runtime.as_ref().and_then(|rt| rt.audio_error());

        // Top minimalist control strip (38px): drag area + device/telemetry on left,
        // circular icon controls (audio, volume, apps, refresh, min, close) on right.
        let audio_pill = {
            let kbd_focused = focused_btn == Some(3);
            let is_alert = audio_err.is_some() || muted;
            let pill_bg = if kbd_focused {
                pal.accent_soft
            } else if is_alert {
                pal.red_soft
            } else {
                pal.subtle_btn
            };
            let icon_col = if kbd_focused {
                pal.accent
            } else if is_alert {
                pal.red
            } else {
                pal.text_primary
            };
            let label = if audio_err.is_some() {
                "异常".to_string()
            } else if muted {
                "静音".to_string()
            } else {
                format!("{vol_pct}%")
            };
            h_flex()
                .id("btn-mute")
                .h(px(26.0))
                .px(px(8.0))
                .rounded_full()
                .bg(pill_bg)
                .when(kbd_focused, |el| el.border_2().border_color(pal.accent))
                .items_center()
                .gap(px(4.5))
                .cursor_pointer()
                .hover(move |s| s.bg(pal.subtle_btn_hover))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle_mute(cx);
                }))
                .child(
                    mirror_icon(if is_alert {
                        LucideIcon::VolumeX
                    } else {
                        LucideIcon::Volume2
                    })
                    .size(px(13.0))
                    .text_color(icon_col),
                )
                .when(!is_alert && audio_active, |el| {
                    el.child(div().size(px(5.0)).rounded_full().bg(pal.green))
                })
                .child(
                    div()
                        .text_size(px(10.5))
                        .font_semibold()
                        .text_color(icon_col)
                        .child(label),
                )
        };

        let titlebar = h_flex()
            .flex_shrink_0()
            .w_full()
            .h(px(38.0))
            .px(px(10.0))
            .bg(pal.shell_bg)
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                h_flex()
                    .flex_1()
                    .h_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(7.0))
                    .window_control_area(WindowControlArea::Drag)
                    .child(
                        div()
                            .size(px(7.0))
                            .flex_shrink_0()
                            .rounded_full()
                            .bg(if self.current_frame.is_some() {
                                pal.green
                            } else {
                                pal.text_muted
                            }),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(12.5))
                            .font_semibold()
                            .text_color(pal.text_primary)
                            .child(peer_title.to_string()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(10.5))
                            .text_color(pal.text_muted)
                            .child(live_badge),
                    )
                    .when(toolbar_focused, |el| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .px(px(7.0))
                                .py(px(1.5))
                                .rounded_full()
                                .bg(pal.accent_soft)
                                .border_1()
                                .border_color(pal.accent)
                                .text_size(px(10.0))
                                .font_semibold()
                                .text_color(pal.accent)
                                .child("工具栏焦点 · Esc 返回"),
                        )
                    }),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(4.0))
                    .child(audio_pill)
                    .child(top_circle_icon_btn(
                        "btn-vol-down",
                        LucideIcon::Minus,
                        focused_btn == Some(4),
                        false,
                        pal,
                        cx.listener(|this, _, _, cx| {
                            this.adjust_volume(-800, cx);
                        }),
                    ))
                    .child(top_circle_icon_btn(
                        "btn-vol-up",
                        LucideIcon::Plus,
                        focused_btn == Some(5),
                        false,
                        pal,
                        cx.listener(|this, _, _, cx| {
                            this.adjust_volume(800, cx);
                        }),
                    ))
                    .child(top_circle_icon_btn(
                        "btn-apps",
                        LucideIcon::LayoutGrid,
                        focused_btn == Some(6),
                        self.show_apps_drawer,
                        pal,
                        cx.listener(|this, _, _, cx| {
                            this.toggle_apps_drawer(cx);
                        }),
                    ))
                    .child(top_circle_icon_btn(
                        "btn-idr",
                        LucideIcon::RefreshCw,
                        focused_btn == Some(7),
                        false,
                        pal,
                        cx.listener(|this, _, _, _| {
                            this.send_action(MirrorAction::RequestKeyframe);
                        }),
                    ))
                    .child(
                        div()
                            .h(px(14.0))
                            .w(px(1.0))
                            .mx(px(2.0))
                            .bg(pal.border),
                    )
                    .child(
                        div()
                            .id("mirror-min-win")
                            .size(px(24.0))
                            .rounded_full()
                            .bg(pal.subtle_btn)
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(pal.subtle_btn_hover))
                            .on_click(|_, window, _| {
                                window.minimize_window();
                            })
                            .child(
                                mirror_icon(LucideIcon::WindowMinimize)
                                    .size(px(12.0))
                                    .text_color(pal.text_secondary),
                            ),
                    )
                    .child(
                        div()
                            .id("mirror-close-win")
                            .size(px(24.0))
                            .rounded_full()
                            .bg(pal.subtle_btn)
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(pal.red_soft))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.send_action(MirrorAction::Shutdown);
                                window.remove_window();
                                cx.quit();
                            }))
                            .child(
                                mirror_icon(LucideIcon::X)
                                    .size(px(12.5))
                                    .text_color(pal.text_secondary),
                            ),
                    ),
            );

        // Rounded phone screen bezel container (oplus-connect cast_window style).
        // `stage_bounds` is measured on the inner video container so touch mapping stays exact.
        let bounds_ref = self.stage_bounds.clone();
        let screen_viewport = div()
            .id("mirror-stage")
            .relative()
            .size_full()
            .rounded(px(18.0))
            .bg(pal.canvas_bg)
            .border_1()
            .border_color(pal.bezel_border)
            .flex()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .track_focus(&self.focus_handle)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    this.focus_video(window, cx);
                    this.mouse_down = true;
                    if let Some((x, y)) = this.map_window_point_to_phone(ev.position) {
                        this.send_action(MirrorAction::Mouse {
                            action: 0, // LeftDown
                            x,
                            y,
                            state: 1,
                            scroll_delta: 0,
                        });
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseUpEvent, _window, _cx| {
                    if this.mouse_down {
                        this.mouse_down = false;
                        if let Some((x, y)) = this.map_window_point_to_phone(ev.position) {
                            this.send_action(MirrorAction::Mouse {
                                action: 1, // LeftUp
                                x,
                                y,
                                state: 0,
                                scroll_delta: 0,
                            });
                        }
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _ev: &MouseDownEvent, window, cx| {
                    this.focus_video(window, cx);
                    // Right-click acts as quick Android Back just like official Mi Mirror.
                    this.tap_android_key(ANDROID_KEY_BACK);
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _window, _cx| {
                if this.mouse_down
                    && this
                        .last_mouse_move
                        .is_none_or(|t| t.elapsed() >= std::time::Duration::from_millis(8))
                    && let Some((x, y)) = this.map_window_point_to_phone(ev.position)
                {
                    this.last_mouse_move = Some(std::time::Instant::now());
                    this.send_action(MirrorAction::Mouse {
                        action: 5, // Move
                        x,
                        y,
                        state: 1,
                        scroll_delta: 0,
                    });
                }
            }))
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _window, _cx| {
                if let Some((x, y)) = this.map_window_point_to_phone(ev.position)
                    && let Some((action, scroll_delta)) = wheel_input(ev.delta)
                {
                    this.send_action(MirrorAction::Mouse {
                        action,
                        x,
                        y,
                        state: 0,
                        scroll_delta,
                    });
                }
            }))
            .child(
                gpui_kit::canvas(
                    move |bounds, _, _| {
                        *bounds_ref.lock().unwrap_or_else(|e| e.into_inner()) = bounds;
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .when_some(self.current_frame.clone(), |el, frame| {
                el.child(
                    img(frame)
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                )
            })
            .when(self.current_frame.is_none(), |el| {
                el.child(self.render_empty_or_picker(pal, cx))
            })
            .when(self.preview_mode, |el| {
                el.child(
                    v_flex()
                        .absolute()
                        .items_center()
                        .gap(px(6.0))
                        .px(px(18.0))
                        .py(px(14.0))
                        .rounded(px(14.0))
                        .bg(Hsla::from(rgb(0x0F172A)).opacity(0.68))
                        .border_1()
                        .border_color(Hsla::from(rgb(0xFFFFFF)).opacity(0.16))
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_semibold()
                                .text_color(rgb(0xF8FAFC))
                                .child("Xiaomi 17 Pro · 妙享桌面"),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(rgb(0xCBD5E1))
                                .child("独立隔离进程 · WFD RTSP + OpenH264 + WASAPI 实时音画"),
                        ),
                )
            })
            .when(self.show_apps_drawer, |el| {
                el.child(self.render_apps_drawer(pal, cx))
            });

        let stage = div()
            .flex_1()
            .min_h_0()
            .w_full()
            .px(px(8.0))
            .bg(pal.shell_bg)
            .child(screen_viewport);

        // Bottom centered Android 3-key navigation bar with SVG sysbar glyphs
        // (modeled directly on oplus-connect-gui's `cast_window.rs` nav_bar).
        let nav_bar = h_flex()
            .id("mirror-local-toolbar")
            .flex_shrink_0()
            .w_full()
            .h(px(40.0))
            .px(px(10.0))
            .bg(pal.shell_bg)
            .when(toolbar_focused, |el| {
                el.border_t_2().border_color(pal.accent)
            })
            .track_focus(&self.toolbar_focus_handle)
            .items_center()
            .justify_center()
            .gap(px(12.0))
            .child(android_nav_btn(
                "btn-back",
                NAV_BACK_PATH,
                focused_btn == Some(0),
                pal,
                cx.listener(|this, _, _, _| {
                    this.tap_android_key(ANDROID_KEY_BACK);
                }),
            ))
            .child(android_nav_btn(
                "btn-home",
                NAV_HOME_PATH,
                focused_btn == Some(1),
                pal,
                cx.listener(|this, _, _, _| {
                    this.tap_android_key(ANDROID_KEY_HOME);
                }),
            ))
            .child(android_nav_btn(
                "btn-recents",
                NAV_RECENT_PATH,
                focused_btn == Some(2),
                pal,
                cx.listener(|this, _, _, _| {
                    this.tap_android_key(ANDROID_KEY_APP_SWITCH);
                }),
            ));

        let _ = window;
        v_flex()
            .size_full()
            .bg(pal.shell_bg)
            .font_family(preferred_ui_font())
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_key_up(cx.listener(Self::handle_key_up))
            .child(titlebar)
            .child(stage)
            .child(nav_bar)
    }
}

fn preferred_ui_font() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        if std::path::Path::new(r"C:\Windows\Fonts\MiSans-Regular.otf").exists()
            || std::path::Path::new(r"C:\Windows\Fonts\MiSans-Regular.ttf").exists()
        {
            return "MiSans";
        }
        "Microsoft YaHei UI"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "Noto Sans CJK SC"
    }
}

impl MirrorApp {
    fn render_empty_or_picker(
        &self,
        pal: MirrorPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut card = v_flex()
            .w(px(330.0))
            .p(px(18.0))
            .gap(px(10.0))
            .rounded(px(12.0))
            .bg(pal.card_bg)
            .border_1()
            .border_color(pal.border)
            .child(
                div()
                    .text_size(px(14.0))
                    .font_semibold()
                    .text_color(pal.text_primary)
                    .child("HyperDrop 妙享桌面"),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(pal.text_secondary)
                    .child(self.status_text.clone()),
            );

        if let Some(ref err) = self.error_text {
            card = card.child(
                div()
                    .w_full()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(pal.red_soft)
                    .text_size(px(11.5))
                    .text_color(pal.red)
                    .child(err.clone()),
            );
        }

        if !self.devices.is_empty() {
            let mut list = v_flex().w_full().gap(px(6.0));
            for (idx, dev) in self.devices.iter().enumerate() {
                let d = dev.clone();
                list = list.child(
                    h_flex()
                        .id(SharedString::from(format!("mirror-dev-{idx}")))
                        .w_full()
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(8.0))
                        .bg(pal.bar_bg)
                        .border_1()
                        .border_color(pal.border)
                        .items_center()
                        .justify_between()
                        .cursor_pointer()
                        .hover(move |s| s.bg(pal.card_hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.start_mirror(&d, None, cx);
                        }))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_semibold()
                                .text_color(pal.text_primary)
                                .child(dev.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .font_semibold()
                                .text_color(if dev.connected {
                                    pal.accent
                                } else {
                                    pal.text_muted
                                })
                                .child(if dev.connected { "立即投屏" } else { "连接并投屏" }),
                        ),
                );
            }
            card = card.child(list);
        }

        card
    }

    fn render_apps_drawer(
        &self,
        pal: MirrorPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mut drawer = v_flex()
            .absolute()
            .bottom(px(10.0))
            .right(px(10.0))
            .w(px(210.0))
            .p(px(10.0))
            .gap(px(6.0))
            .rounded(px(10.0))
            .bg(pal.card_bg)
            .border_1()
            .border_color(pal.border)
            .shadow_md()
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_semibold()
                            .text_color(pal.text_primary)
                            .child("手机最近应用"),
                    )
                    .child(
                        div()
                            .id("apps-drawer-close")
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .text_color(pal.text_muted)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_apps_drawer = false;
                                cx.notify();
                            }))
                            .child("关闭"),
                    ),
            );

        if self.recent_apps.is_empty() {
            drawer = drawer.child(
                div()
                    .py(px(8.0))
                    .text_size(px(11.0))
                    .text_color(pal.text_muted)
                    .child("暂无最近应用或正在加载…"),
            );
        } else {
            for (idx, app) in self.recent_apps.iter().enumerate() {
                let pkg = app.package.clone();
                let name = if app.name.is_empty() {
                    app.package.clone()
                } else {
                    app.name.clone()
                };
                drawer = drawer.child(
                    div()
                        .id(SharedString::from(format!("mirror-app-{idx}")))
                        .w_full()
                        .px(px(8.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .text_color(pal.text_primary)
                        .hover(move |s| s.bg(pal.card_hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some((ip, port, peer_name)) = this.active_peer.clone() {
                                let dev = PluginDeviceInfo {
                                    ip,
                                    port,
                                    name: peer_name,
                                    device_type: 1,
                                    connected: true,
                                };
                                this.start_mirror(&dev, Some(pkg.clone()), cx);
                            }
                        }))
                        .child(name),
                );
            }
        }
        drawer
    }
}

fn top_circle_icon_btn(
    id: &'static str,
    icon_name: LucideIcon,
    kbd_focused: bool,
    active: bool,
    pal: MirrorPalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let highlighted = kbd_focused || active;
    div()
        .id(id)
        .size(px(26.0))
        .rounded_full()
        .bg(if highlighted {
            pal.accent_soft
        } else {
            pal.subtle_btn
        })
        .when(kbd_focused, |el| el.border_2().border_color(pal.accent))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(pal.subtle_btn_hover))
        .on_click(on_click)
        .child(
            mirror_icon(icon_name)
                .size(px(13.0))
                .text_color(if highlighted {
                    pal.accent
                } else {
                    pal.text_secondary
                }),
        )
}

fn android_nav_btn(
    id: &'static str,
    svg_path: &'static str,
    kbd_focused: bool,
    pal: MirrorPalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex_1()
        .max_w(px(88.0))
        .h(px(28.0))
        .rounded(px(8.0))
        .bg(if kbd_focused {
            pal.accent_soft
        } else {
            gpui_kit::transparent_black()
        })
        .when(kbd_focused, |el| el.border_2().border_color(pal.accent))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(pal.subtle_btn))
        .on_click(on_click)
        .child(
            Icon::empty()
                .path(svg_path)
                .size(px(15.5))
                .text_color(if kbd_focused {
                    pal.accent
                } else {
                    pal.text_secondary
                }),
        )
}

/// Map a window pointer `(px, py)` inside a letterboxed `ObjectFit::Contain` stage rect
/// to exact phone canvas pixels `(0..phone_w, 0..phone_h)`.
pub fn map_point_to_phone_canvas(
    px_x: f32,
    px_y: f32,
    stage_x: f32,
    stage_y: f32,
    stage_w: f32,
    stage_h: f32,
    phone_w: u32,
    phone_h: u32,
) -> Option<(i32, i32)> {
    if stage_w <= 1.0 || stage_h <= 1.0 || phone_w == 0 || phone_h == 0 {
        return None;
    }
    let aspect = phone_w as f32 / phone_h as f32;
    let stage_aspect = stage_w / stage_h;
    let (draw_w, draw_h) = if stage_aspect > aspect {
        (stage_h * aspect, stage_h)
    } else {
        (stage_w, stage_w / aspect)
    };
    let origin_x = stage_x + (stage_w - draw_w) * 0.5;
    let origin_y = stage_y + (stage_h - draw_h) * 0.5;
    let rel_x = (px_x - origin_x) / draw_w;
    let rel_y = (px_y - origin_y) / draw_h;
    if !(-0.05..=1.05).contains(&rel_x) || !(-0.05..=1.05).contains(&rel_y) {
        return None;
    }
    let cx = (rel_x.clamp(0.0, 1.0) * phone_w as f32).round() as i32;
    let cy = (rel_y.clamp(0.0, 1.0) * phone_h as f32).round() as i32;
    Some((cx.clamp(0, phone_w as i32), cy.clamp(0, phone_h as i32)))
}

/// Map GPUI wheel deltas into Xiaomi Mirror MouseAction (`6=Forward, 7=Backward, 8=Left, 9=Right`)
/// with strictly positive scroll distance (direction is encoded solely in the action code).
fn wheel_input(delta: ScrollDelta) -> Option<(u32, i32)> {
    let (dx, dy) = match delta {
        ScrollDelta::Lines(p) => (p.x * 120.0, p.y * 120.0),
        ScrollDelta::Pixels(p) => (f32::from(p.x), f32::from(p.y)),
    };
    let (distance, positive_action, negative_action) = if dy.abs() >= dx.abs() {
        (dy, 6u32, 7u32) // WheelForward / WheelBackward
    } else {
        (dx, 9u32, 8u32) // WheelRight / WheelLeft
    };
    let action = if distance > 0.0 {
        positive_action
    } else {
        negative_action
    };
    (distance.abs() > 0.5).then(|| (action, distance.abs().round().max(1.0) as i32))
}

/// Resolve the active display dimensions from `MirrorScreenInfo`, honoring `landscape`.
fn effective_screen_dims(cfg: &MirrorScreenInfo) -> Option<(u32, u32)> {
    let (mut w, mut h) = if cfg.real_width > 0 && cfg.real_height > 0 {
        (cfg.real_width, cfg.real_height)
    } else if cfg.width > 0 && cfg.height > 0 {
        (cfg.width, cfg.height)
    } else {
        return None;
    };
    if cfg.landscape && w < h {
        std::mem::swap(&mut w, &mut h);
    }
    Some((w, h))
}

fn did_orientation_flip(prev: (u32, u32), next: (u32, u32)) -> bool {
    prev.0 > 0 && prev.1 > 0 && next.0 > 0 && next.1 > 0 && (prev.0 > prev.1) != (next.0 > next.1)
}

/// Compute a resized mirror window size when phone orientation flips (portrait <-> landscape),
/// preserving canvas area while clamping comfortably within the active display bounds.
fn compute_orientation_window_size(
    cur_window: (f32, f32),
    video_dims: (u32, u32),
    display_size: (f32, f32),
) -> Option<(f32, f32)> {
    let (cur_w, cur_h) = cur_window;
    let (vw, vh) = video_dims;
    if vw == 0 || vh == 0 || cur_w <= 0.0 || cur_h <= CHROME_HEIGHT_PX {
        return None;
    }
    let aspect = vw as f32 / vh as f32;
    let min_canvas_h = (MIN_WINDOW_SIDE_PX - CHROME_HEIGHT_PX).max(160.0);
    let cur_canvas_h = (cur_h - CHROME_HEIGHT_PX).max(min_canvas_h);
    let max_w = (display_size.0 * 0.88).max(MIN_WINDOW_SIDE_PX);
    let max_canvas_h = (display_size.1 * 0.85 - CHROME_HEIGHT_PX).max(min_canvas_h);
    let min_w = MIN_WINDOW_SIDE_PX.max(min_canvas_h * aspect);
    let max_fit_w = max_w.min(max_canvas_h * aspect).max(min_w);

    let area = (cur_w * cur_canvas_h).max(min_w * min_canvas_h);
    let target_w = (area * aspect).sqrt().clamp(min_w, max_fit_w);
    let target_canvas_h = (target_w / aspect).max(min_canvas_h);
    let rw = target_w.round();
    let rh = (target_canvas_h + CHROME_HEIGHT_PX).round();
    if (rw - cur_w).abs() <= 2.0 && (rh - cur_h).abs() <= 2.0 {
        return None;
    }
    Some((rw, rh))
}

fn map_key_name_to_android(key: &str) -> Option<u32> {
    match key {
        "backspace" => Some(ANDROID_KEY_DEL),
        "enter" => Some(ANDROID_KEY_ENTER),
        "escape" => Some(ANDROID_KEY_ESCAPE),
        "up" => Some(ANDROID_KEY_DPAD_UP),
        "down" => Some(ANDROID_KEY_DPAD_DOWN),
        "left" => Some(ANDROID_KEY_DPAD_LEFT),
        "right" => Some(ANDROID_KEY_DPAD_RIGHT),
        "home" => Some(ANDROID_KEY_HOME),
        _ => None,
    }
}

pub fn run_mirror_window(cfg: LaunchConfig) -> Result<()> {
    gpui_kit::application()
        .with_assets(MirrorAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            let win_size = size(px(MIRROR_WIN_W), px(MIRROR_WIN_H));
            let bounds = WindowBounds::centered(None, win_size, cx);
            let options = WindowOptions {
                window_bounds: Some(bounds),
                titlebar: Some(TitlebarOptions {
                    title: Some(SharedString::from("HyperDrop 妙享桌面")),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(12.0), px(12.0))),
                }),
                is_movable: true,
                is_resizable: true,
                is_minimizable: true,
                focus: true,
                show: true,
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                let view = cx.new(|cx| MirrorApp::new(cfg, window, cx));
                let weak = view.downgrade();
                window.on_window_should_close(cx, move |_, cx| {
                    if let Some(ent) = weak.upgrade() {
                        ent.update(cx, |app, _| {
                            app.send_action(MirrorAction::Shutdown);
                        });
                    }
                    cx.quit();
                    true
                });
                view
            })
            .detach_and_log_err(cx);
        });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_letterboxed_stage_coordinates_to_phone_pixels() {
        // Stage 400x800, phone 1080x2400 (aspect 0.45 -> draw_w=360, draw_h=800, margin_x=20)
        let center = map_point_to_phone_canvas(200.0, 400.0, 0.0, 0.0, 400.0, 800.0, 1080, 2400);
        assert_eq!(center, Some((540, 1200)));

        let top_left = map_point_to_phone_canvas(20.0, 0.0, 0.0, 0.0, 400.0, 800.0, 1080, 2400);
        assert_eq!(top_left, Some((0, 0)));

        let bottom_right =
            map_point_to_phone_canvas(380.0, 800.0, 0.0, 0.0, 400.0, 800.0, 1080, 2400);
        assert_eq!(bottom_right, Some((1080, 2400)));
    }

    #[test]
    fn wheel_input_supports_vertical_and_horizontal_with_positive_distances() {
        assert_eq!(
            wheel_input(ScrollDelta::Lines(point(0.0, 3.0))),
            Some((6, 360))
        );
        assert_eq!(
            wheel_input(ScrollDelta::Lines(point(0.0, -3.0))),
            Some((7, 360))
        );
        assert_eq!(
            wheel_input(ScrollDelta::Pixels(point(px(12.4), px(2.0)))),
            Some((9, 12))
        );
        assert_eq!(
            wheel_input(ScrollDelta::Pixels(point(px(-12.4), px(2.0)))),
            Some((8, 12))
        );
        assert_eq!(wheel_input(ScrollDelta::Lines(point(0.0, 0.0))), None);
    }

    #[test]
    fn orientation_flip_computes_landscape_and_portrait_window_sizes() {
        let mut cfg = MirrorScreenInfo {
            screen_id: 0,
            session_id: 1,
            width: 1220,
            height: 2656,
            real_width: 1220,
            real_height: 2656,
            landscape: false,
            app_name: "主屏幕".into(),
            supports_volume: true,
            volume_value: 6000,
        };
        let portrait = effective_screen_dims(&cfg).unwrap();
        assert_eq!(portrait, (1220, 2656));
        cfg.landscape = true;
        let landscape = effective_screen_dims(&cfg).unwrap();
        assert_eq!(landscape, (2656, 1220));
        assert!(did_orientation_flip(portrait, landscape));
        assert!(!did_orientation_flip(portrait, portrait));

        let (lw, lh) = compute_orientation_window_size((430.0, 860.0), landscape, (1920.0, 1080.0))
            .expect("portrait -> landscape resize");
        assert!(lw > lh, "landscape window must be wider than tall: {lw}x{lh}");
        assert!(lw <= 1920.0 * 0.88 + 1.0);

        let (pw, ph) = compute_orientation_window_size((lw, lh), portrait, (1920.0, 1080.0))
            .expect("landscape -> portrait resize");
        assert!(ph > pw, "portrait window must be taller than wide: {pw}x{ph}");
    }

    #[test]
    fn mirror_focus_state_toggles_f6_navigates_toolbar_and_returns_on_esc() {
        let mut st = MirrorFocusState::default();
        assert!(!st.toolbar_focused);
        assert_eq!(
            resolve_mirror_key(&mut st, "escape", false, false),
            MirrorKeyDirective::ForwardToPhone
        );
        assert_eq!(
            resolve_mirror_key(&mut st, "a", false, false),
            MirrorKeyDirective::ForwardToPhone
        );

        // Press F6 -> enters local toolbar focus; held F6 does not bounce back.
        assert_eq!(
            resolve_mirror_key(&mut st, "f6", false, false),
            MirrorKeyDirective::FocusToolbar
        );
        assert!(st.toolbar_focused);
        assert_eq!(
            resolve_mirror_key(&mut st, "f6", false, true),
            MirrorKeyDirective::ConsumeOnly
        );
        assert!(st.toolbar_focused);

        // Regular keys must NOT leak to phone while toolbar is focused.
        assert_eq!(
            resolve_mirror_key(&mut st, "a", false, false),
            MirrorKeyDirective::ConsumeOnly
        );

        // Tab / Shift+Tab / Left / Right wrap cleanly across all 8 toolbar controls.
        assert_eq!(
            resolve_mirror_key(&mut st, "tab", false, false),
            MirrorKeyDirective::ConsumeOnly
        );
        assert_eq!(st.toolbar_index, 1);
        assert_eq!(
            resolve_mirror_key(&mut st, "tab", true, false),
            MirrorKeyDirective::ConsumeOnly
        );
        assert_eq!(st.toolbar_index, 0);
        assert_eq!(
            resolve_mirror_key(&mut st, "left", false, false),
            MirrorKeyDirective::ConsumeOnly
        );
        assert_eq!(st.toolbar_index, TOOLBAR_BUTTON_COUNT - 1);
        assert_eq!(
            resolve_mirror_key(&mut st, "enter", false, false),
            MirrorKeyDirective::ActivateToolbar(TOOLBAR_BUTTON_COUNT - 1)
        );

        // Esc returns immediately to phone passthrough.
        assert_eq!(
            resolve_mirror_key(&mut st, "escape", false, false),
            MirrorKeyDirective::FocusVideo
        );
        assert!(!st.toolbar_focused);
        assert_eq!(
            resolve_mirror_key(&mut st, "enter", false, false),
            MirrorKeyDirective::ForwardToPhone
        );
    }
}
