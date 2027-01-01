//! oplus-connect-inspired Devices Hub (`设备`) and File Transfer (`文件互传`) pages:
//! - Devices Hub: ambient sky-glow canvas, floating circular device pods with multi-layer shadows,
//!   clickable red failure inspection badges, floating vertical-tile action toolbar (Mirror, Send
//!   Files, Send Folder, Clipboard Image, Ring Phone), plus List & Radar view modes.
//! - File Transfer: 2-column elevated device drop-target cards with drag-over orange highlight,
//!   live transfer progress strip with real-time throughput, staged file queue, and recent
//!   transfers record surface.
use super::{
    DeviceViewMode, HyperDropApp, NavPage, RecentTab, radar,
    theme::{self, AppIcon, Palette},
};
use crate::daemon::{DaemonCommand, format_bytes, format_speed};
use gpui_kit::{
    Context, ExternalPaths, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
    component::{
        StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
};
use hyperdrop_core::discovery::DeviceEndpoint;
use std::path::PathBuf;

/// Primary landing workspace (`设备`): defaults to oplus-connect's floating Device Hub over
/// ambient sky glow, with header toggle to switch seamlessly into List or Radar views.
pub fn render_devices_hub_page(
    app: &HyperDropApp,
    pal: Palette,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    match app.device_view {
        DeviceViewMode::Hub => render_hub_canvas(app, pal, cx).into_any_element(),
        DeviceViewMode::List => v_flex()
            .w_full()
            .px(px(24.0))
            .pt(px(8.0))
            .pb(px(72.0))
            .gap(px(14.0))
            .when(app.account.is_none(), |root| {
                root.child(render_compact_login_banner(pal, cx))
            })
            .child(radar::render_device_list_card(app, pal, "home", cx))
            .when_some(render_live_transfer_card(app, pal, cx), |root, card| {
                root.child(card)
            })
            .into_any_element(),
        DeviceViewMode::Radar => v_flex()
            .w_full()
            .px(px(24.0))
            .pt(px(8.0))
            .pb(px(72.0))
            .gap(px(14.0))
            .when(app.account.is_none(), |root| {
                root.child(render_compact_login_banner(pal, cx))
            })
            .child(radar::render_radar_card(app, pal, "home", cx))
            .when_some(render_live_transfer_card(app, pal, cx), |root, card| {
                root.child(card)
            })
            .into_any_element(),
    }
}

fn render_hub_canvas(
    app: &HyperDropApp,
    pal: Palette,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    let mut root = v_flex()
        .w_full()
        .min_h(px(500.0))
        .px(px(28.0))
        .pt(px(18.0))
        .pb(px(76.0))
        .items_center()
        .justify_center()
        .gap(px(22.0));

    // 1. Signed-out onboarding card
    if app.account.is_none() {
        return root.child(
            v_flex()
                .w(px(420.0))
                .max_w_full()
                .px(px(28.0))
                .py(px(30.0))
                .rounded(px(18.0))
                .bg(pal.elevated_bg)
                .border_1()
                .border_color(pal.border)
                .shadow(pal.floating_shadows())
                .items_center()
                .gap(px(12.0))
                .child(
                    div()
                        .size(px(64.0))
                        .rounded_full()
                        .bg(pal.accent_soft)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            theme::icon(AppIcon::QrCode)
                                .size(px(28.0))
                                .text_color(pal.accent),
                        ),
                )
                .child(
                    div()
                        .text_size(px(17.0))
                        .font_semibold()
                        .text_color(pal.text_primary)
                        .child("尚未登录小米账号"),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(pal.text_secondary)
                        .text_center()
                        .child("扫码登录同一小米账号后，将自动发现局域网内的手机与平板，支持高速互传、跨端剪贴板与妙享桌面投屏。"),
                )
                .child(
                    div()
                        .id("hub-login-cta")
                        .mt(px(4.0))
                        .h(px(38.0))
                        .px(px(24.0))
                        .rounded_full()
                        .bg(pal.accent)
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(7.0))
                        .cursor_pointer()
                        .text_size(px(13.0))
                        .font_semibold()
                        .text_color(pal.accent_fg)
                        .hover(move |s| s.bg(pal.accent_hover))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.navigate_to(NavPage::Account, window, cx);
                            this.start_qr_login(cx);
                        }))
                        .child(
                            theme::icon(AppIcon::QrCode)
                                .size(px(15.0))
                                .text_color(pal.accent_fg),
                        )
                        .child("扫码登录"),
                ),
        );
    }

    // 2. Empty state when signed in but no nearby devices yet
    if app.devices.is_empty() {
        return root
            .child(
                v_flex()
                    .items_center()
                    .gap(px(14.0))
                    .child(
                        div()
                            .size(px(126.0))
                            .rounded_full()
                            .bg(pal.elevated_bg)
                            .border_1()
                            .border_color(pal.border)
                            .shadow(pal.hub_bubble_shadows(false, false))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                theme::icon(AppIcon::Laptop)
                                    .size(px(44.0))
                                    .text_color(pal.text_secondary),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(15.5))
                            .font_semibold()
                            .text_color(pal.text_primary)
                            .child(app.config.device_name.clone()),
                    )
                    .child(
                        v_flex()
                            .max_w(px(420.0))
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .text_size(px(14.0))
                                    .font_medium()
                                    .text_color(pal.text_secondary)
                                    .child("暂未发现附近的小米设备"),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(pal.text_muted)
                                    .text_center()
                                    .child("请确保手机或平板与电脑在同一局域网并开启「小米互传」，也可点击右下角按钮重新扫描"),
                            ),
                    ),
            )
            .when_some(app.inline_notice.as_ref(), |el, note| {
                el.child(render_inline_toast(note, pal))
            });
    }

    // 3. Connected/discovered floating Device Pods showcase
    let active_peer_key = app
        .selected_peer
        .filter(|sel| app.devices.iter().any(|d| (d.ip, d.port) == *sel))
        .or_else(|| {
            app.devices
                .iter()
                .find(|d| app.connected_peers.contains(&(d.ip, d.port)))
                .or_else(|| app.devices.first())
                .map(|d| (d.ip, d.port))
        });

    let mut pods_row = div()
        .w_full()
        .flex()
        .flex_wrap()
        .items_start()
        .justify_center()
        .gap(px(28.0));

    for (idx, dev) in app.devices.iter().enumerate() {
        let peer_key = (dev.ip, dev.port);
        let connected = app.connected_peers.contains(&peer_key);
        let selected = active_peer_key == Some(peer_key);
        let peer_issue = app.peer_errors.get(&peer_key);
        let battery = app.phone_statuses.get(&peer_key).and_then(|s| s.battery);
        let ringing = app
            .phone_statuses
            .get(&peer_key)
            .and_then(|s| s.ringing)
            .unwrap_or(false);
        let dev_drop = dev.clone();

        let status_dot = if connected {
            pal.green
        } else {
            pal.accent
        };
        let status_text = match (connected, battery) {
            (true, Some(b)) if b.charging => format!("Wi-Fi · 已连接 · {}% 充电中", b.percent),
            (true, Some(b)) => format!("Wi-Fi · 已连接 · {}%", b.percent),
            (true, None) => "Wi-Fi · 已连接".to_string(),
            (false, _) => "附近可用 · 点击连接".to_string(),
        };

        let pod_border = if peer_issue.is_some() {
            pal.red_border
        } else if selected {
            pal.accent
        } else {
            pal.border
        };

        let pod = v_flex()
            .id(SharedString::from(format!("hub-pod-{idx}")))
            .w(px(196.0))
            .items_center()
            .gap(px(10.0))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.select_peer(peer_key, cx);
            }))
            .on_drop::<ExternalPaths>(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                cx.stop_propagation();
                this.select_peer(peer_key, cx);
                this.send_dropped_files_to_device(dev_drop.clone(), paths.paths(), window, cx);
            }))
            .child(
                div()
                    .relative()
                    .size(px(116.0))
                    .rounded_full()
                    .bg(pal.elevated_bg)
                    .when(selected, |el| el.border_2().border_color(pod_border))
                    .when(!selected, |el| el.border_1().border_color(pod_border))
                    .shadow(pal.hub_bubble_shadows(selected, connected))
                    .flex()
                    .items_center()
                    .justify_center()
                    .hover(move |s| s.bg(pal.card_hover))
                    .drag_over::<ExternalPaths>(move |s, _, _, _| {
                        s.bg(pal.drop_soft)
                            .border_2()
                            .border_color(pal.drop_border)
                    })
                    .child(
                        theme::icon(theme::device_icon(dev.device_type))
                            .size(px(44.0))
                            .text_color(if connected || selected {
                                pal.text_primary
                            } else {
                                pal.text_secondary
                            }),
                    )
                    // Bottom-right online dot with surface ring
                    .child(
                        div()
                            .absolute()
                            .right(px(9.0))
                            .bottom(px(9.0))
                            .size(px(16.0))
                            .rounded_full()
                            .bg(pal.elevated_bg)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .size(px(10.0))
                                    .rounded_full()
                                    .bg(if ringing { pal.amber } else { status_dot }),
                            ),
                    )
                    // Top-right clickable failure warning icon (oplus-connect style)
                    .when(peer_issue.is_some(), |el| {
                        el.child(
                            div()
                                .id(SharedString::from(format!("hub-pod-err-{idx}")))
                                .absolute()
                                .right(px(-2.0))
                                .top(px(-2.0))
                                .size(px(28.0))
                                .rounded_full()
                                .bg(pal.elevated_bg)
                                .border_1()
                                .border_color(pal.red_border)
                                .shadow(pal.card_shadows())
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(move |s| s.bg(pal.red_soft))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_inspect_peer_error(peer_key, cx);
                                }))
                                .child(
                                    theme::icon(AppIcon::TriangleAlert)
                                        .size(px(14.0))
                                        .text_color(pal.red),
                                ),
                        )
                    }),
            )
            .child(
                v_flex()
                    .w_full()
                    .items_center()
                    .gap(px(2.0))
                    .child(
                        div()
                            .max_w_full()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(15.0))
                            .font_semibold()
                            .text_color(pal.text_primary)
                            .child(dev.name.clone()),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .justify_center()
                            .gap(px(5.0))
                            .child(
                                div()
                                    .size(px(6.0))
                                    .flex_shrink_0()
                                    .rounded_full()
                                    .bg(status_dot),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(if connected {
                                        pal.green
                                    } else {
                                        pal.text_secondary
                                    })
                                    .child(status_text),
                            ),
                    ),
            );

        pods_row = pods_row.child(pod);
    }

    root = root.child(pods_row);

    // 4. Floating Device Action Toolbar (modeled on oplus-connect's DeviceDetailView::render_device_toolbar)
    if let Some(active_key) = active_peer_key
        && let Some(active_dev) = app.devices.iter().find(|d| (d.ip, d.port) == active_key)
    {
        root = root.child(render_hub_device_toolbar(app, active_dev, pal, cx));

        if app.inspecting_peer_error == Some(active_key)
            && let Some(issue) = app.peer_errors.get(&active_key)
        {
            root = root.child(
                div()
                    .w_full()
                    .max_w(px(560.0))
                    .child(radar::render_device_issue_panel(
                        "hub",
                        active_key,
                        &active_dev.name,
                        issue,
                        pal,
                        cx,
                    )),
            );
        }
    }

    // 5. Active live transfer card (if transferring)
    if let Some(tr_card) = render_live_transfer_card(app, pal, cx) {
        root = root.child(div().w_full().max_w(px(560.0)).child(tr_card));
    }

    // 6. Subtle bottom drag hint / inline toast
    if let Some(note) = &app.inline_notice {
        root = root.child(render_inline_toast(note, pal));
    } else {
        root = root.child(
            div()
                .text_size(px(11.5))
                .text_color(pal.text_muted)
                .child("提示：直接拖拽文件到上方设备图标即可定向发送，或切换到左侧「文件互传」查看多设备网格"),
        );
    }

    root
}

fn render_hub_device_toolbar(
    app: &HyperDropApp,
    dev: &DeviceEndpoint,
    pal: Palette,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    let peer_key = (dev.ip, dev.port);
    let connected = app.connected_peers.contains(&peer_key);
    let ringing = app.phone_statuses.get(&peer_key).and_then(|s| s.ringing);
    let mirror_ready = app.is_mirror_plugin_ready();
    let supports_mirror = dev.device_type == 1 || dev.device_type == 2;

    let mut bar = h_flex()
        .px(px(8.0))
        .py(px(6.0))
        .rounded(px(16.0))
        .bg(pal.elevated_bg)
        .border_1()
        .border_color(pal.border)
        .shadow(pal.floating_shadows())
        .items_center()
        .gap(px(4.0));

    // Tile 1: Screen Mirror (phone/tablet)
    if supports_mirror {
        let dev_mirror = dev.clone();
        bar = bar.child(hub_action_tile(
            "hub-act-mirror",
            AppIcon::MonitorPlay,
            if mirror_ready { "手机投屏" } else { "安装投屏" },
            pal.accent,
            cx.listener(move |this, _, window, cx| {
                if this.is_mirror_plugin_ready() {
                    this.launch_mirror(Some(dev_mirror.clone()), None, cx);
                } else {
                    this.navigate_to(NavPage::Plugins, window, cx);
                }
            }),
        ));
    }

    // Tile 2: Send Files
    {
        let dev_send = dev.clone();
        let has_queue = !app.send_queue.is_empty();
        bar = bar.child(hub_action_tile(
            "hub-act-send-files",
            AppIcon::FileUp,
            if has_queue { "立即发送" } else { "发送文件" },
            pal.accent,
            cx.listener(move |this, _, window, cx| {
                this.trigger_device_send(dev_send.clone(), window, cx);
            }),
        ));
    }

    // Tile 3: Send Folder
    {
        let dev_folder = dev.clone();
        bar = bar.child(hub_action_tile(
            "hub-act-send-folder",
            AppIcon::FolderUp,
            "发文件夹",
            pal.text_primary,
            cx.listener(move |this, _, window, cx| {
                this.pick_folders_async(window, cx, Some(dev_folder.clone()));
            }),
        ));
    }

    // Tile 4: Send Clipboard Image (with paginated review modal)
    bar = bar.child(hub_action_tile(
        "hub-act-clip-img",
        AppIcon::ImageUp,
        "剪贴板图",
        pal.text_primary,
        cx.listener(move |this, _, window, cx| {
            this.select_peer(peer_key, cx);
            this.open_clipboard_image_review(window, cx);
        }),
    ));

    // Tile 5: Ring / Stop Ringing (when device supports ringer)
    if let Some(is_ringing) = ringing {
        let next_enabled = !is_ringing;
        bar = bar.child(hub_action_tile(
            "hub-act-ring",
            if is_ringing {
                AppIcon::BellRing
            } else {
                AppIcon::Bell
            },
            if is_ringing { "停止响铃" } else { "查找响铃" },
            if is_ringing {
                pal.amber
            } else {
                pal.text_primary
            },
            cx.listener(move |this, _, _, cx| {
                this.toggle_ring_phone(peer_key, next_enabled, cx);
            }),
        ));
    }

    // Tile 6: Connect when discovered but not yet paired/connected
    if !connected {
        let dev_conn = dev.clone();
        bar = bar.child(hub_action_tile(
            "hub-act-connect",
            AppIcon::Wifi,
            "建立连接",
            pal.green,
            cx.listener(move |this, _, _, cx| {
                this.send_cmd(DaemonCommand::ConnectDevice(dev_conn.clone()));
                cx.notify();
            }),
        ));
    }

    bar
}

fn hub_action_tile(
    id: &'static str,
    icon_name: AppIcon,
    label: &'static str,
    color: Hsla,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    let hover_bg = color.opacity(0.10);
    v_flex()
        .id(id)
        .min_w(px(68.0))
        .h(px(54.0))
        .px(px(8.0))
        .rounded(px(theme::RADIUS_CARD_SM))
        .items_center()
        .justify_center()
        .gap(px(4.0))
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .on_click(on_click)
        .child(theme::icon(icon_name).size(px(18.0)).text_color(color))
        .child(
            div()
                .whitespace_nowrap()
                .text_size(px(11.5))
                .font_medium()
                .text_color(color)
                .child(label),
        )
}

/// Dedicated File Transfer page (`文件互传`) modeled on oplus-connect-gui's `FileTransferView`:
/// 2-column elevated device drop cards + live transfer progress + staged queue + recent history.
pub fn render_file_transfer_page(
    app: &HyperDropApp,
    pal: Palette,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    let mut root = v_flex()
        .w_full()
        .px(px(24.0))
        .pt(px(8.0))
        .pb(px(24.0))
        .gap(px(14.0));

    if app.account.is_none() {
        root = root.child(render_compact_login_banner(pal, cx));
    }

    // 1. Responsive 2-column device drop target cards
    root = root.child(render_transfer_device_grid(app, pal, cx));

    // Optional inline peer error panel when user clicks a red warning icon
    if let Some(err_key) = app.inspecting_peer_error
        && let Some(issue) = app.peer_errors.get(&err_key)
        && let Some(dev) = app.devices.iter().find(|d| (d.ip, d.port) == err_key)
    {
        root = root.child(radar::render_device_issue_panel(
            "ft",
            err_key,
            &dev.name,
            issue,
            pal,
            cx,
        ));
    }

    // 2. Live transfer progress card
    if let Some(tr_card) = render_live_transfer_card(app, pal, cx) {
        root = root.child(tr_card);
    }

    // 3. Drag-and-drop / staged files surface
    root = root.child(render_drop_zone_card(app, pal, cx));

    // 4. Recent transfers record card
    root = root.child(render_recent_transfers_card(app, pal, cx));

    root
}

fn render_transfer_device_grid(
    app: &HyperDropApp,
    pal: Palette,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    if app.devices.is_empty() {
        return h_flex()
            .w_full()
            .h(px(80.0))
            .px(px(18.0))
            .rounded(px(theme::RADIUS_CARD_LG))
            .bg(pal.elevated_bg)
            .border_1()
            .border_color(pal.border)
            .shadow(pal.card_shadows())
            .items_center()
            .gap(px(14.0))
            .child(
                div()
                    .size(px(44.0))
                    .rounded(px(12.0))
                    .bg(pal.card_subtle)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        theme::icon(AppIcon::Smartphone)
                            .size(px(22.0))
                            .text_color(pal.text_muted),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(14.5))
                            .font_semibold()
                            .text_color(pal.text_primary)
                            .child("暂无可接收文件的小米设备"),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(pal.text_secondary)
                            .child("连接同一局域网并开启小米互传后，设备将自动显示在此处，拖入文件即可发送"),
                    ),
            )
            .into_any_element();
    }

    let mut grid = div()
        .w_full()
        .grid()
        .grid_cols(2)
        .gap(px(12.0));

    let has_queue = !app.send_queue.is_empty();

    for (idx, dev) in app.devices.iter().enumerate() {
        let peer_key = (dev.ip, dev.port);
        let connected = app.connected_peers.contains(&peer_key);
        let selected = app.selected_peer == Some(peer_key);
        let peer_issue = app.peer_errors.get(&peer_key);
        let battery = app.phone_statuses.get(&peer_key).and_then(|s| s.battery);
        let dev_click = dev.clone();
        let dev_drop = dev.clone();

        let status_label = match (connected, battery) {
            (true, Some(b)) => format!("Wi-Fi · 已连接 · {}%", b.percent),
            (true, None) => "Wi-Fi · 已连接".to_string(),
            (false, _) => format!("Wi-Fi · {} · 可发送", dev.ip),
        };

        let card_border = if peer_issue.is_some() {
            pal.red_border
        } else if selected {
            pal.accent_border
        } else {
            pal.border
        };

        let card = h_flex()
            .id(SharedString::from(format!("ft-dev-card-{idx}")))
            .w_full()
            .h(px(78.0))
            .px(px(16.0))
            .rounded(px(theme::RADIUS_CARD_LG))
            .bg(pal.elevated_bg)
            .border_1()
            .border_color(card_border)
            .shadow(pal.card_shadows())
            .items_center()
            .gap(px(12.0))
            .cursor_pointer()
            .hover(move |s| {
                s.bg(pal.card_hover)
                    .border_color(pal.accent.opacity(0.45))
            })
            .drag_over::<ExternalPaths>(move |s, _, _, _| {
                s.bg(pal.drop_soft)
                    .border_2()
                    .border_color(pal.drop_border)
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.select_peer(peer_key, cx);
                this.trigger_device_send(dev_click.clone(), window, cx);
            }))
            .on_drop::<ExternalPaths>(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                cx.stop_propagation();
                this.select_peer(peer_key, cx);
                this.send_dropped_files_to_device(dev_drop.clone(), paths.paths(), window, cx);
            }))
            .child(
                div()
                    .relative()
                    .size(px(44.0))
                    .flex_shrink_0()
                    .rounded(px(12.0))
                    .bg(if connected {
                        pal.accent_soft
                    } else {
                        pal.card_subtle
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        theme::icon(theme::device_icon(dev.device_type))
                            .size(px(22.0))
                            .text_color(if connected {
                                pal.accent
                            } else {
                                pal.text_secondary
                            }),
                    )
                    .child(
                        div()
                            .absolute()
                            .right(px(-2.0))
                            .bottom(px(-2.0))
                            .size(px(11.0))
                            .rounded_full()
                            .bg(pal.elevated_bg)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .size(px(7.0))
                                    .rounded_full()
                                    .bg(if connected { pal.green } else { pal.amber }),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.0))
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(14.5))
                            .font_semibold()
                            .text_color(pal.text_primary)
                            .child(dev.name.clone()),
                    )
                    .child(
                        div()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(11.5))
                            .text_color(pal.text_secondary)
                            .child(status_label),
                    ),
            )
            .when(peer_issue.is_some(), |el| {
                el.child(
                    div()
                        .id(SharedString::from(format!("ft-dev-err-{idx}")))
                        .flex_shrink_0()
                        .size(px(28.0))
                        .rounded_full()
                        .bg(pal.red_soft)
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_inspect_peer_error(peer_key, cx);
                        }))
                        .child(
                            theme::icon(AppIcon::TriangleAlert)
                                .size(px(14.0))
                                .text_color(pal.red),
                        ),
                )
            })
            .child(
                h_flex()
                    .flex_shrink_0()
                    .h(px(30.0))
                    .px(px(12.0))
                    .rounded_full()
                    .bg(if has_queue {
                        pal.accent_soft
                    } else {
                        pal.subtle_btn_bg
                    })
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(12.0))
                    .font_medium()
                    .text_color(if has_queue {
                        pal.accent
                    } else {
                        pal.text_primary
                    })
                    .child(
                        theme::icon(AppIcon::FileUp)
                            .size(px(13.0))
                            .text_color(if has_queue {
                                pal.accent
                            } else {
                                pal.text_secondary
                            }),
                    )
                    .child(if has_queue { "立即发" } else { "发送" }),
            );

        grid = grid.child(card);
    }

    grid.into_any_element()
}

fn render_compact_login_banner(
    pal: Palette,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    h_flex()
        .w_full()
        .px(px(14.0))
        .py(px(11.0))
        .rounded(px(theme::RADIUS_CARD_LG))
        .bg(pal.accent_soft)
        .border_1()
        .border_color(pal.accent_border)
        .items_center()
        .justify_between()
        .gap(px(10.0))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .size(px(32.0))
                        .rounded(px(9.0))
                        .bg(pal.elevated_bg)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            theme::icon(AppIcon::QrCode)
                                .size(px(16.0))
                                .text_color(pal.accent),
                        ),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_semibold()
                                .text_color(pal.text_primary)
                                .child("尚未登录小米账号"),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(pal.text_secondary)
                                .child("扫码登录后自动连接同账号手机和平板"),
                        ),
                ),
        )
        .child(
            Button::new("home-login-cta")
                .primary()
                .label("扫码登录")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.navigate_to(NavPage::Account, window, cx);
                    this.start_qr_login(cx);
                })),
        )
}

fn render_inline_toast(note: &str, pal: Palette) -> impl IntoElement {
    h_flex()
        .px(px(14.0))
        .py(px(7.0))
        .rounded_full()
        .bg(pal.elevated_bg)
        .border_1()
        .border_color(pal.border)
        .shadow(pal.card_shadows())
        .items_center()
        .gap(px(6.0))
        .child(
            theme::icon(AppIcon::Info)
                .size(px(13.0))
                .text_color(pal.accent),
        )
        .child(
            div()
                .text_size(px(12.0))
                .text_color(pal.text_secondary)
                .child(note.to_string()),
        )
}

fn render_live_transfer_card(
    app: &HyperDropApp,
    pal: Palette,
    cx: &mut Context<HyperDropApp>,
) -> Option<impl IntoElement> {
    let tr = app.transfer.as_ref()?;
    let ratio = if tr.total > 0 {
        (tr.transferred as f32 / tr.total as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let pct = (ratio * 100.0).round() as u32;
    let is_outgoing = tr.direction.starts_with("发送");
    let (bar_bg, icon_name, icon_color, border_color) = if tr.failed {
        (pal.red, AppIcon::CircleAlert, pal.red, pal.red_border)
    } else if tr.cancelled {
        (pal.amber, AppIcon::X, pal.amber, pal.amber_border)
    } else if tr.done {
        (pal.green, AppIcon::CircleCheck, pal.green, pal.green_border)
    } else {
        (
            pal.accent,
            if is_outgoing {
                AppIcon::Upload
            } else {
                AppIcon::Download
            },
            pal.accent,
            pal.accent_border,
        )
    };
    let title_line = if tr.done {
        if !tr.failed && !tr.cancelled && tr.total > 1 {
            format!(
                "{} · {} ({})",
                tr.direction,
                tr.status,
                format_bytes(tr.transferred)
            )
        } else {
            format!("{} · {}", tr.direction, tr.status)
        }
    } else {
        format!("{} · {}", tr.direction, tr.filename)
    };
    let detail_left = if tr.total > 1 {
        format!(
            "{} · {} / {}",
            tr.status,
            format_bytes(tr.transferred),
            format_bytes(tr.total)
        )
    } else {
        tr.status.clone()
    };
    let speed_label = tr
        .speed_bps
        .filter(|&bps| !tr.done && bps > 0)
        .map(format_speed);
    let cancel_label = if is_outgoing { "取消发送" } else { "取消接收" };
    let fill_ratio = if tr.cancelled {
        0.0
    } else if tr.done {
        1.0
    } else {
        ratio.max(0.04)
    };

    Some(
        v_flex()
            .w_full()
            .px(px(16.0))
            .py(px(12.0))
            .gap(px(8.0))
            .rounded(px(theme::RADIUS_CARD_LG))
            .bg(pal.elevated_bg)
            .border_1()
            .border_color(border_color)
            .shadow(pal.card_shadows())
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                theme::icon(icon_name)
                                    .flex_shrink_0()
                                    .size(px(15.0))
                                    .text_color(icon_color),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(px(12.5))
                                    .font_semibold()
                                    .text_color(pal.text_primary)
                                    .child(title_line),
                            ),
                    )
                    .when(!tr.done, |el| {
                        el.child(
                            h_flex()
                                .id("home-cancel-transfer")
                                .flex_shrink_0()
                                .h(px(26.0))
                                .px(px(10.0))
                                .rounded_full()
                                .bg(pal.red_soft)
                                .border_1()
                                .border_color(pal.red_border)
                                .items_center()
                                .gap(px(4.0))
                                .cursor_pointer()
                                .text_size(px(11.5))
                                .font_semibold()
                                .text_color(pal.red)
                                .hover(move |s| s.border_color(pal.red))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.cancel_transfer(cx);
                                }))
                                .child(
                                    theme::icon(AppIcon::X)
                                        .size(px(11.5))
                                        .text_color(pal.red),
                                )
                                .child(cancel_label),
                        )
                    })
                    .when(tr.done, |el| {
                        el.child(
                            div()
                                .id("home-dismiss-transfer")
                                .flex_shrink_0()
                                .size(px(24.0))
                                .rounded_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(move |s| s.bg(pal.subtle_btn_hover))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.transfer = None;
                                    cx.notify();
                                }))
                                .child(
                                    theme::icon(AppIcon::X)
                                        .size(px(12.0))
                                        .text_color(pal.text_muted),
                                ),
                        )
                    }),
            )
            .child(
                div()
                    .w_full()
                    .h(px(5.0))
                    .rounded_full()
                    .bg(pal.card_subtle)
                    .overflow_hidden()
                    .when(fill_ratio > 0.0, |el| {
                        el.child(
                            div()
                                .h_full()
                                .w(gpui_kit::relative(fill_ratio))
                                .rounded_full()
                                .bg(bar_bg),
                        )
                    }),
            )
            .when(!tr.done, |el| {
                el.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .gap(px(10.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(11.5))
                                .text_color(pal.text_secondary)
                                .child(detail_left),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(5.0))
                                .when_some(speed_label, |row, spd| {
                                    row.child(
                                        div()
                                            .text_size(px(12.0))
                                            .font_semibold()
                                            .text_color(pal.accent)
                                            .child(spd),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(pal.text_muted)
                                            .child("·"),
                                    )
                                })
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_semibold()
                                        .text_color(pal.text_primary)
                                        .child(format!("{pct}%")),
                                ),
                        ),
                )
            }),
    )
}

fn render_drop_zone_card(
    app: &HyperDropApp,
    pal: Palette,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    let mut card = v_flex()
        .id("home-drop-zone")
        .w_full()
        .rounded(px(theme::RADIUS_CARD_LG))
        .bg(pal.elevated_bg)
        .border_1()
        .border_color(if app.send_queue.is_empty() {
            pal.border
        } else {
            pal.accent_border
        })
        .shadow(pal.card_shadows())
        .p(px(14.0))
        .gap(px(10.0))
        .drag_over::<ExternalPaths>(move |s, _, _, _| {
            s.bg(pal.drop_soft)
                .border_2()
                .border_color(pal.drop_border)
        })
        .on_drop::<ExternalPaths>(cx.listener(|this, paths: &ExternalPaths, window, cx| {
            cx.stop_propagation();
            this.handle_general_file_drop(paths.paths(), window, cx);
        }));

    if app.send_queue.is_empty() {
        card = card.child(
            h_flex()
                .w_full()
                .px(px(12.0))
                .py(px(10.0))
                .rounded(px(theme::RADIUS_CARD_SM))
                .bg(pal.card_subtle)
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(9.0))
                        .child(
                            theme::icon(AppIcon::Upload)
                                .size(px(16.0))
                                .text_color(pal.accent),
                        )
                        .child(
                            div()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(12.5))
                                .font_medium()
                                .text_color(pal.text_secondary)
                                .child("拖入文件到上方设备直传，或拖到此处选择目标设备"),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(6.0))
                        .child(action_chip(
                            "home-clip-image",
                            AppIcon::Image,
                            "发剪贴板图",
                            false,
                            pal,
                            cx.listener(|this, _, window, cx| {
                                this.open_clipboard_image_review(window, cx);
                            }),
                        ))
                        .child(action_chip(
                            "home-paste-clip",
                            AppIcon::ClipboardPaste,
                            "粘贴",
                            false,
                            pal,
                            cx.listener(|this, _, window, cx| {
                                this.paste_from_clipboard_into_queue(window, cx);
                            }),
                        )),
                ),
        );
    } else {
        let total_size: u64 = app
            .send_queue
            .iter()
            .filter_map(|p| std::fs::metadata(p).ok().map(|m| m.len()))
            .sum();
        let summary_label = if total_size > 0 {
            format!(
                "暂存区 {} 项（{}）· 点击上方设备卡片立即发送",
                app.send_queue.len(),
                format_bytes(total_size)
            )
        } else {
            format!(
                "暂存区 {} 项 · 点击上方设备卡片立即发送",
                app.send_queue.len()
            )
        };

        card = card
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(12.5))
                            .font_semibold()
                            .text_color(pal.accent)
                            .child(summary_label),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(action_chip(
                                "home-stage-add-files",
                                AppIcon::Plus,
                                "添加文件",
                                false,
                                pal,
                                cx.listener(|this, _, window, cx| {
                                    this.pick_files_async(window, cx, None);
                                }),
                            ))
                            .child(action_chip(
                                "home-stage-clear",
                                AppIcon::Trash,
                                "清空",
                                false,
                                pal,
                                cx.listener(|this, _, _, cx| {
                                    this.send_queue.clear();
                                    cx.notify();
                                }),
                            )),
                    ),
            )
            .child(render_staged_chips(&app.send_queue, pal, "home", cx));
    }

    if let Some(note) = &app.inline_notice {
        card = card.child(
            div()
                .text_size(px(11.5))
                .text_color(pal.text_secondary)
                .child(note.clone()),
        );
    }

    card
}

pub fn render_staged_chips(
    files: &[PathBuf],
    pal: Palette,
    id_prefix: &'static str,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    let mut wrap = div().w_full().flex().flex_wrap().gap(px(6.0));
    for (idx, path) in files.iter().take(12).enumerate() {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        let is_dir = path.is_dir();
        wrap = wrap.child(
            h_flex()
                .max_w(px(200.0))
                .px(px(9.0))
                .py(px(4.5))
                .rounded_full()
                .bg(pal.card_subtle)
                .border_1()
                .border_color(pal.border)
                .items_center()
                .gap(px(5.0))
                .child(
                    theme::icon(if is_dir { AppIcon::Folder } else { AppIcon::File })
                        .size(px(12.0))
                        .text_color(pal.accent),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(11.5))
                        .text_color(pal.text_primary)
                        .child(name),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("{id_prefix}-rm-chip-{idx}")))
                        .h(px(16.0))
                        .w(px(16.0))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(move |s| s.bg(pal.subtle_btn_hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if idx < this.send_queue.len() {
                                this.send_queue.remove(idx);
                                cx.notify();
                            }
                        }))
                        .child(
                            theme::icon(AppIcon::X)
                                .size(px(10.0))
                                .text_color(pal.text_muted),
                        ),
                ),
        );
    }
    if files.len() > 12 {
        wrap = wrap.child(
            div()
                .px(px(9.0))
                .py(px(4.5))
                .rounded_full()
                .bg(pal.accent_soft)
                .text_size(px(11.0))
                .font_semibold()
                .text_color(pal.accent)
                .child(format!("+{} 项", files.len() - 12)),
        );
    }
    wrap
}

fn render_recent_transfers_card(
    app: &HyperDropApp,
    pal: Palette,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    let want_sent = app.recent_tab == RecentTab::Sent;
    let items: Vec<_> = app
        .history
        .iter()
        .filter(|r| r.is_sent == want_sent)
        .take(5)
        .cloned()
        .collect();

    let mut card = v_flex()
        .w_full()
        .rounded(px(theme::RADIUS_CARD_LG))
        .bg(pal.elevated_bg)
        .border_1()
        .border_color(pal.border)
        .shadow(pal.card_shadows())
        .overflow_hidden()
        .child(
            h_flex()
                .w_full()
                .px(px(16.0))
                .py(px(11.0))
                .border_b_1()
                .border_color(pal.divider)
                .items_center()
                .justify_between()
                .child(
                    h_flex()
                        .p(px(2.5))
                        .rounded_full()
                        .bg(pal.list_control)
                        .gap(px(2.0))
                        .child(recent_tab_pill(
                            "recent-tab-recv",
                            "最近收到",
                            app.recent_tab == RecentTab::Received,
                            pal,
                            cx.listener(|this, _, _, cx| {
                                this.recent_tab = RecentTab::Received;
                                cx.notify();
                            }),
                        ))
                        .child(recent_tab_pill(
                            "recent-tab-sent",
                            "最近发送",
                            app.recent_tab == RecentTab::Sent,
                            pal,
                            cx.listener(|this, _, _, cx| {
                                this.recent_tab = RecentTab::Sent;
                                cx.notify();
                            }),
                        )),
                )
                .child(
                    div()
                        .id("recent-open-all")
                        .px(px(8.0))
                        .py(px(4.0))
                        .rounded_full()
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(3.0))
                        .text_size(px(12.0))
                        .text_color(pal.text_secondary)
                        .hover(move |s| s.bg(pal.subtle_btn_bg).text_color(pal.text_primary))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.navigate_to(NavPage::History, window, cx);
                        }))
                        .child("全部历史")
                        .child(
                            theme::icon(AppIcon::ChevronRight)
                                .size(px(13.0))
                                .text_color(pal.text_muted),
                        ),
                ),
        );

    if items.is_empty() {
        return card.child(
            h_flex()
                .w_full()
                .py(px(24.0))
                .px(px(16.0))
                .items_center()
                .justify_center()
                .gap(px(7.0))
                .child(
                    theme::icon(AppIcon::Clock)
                        .size(px(15.0))
                        .text_color(pal.text_muted),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(pal.text_muted)
                        .child(if want_sent {
                            "暂无最近发送记录"
                        } else {
                            "暂无最近收到记录"
                        }),
                ),
        );
    }

    let count = items.len();
    for (idx, rec) in items.into_iter().enumerate() {
        let open_path = rec.path.clone();
        let reveal_path = rec.path.clone();
        let meta = if rec.failed {
            format!("{} · 失败", rec.peer_name)
        } else if rec.bytes > 0 {
            format!(
                "{} · {} · {}",
                rec.peer_name,
                format_bytes(rec.bytes),
                theme::format_relative_time(rec.timestamp_secs)
            )
        } else {
            format!(
                "{} · {}",
                rec.peer_name,
                theme::format_relative_time(rec.timestamp_secs)
            )
        };

        let mut row = h_flex()
            .w_full()
            .px(px(16.0))
            .py(px(10.0))
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .hover(move |s| s.bg(pal.card_hover));

        if idx + 1 < count {
            row = row.border_b_1().border_color(pal.divider);
        }

        row = row
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(11.0))
                    .child(
                        div()
                            .size(px(34.0))
                            .flex_shrink_0()
                            .rounded(px(9.0))
                            .bg(if rec.failed {
                                pal.red_soft
                            } else if rec.is_sent {
                                pal.accent_soft
                            } else {
                                pal.green_soft
                            })
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                theme::icon(if rec.failed {
                                    AppIcon::CircleAlert
                                } else if rec.is_sent {
                                    AppIcon::ArrowUpRight
                                } else {
                                    AppIcon::ArrowDownLeft
                                })
                                .size(px(15.0))
                                .text_color(if rec.failed {
                                    pal.red
                                } else if rec.is_sent {
                                    pal.accent
                                } else {
                                    pal.green_text
                                }),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.0))
                            .child(
                                div()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(px(13.0))
                                    .font_medium()
                                    .text_color(pal.text_primary)
                                    .child(rec.display_title()),
                            )
                            .child(
                                div()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(px(11.5))
                                    .text_color(if rec.failed { pal.red } else { pal.text_muted })
                                    .child(meta),
                            ),
                    ),
            )
            .when(!rec.failed, |el| {
                el.child(
                    h_flex()
                        .items_center()
                        .gap(px(4.0))
                        .child(icon_action_btn(
                            format!("recent-open-{idx}"),
                            AppIcon::ExternalLink,
                            pal,
                            cx.listener(move |_, _, _, cx| {
                                if open_path.exists() {
                                    cx.open_with_system(&open_path);
                                }
                            }),
                        ))
                        .child(icon_action_btn(
                            format!("recent-reveal-{idx}"),
                            AppIcon::FolderOpen,
                            pal,
                            cx.listener(move |_, _, _, cx| {
                                if reveal_path.exists() {
                                    cx.reveal_path(&reveal_path);
                                }
                            }),
                        )),
                )
            });

        card = card.child(row);
    }

    card
}

fn recent_tab_pill(
    id: &'static str,
    label: &'static str,
    active: bool,
    pal: Palette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    let mut el = div()
        .id(id)
        .h(px(25.0))
        .px(px(11.0))
        .rounded_full()
        .flex()
        .items_center()
        .cursor_pointer()
        .text_size(px(12.0))
        .on_click(on_click);

    if active {
        el = el
            .bg(pal.segmented_active_bg)
            .font_semibold()
            .text_color(pal.text_primary);
    } else {
        el = el
            .text_color(pal.text_secondary)
            .hover(move |s| s.text_color(pal.text_primary));
    }

    el.child(label)
}

pub fn action_chip(
    id: &'static str,
    icon_name: AppIcon,
    label: &'static str,
    primary: bool,
    pal: Palette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    let mut el = div()
        .id(id)
        .flex_shrink_0()
        .h(px(29.0))
        .px(px(11.0))
        .rounded_full()
        .flex()
        .items_center()
        .gap(px(5.0))
        .cursor_pointer()
        .whitespace_nowrap()
        .text_size(px(12.0))
        .font_medium()
        .on_click(on_click);

    if primary {
        el = el
            .bg(pal.accent)
            .text_color(pal.accent_fg)
            .hover(move |s| s.bg(pal.accent_hover));
    } else {
        el = el
            .bg(pal.subtle_btn_bg)
            .text_color(pal.text_primary)
            .hover(move |s| s.bg(pal.subtle_btn_hover));
    }

    el.child(
        theme::icon(icon_name)
            .size(px(13.0))
            .text_color(if primary { pal.accent_fg } else { pal.text_secondary }),
    )
    .child(label)
}

pub fn icon_action_btn(
    id: String,
    icon_name: AppIcon,
    pal: Palette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(SharedString::from(id))
        .h(px(28.0))
        .w(px(28.0))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(pal.subtle_btn_hover))
        .on_click(on_click)
        .child(
            theme::icon(icon_name)
                .size(px(13.5))
                .text_color(pal.text_secondary),
        )
}
