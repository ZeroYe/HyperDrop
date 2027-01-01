//! Pure GPUI vector radar widget & clean list view for nearby Xiaomi devices.
//! Supports per-device live circular progress arcs, click-to-send (or native async pick-and-send),
//! and direct drag-and-drop onto individual device nodes.
use super::{HyperDropApp, NavPage, theme::{self, AppIcon, Palette}};
use crate::daemon::{TransferSnapshot, format_speed};
use gpui_kit::{
    Context, ExternalPaths, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    PathBuilder, StatefulInteractiveElement as _, Styled as _, Window, canvas, div, point,
    prelude::FluentBuilder as _, px,
    component::{
        StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex, v_flex,
    },
};
use hyperdrop_core::discovery::DeviceEndpoint;
use std::f32::consts::PI;

pub const RADAR_STAGE_W: f32 = 372.0;
pub const RADAR_STAGE_H: f32 = 256.0;
const RADAR_CENTER_X: f32 = RADAR_STAGE_W * 0.5;
const RADAR_CENTER_Y: f32 = 114.0;
const RADAR_ORBIT_RX: f32 = 126.0;
const RADAR_ORBIT_RY: f32 = 84.0;
const RADAR_NODE_W: f32 = 112.0;
const MAX_RADAR_DEVICES: usize = 6;

/// Compute well-balanced `(x, y)` coordinates on the radar ellipse for up to 6 devices.
pub fn compute_orbit_positions(count: usize, width: f32, height: f32) -> Vec<(f32, f32)> {
    let n = count.min(MAX_RADAR_DEVICES);
    if n == 0 {
        return Vec::new();
    }
    let cx = width * 0.5;
    let cy = (height * (RADAR_CENTER_Y / RADAR_STAGE_H)).min(RADAR_CENTER_Y);
    let rx = (width * (RADAR_ORBIT_RX / RADAR_STAGE_W)).min(RADAR_ORBIT_RX);
    let ry = (height * (RADAR_ORBIT_RY / RADAR_STAGE_H)).min(RADAR_ORBIT_RY);

    let angles_deg: Vec<f32> = match n {
        1 => vec![-32.0],
        2 => vec![-148.0, -32.0],
        3 => vec![-146.0, -34.0, 90.0],
        4 => vec![-142.0, -38.0, 38.0, 142.0],
        5 => vec![-144.0, -90.0, -36.0, 44.0, 136.0],
        _ => vec![-144.0, -90.0, -36.0, 36.0, 90.0, 144.0],
    };

    angles_deg
        .into_iter()
        .map(|deg| {
            let rad = deg * PI / 180.0;
            (cx + rx * rad.cos(), cy + ry * rad.sin())
        })
        .collect()
}

/// Build a smooth stroked circle or partial arc path in window coordinates.
fn build_arc_path(
    center_x: f32,
    center_y: f32,
    radius: f32,
    start_rad: f32,
    sweep_rad: f32,
    stroke_width: f32,
    segments: usize,
) -> Option<gpui_kit::Path> {
    if radius <= 0.5 || sweep_rad.abs() < 0.01 || segments < 2 {
        return None;
    }
    let mut builder = PathBuilder::stroke(px(stroke_width));
    for i in 0..=segments {
        let t = i as f32 / segments as f32;
        let angle = start_rad + sweep_rad * t;
        let pt = point(
            px(center_x + radius * angle.cos()),
            px(center_y + radius * angle.sin()),
        );
        if i == 0 {
            builder.move_to(pt);
        } else {
            builder.line_to(pt);
        }
    }
    builder.build().ok()
}

fn peer_transfer_state(
    transfer: Option<&TransferSnapshot>,
    dev: &DeviceEndpoint,
) -> Option<(f32, bool, bool, Option<u64>)> {
    let tr = transfer?;
    if tr.cancelled || tr.peer_key != Some((dev.ip, dev.port)) {
        return None;
    }
    let ratio = if tr.total > 0 {
        (tr.transferred as f32 / tr.total as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    Some((ratio, tr.done, tr.failed, tr.speed_bps))
}

/// Header row (`附近的设备 N` + `雷达 | 列表` toggle + refresh icon) shared by Home and Send windows.
pub fn render_nearby_header(
    app: &HyperDropApp,
    pal: Palette,
    id_prefix: &'static str,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    let list_mode = app.config.prefer_list_view;
    let total = app.devices.len();
    let online = app.connected_peers.len();
    let show_mirror_btn =
        !app.is_send_window && app.account.is_some() && app.is_mirror_plugin_ready() && total > 0;
    let radar_ring_target: Option<((std::net::Ipv4Addr, u16), bool)> = if !list_mode
        && !app.is_send_window
    {
        app.connected_peers.iter().find_map(|&key| {
            app.phone_statuses
                .get(&key)
                .and_then(|s| s.ringing)
                .map(|ringing| (key, ringing))
        })
    } else {
        None
    };

    h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .child(
            h_flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_semibold()
                        .text_color(pal.text_primary)
                        .child("附近的设备"),
                )
                .child(
                    div()
                        .px(px(7.0))
                        .py(px(1.5))
                        .rounded_full()
                        .bg(if total > 0 { pal.accent_soft } else { pal.card_subtle })
                        .text_size(px(11.0))
                        .font_semibold()
                        .text_color(if total > 0 { pal.accent } else { pal.text_muted })
                        .child(if online > 0 {
                            format!("{online}/{total} 在线")
                        } else {
                            format!("{total}")
                        }),
                ),
        )
        .child(
            h_flex()
                .items_center()
                .gap(px(6.0))
                .when_some(radar_ring_target, |el, (ring_key, is_ringing)| {
                    let ring_bg = if is_ringing { pal.amber_soft } else { pal.card_bg };
                    let ring_border = if is_ringing { pal.amber_border } else { pal.border };
                    let ring_fg = if is_ringing { pal.amber } else { pal.text_primary };
                    let ring_icon = if is_ringing { AppIcon::BellRing } else { AppIcon::Bell };
                    let next_enabled = !is_ringing;
                    el.child(
                        div()
                            .id(gpui_kit::SharedString::from(format!(
                                "{id_prefix}-quick-ring"
                            )))
                            .h(px(28.0))
                            .px(px(9.0))
                            .rounded(px(8.0))
                            .bg(ring_bg)
                            .border_1()
                            .border_color(ring_border)
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .font_semibold()
                            .text_color(ring_fg)
                            .hover(move |s| s.bg(pal.card_hover))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_ring_phone(ring_key, next_enabled, cx);
                            }))
                            .child(
                                theme::icon(ring_icon)
                                    .size(px(12.0))
                                    .text_color(ring_fg),
                            )
                            .child(if is_ringing { "停止响铃" } else { "响铃" }),
                    )
                })
                .when(show_mirror_btn, |el| {
                    el.child(
                        div()
                            .id(gpui_kit::SharedString::from(format!(
                                "{id_prefix}-quick-mirror"
                            )))
                            .h(px(28.0))
                            .px(px(9.0))
                            .rounded(px(8.0))
                            .bg(pal.accent_soft)
                            .border_1()
                            .border_color(pal.accent_border)
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .font_semibold()
                            .text_color(pal.accent)
                            .hover(move |s| s.bg(pal.card_hover))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.launch_mirror(None, None, cx);
                            }))
                            .child(
                                theme::icon(AppIcon::MonitorPlay)
                                    .size(px(12.5))
                                    .text_color(pal.accent),
                            )
                            .child("投屏"),
                    )
                })
                .child(
                    h_flex()
                        .p(px(2.0))
                        .rounded(px(8.0))
                        .bg(pal.card_subtle)
                        .border_1()
                        .border_color(pal.border)
                        .child(view_mode_pill(
                            format!("{id_prefix}-view-radar"),
                            AppIcon::Radar,
                            "雷达",
                            !list_mode,
                            pal,
                            cx.listener(|this, _, _, cx| {
                                if this.config.prefer_list_view {
                                    this.config.prefer_list_view = false;
                                    this.save_config();
                                    cx.notify();
                                }
                            }),
                        ))
                        .child(view_mode_pill(
                            format!("{id_prefix}-view-list"),
                            AppIcon::List,
                            "列表",
                            list_mode,
                            pal,
                            cx.listener(|this, _, _, cx| {
                                if !this.config.prefer_list_view {
                                    this.config.prefer_list_view = true;
                                    this.save_config();
                                    cx.notify();
                                }
                            }),
                        )),
                )
                .child(
                    div()
                        .id(gpui_kit::SharedString::from(format!("{id_prefix}-refresh")))
                        .h(px(28.0))
                        .w(px(28.0))
                        .rounded(px(8.0))
                        .bg(pal.card_bg)
                        .border_1()
                        .border_color(pal.border)
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(move |s| s.bg(pal.card_hover))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.refresh_devices();
                            cx.notify();
                        }))
                        .child(
                            theme::icon(AppIcon::RefreshCw)
                                .size(px(13.0))
                                .text_color(pal.text_secondary),
                        ),
                ),
        )
}

fn view_mode_pill(
    id: String,
    icon_name: AppIcon,
    label: &'static str,
    active: bool,
    pal: Palette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    let mut el = div()
        .id(gpui_kit::SharedString::from(id))
        .h(px(24.0))
        .px(px(8.0))
        .rounded(px(6.0))
        .flex()
        .items_center()
        .gap(px(4.0))
        .cursor_pointer()
        .text_size(px(11.5))
        .on_click(on_click);

    if active {
        el = el
            .bg(pal.card_bg)
            .font_semibold()
            .text_color(pal.accent)
            .shadow_xs();
    } else {
        el = el
            .text_color(pal.text_muted)
            .hover(move |s| s.text_color(pal.text_primary));
    }

    el.child(
        theme::icon(icon_name)
            .size(px(12.0))
            .text_color(if active { pal.accent } else { pal.text_muted }),
    )
    .child(label)
}

/// Render either the interactive vector Radar card or the structured Device List card.
pub fn render_nearby_devices(
    app: &HyperDropApp,
    pal: Palette,
    id_prefix: &'static str,
    cx: &mut Context<HyperDropApp>,
) -> gpui_kit::AnyElement {
    if app.config.prefer_list_view {
        render_device_list_card(app, pal, id_prefix, cx).into_any_element()
    } else {
        render_radar_card(app, pal, id_prefix, cx).into_any_element()
    }
}

pub(crate) fn render_radar_card(
    app: &HyperDropApp,
    pal: Palette,
    id_prefix: &'static str,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    let visible_devices: Vec<DeviceEndpoint> = app
        .devices
        .iter()
        .take(MAX_RADAR_DEVICES)
        .cloned()
        .collect();
    let overflow_count = app.devices.len().saturating_sub(MAX_RADAR_DEVICES);
    let positions = compute_orbit_positions(visible_devices.len(), RADAR_STAGE_W, RADAR_STAGE_H);

    // Precompute any active per-peer progress arcs for the vector canvas paint pass.
    let progress_arcs: Vec<(f32, f32, f32, Hsla)> = visible_devices
        .iter()
        .zip(positions.iter())
        .filter_map(|(dev, &(nx, ny))| {
            let (ratio, done, failed, _) = peer_transfer_state(app.transfer.as_ref(), dev)?;
            if done {
                return None;
            }
            let color = if failed { pal.red } else { pal.accent };
            Some((nx, ny, ratio.max(0.06), color))
        })
        .collect();

    let ring_color = pal.radar_ring;
    let accent_glow = pal.accent.opacity(if pal.is_dark { 0.16 } else { 0.10 });
    let track_color = pal.border;

    let radar_canvas = canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let cx = ox + RADAR_CENTER_X;
            let cy = oy + RADAR_CENTER_Y;

            // Concentric radar rings with gentle outer fade.
            let rings = [
                (44.0, ring_color.opacity(0.95), 1.15),
                (78.0, ring_color.opacity(0.68), 1.05),
                (110.0, ring_color.opacity(0.42), 1.0),
            ];
            for (r, color, width) in rings {
                if let Some(path) = build_arc_path(cx, cy, r, 0.0, 2.0 * PI, width, 72) {
                    window.paint_path(path, color);
                }
            }
            // Subtle accent halo ring around local hub.
            if let Some(path) = build_arc_path(cx, cy, 29.0, 0.0, 2.0 * PI, 2.2, 48) {
                window.paint_path(path, accent_glow);
            }

            // Live circular transfer progress arcs directly around active peer nodes.
            for (nx, ny, ratio, color) in &progress_arcs {
                let px_x = ox + *nx;
                let px_y = oy + *ny;
                if let Some(bg_ring) = build_arc_path(px_x, px_y, 26.5, 0.0, 2.0 * PI, 2.6, 48) {
                    window.paint_path(bg_ring, track_color);
                }
                let sweep = 2.0 * PI * ratio.clamp(0.04, 1.0);
                if let Some(fg_arc) =
                    build_arc_path(px_x, px_y, 26.5, -PI * 0.5, sweep, 2.8, 48)
                {
                    window.paint_path(fg_arc, *color);
                }
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full();

    let mut stage = div()
        .relative()
        .w(px(RADAR_STAGE_W))
        .h(px(RADAR_STAGE_H))
        .child(radar_canvas);

    // Center hub ("本机").
    let is_online = app.account.is_some();
    stage = stage.child(
        div()
            .absolute()
            .left(px(RADAR_CENTER_X - 36.0))
            .top(px(RADAR_CENTER_Y - 22.0))
            .w(px(72.0))
            .child(
                v_flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        div()
                            .relative()
                            .h(px(44.0))
                            .w(px(44.0))
                            .rounded_full()
                            .bg(pal.accent_soft)
                            .border_1()
                            .border_color(pal.accent_border)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                theme::icon(AppIcon::Monitor)
                                    .size(px(20.0))
                                    .text_color(pal.accent),
                            )
                            .child(
                                div()
                                    .absolute()
                                    .right(px(1.0))
                                    .bottom(px(1.0))
                                    .h(px(10.0))
                                    .w(px(10.0))
                                    .rounded_full()
                                    .bg(if is_online { pal.green } else { pal.amber })
                                    .border_2()
                                    .border_color(pal.card_bg),
                            ),
                    )
                    .child(
                        div()
                            .px(px(7.0))
                            .py(px(1.0))
                            .rounded_full()
                            .bg(pal.card_bg)
                            .text_size(px(11.0))
                            .font_semibold()
                            .text_color(pal.text_secondary)
                            .child("本机"),
                    ),
            ),
    );

    // Orbiting Xiaomi device nodes.
    for (idx, (dev, (nx, ny))) in visible_devices.into_iter().zip(positions).enumerate() {
        let peer_key = (dev.ip, dev.port);
        let connected = app.connected_peers.contains(&peer_key);
        let phone_status = app.phone_statuses.get(&peer_key).copied();
        let transfer_info = peer_transfer_state(app.transfer.as_ref(), &dev);
        let status_caption = match transfer_info {
            Some((ratio, false, false, Some(bps))) if bps > 0 => {
                format!("{}% · {}", (ratio * 100.0).round() as u32, format_speed(bps))
            }
            Some((ratio, false, false, _)) => format!("{}%", (ratio * 100.0).round() as u32),
            Some((_, true, false, _)) => "已完成".to_string(),
            Some((_, true, true, _)) => "失败".to_string(),
            _ if connected => {
                if !app.send_queue.is_empty() {
                    format!("发 {} 项", app.send_queue.len())
                } else if phone_status.and_then(|s| s.ringing) == Some(true) {
                    "正在响铃…".to_string()
                } else if let Some(bat) = phone_status.and_then(|s| s.battery) {
                    if bat.charging {
                        format!("⚡ {}%", bat.percent)
                    } else {
                        format!("电量 {}%", bat.percent)
                    }
                } else {
                    "点击发送".to_string()
                }
            }
            _ => "等待连接".to_string(),
        };
        let caption_color = match transfer_info {
            Some((_, false, false, _)) => pal.accent,
            Some((_, true, false, _)) => pal.green_text,
            Some((_, true, true, _)) => pal.red,
            _ if connected && phone_status.and_then(|s| s.ringing) == Some(true) => pal.amber,
            _ if connected
                && phone_status
                    .and_then(|s| s.battery)
                    .is_some_and(|b| !b.charging && b.percent <= 20) =>
            {
                pal.red
            }
            _ if connected => pal.accent,
            _ => pal.text_muted,
        };
        let show_done_check = matches!(transfer_info, Some((_, true, false, _)));
        let has_issue = app.peer_errors.contains_key(&peer_key);
        let dev_click = dev.clone();
        let dev_drop = dev.clone();
        let has_queue = !app.send_queue.is_empty();

        stage = stage.child(
            div()
                .id(gpui_kit::SharedString::from(format!(
                    "{id_prefix}-radar-node-{idx}"
                )))
                .absolute()
                .left(px(nx - RADAR_NODE_W * 0.5))
                .top(px(ny - 23.0))
                .w(px(RADAR_NODE_W))
                .cursor_pointer()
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
                    v_flex()
                        .items_center()
                        .gap(px(4.0))
                        .child(
                            div()
                                .relative()
                                .h(px(46.0))
                                .w(px(46.0))
                                .rounded_full()
                                .bg(if has_issue {
                                    pal.red_soft
                                } else if connected && has_queue {
                                    pal.accent_soft
                                } else {
                                    pal.card_bg
                                })
                                .border_1()
                                .border_color(if has_issue {
                                    pal.red_border
                                } else if connected {
                                    pal.accent_border
                                } else {
                                    pal.border
                                })
                                .shadow_sm()
                                .flex()
                                .items_center()
                                .justify_center()
                                .hover(move |s| s.bg(pal.accent_soft).border_color(pal.accent))
                                .child(
                                    theme::icon(theme::device_icon(dev.device_type))
                                        .size(px(21.0))
                                        .text_color(if has_issue {
                                            pal.red
                                        } else if connected {
                                            pal.accent
                                        } else {
                                            pal.text_secondary
                                        }),
                                )
                                .child(if has_issue {
                                    div()
                                        .id(gpui_kit::SharedString::from(format!(
                                            "{id_prefix}-radar-err-{idx}"
                                        )))
                                        .absolute()
                                        .right(px(-4.0))
                                        .top(px(-4.0))
                                        .h(px(18.0))
                                        .w(px(18.0))
                                        .rounded_full()
                                        .bg(pal.red)
                                        .border_2()
                                        .border_color(pal.card_bg)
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
                                                .size(px(10.0))
                                                .text_color(gpui_kit::rgb(0xFFFFFF)),
                                        )
                                        .into_any_element()
                                } else if show_done_check {
                                    div()
                                        .absolute()
                                        .right(px(-2.0))
                                        .top(px(-2.0))
                                        .h(px(16.0))
                                        .w(px(16.0))
                                        .rounded_full()
                                        .bg(pal.green)
                                        .border_2()
                                        .border_color(pal.card_bg)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(
                                            theme::icon(AppIcon::Check)
                                                .size(px(9.0))
                                                .text_color(gpui_kit::rgb(0xFFFFFF)),
                                        )
                                        .into_any_element()
                                } else {
                                    div()
                                        .absolute()
                                        .right(px(1.0))
                                        .top(px(1.0))
                                        .h(px(10.0))
                                        .w(px(10.0))
                                        .rounded_full()
                                        .bg(if connected { pal.green } else { pal.amber })
                                        .border_2()
                                        .border_color(pal.card_bg)
                                        .into_any_element()
                                }),
                        )
                        .child(
                            v_flex()
                                .items_center()
                                .max_w(px(RADAR_NODE_W - 2.0))
                                .child(
                                    div()
                                        .max_w(px(RADAR_NODE_W - 2.0))
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(11.5))
                                        .font_semibold()
                                        .text_color(pal.text_primary)
                                        .child(dev.name),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.0))
                                        .text_color(caption_color)
                                        .child(status_caption),
                                ),
                        ),
                ),
        );
    }

    // Gentle footer status caption inside the radar card.
    let footer_hint = if app.account.is_none() {
        Some("登录小米账号后将自动扫描并连接同一局域网的小米设备")
    } else if app.devices.is_empty() {
        Some("正在监听局域网设备，请确认手机/平板处于同一 Wi-Fi 且开启小米互传")
    } else if !app.send_queue.is_empty() {
        Some("点击上方设备即可立即发送已选文件，或直接将文件拖到设备图标上")
    } else {
        None
    };

    let mut card = v_flex()
        .id(gpui_kit::SharedString::from(format!("{id_prefix}-radar-card")))
        .w_full()
        .rounded(px(pal.radius))
        .bg(pal.card_bg)
        .border_1()
        .border_color(pal.border)
        .items_center()
        .py(px(6.0))
        .on_drop::<ExternalPaths>(cx.listener(|this, paths: &ExternalPaths, window, cx| {
            cx.stop_propagation();
            this.handle_general_file_drop(paths.paths(), window, cx);
        }))
        .child(stage);

    if let Some(insp_key) = app.inspecting_peer_error
        && let Some(issue) = app.peer_errors.get(&insp_key)
    {
        let peer_name = app
            .devices
            .iter()
            .find(|d| (d.ip, d.port) == insp_key)
            .map(|d| d.name.as_str())
            .unwrap_or("设备");
        card = card.child(
            div()
                .w_full()
                .px(px(12.0))
                .pb(px(8.0))
                .child(render_device_issue_panel(
                    id_prefix, insp_key, peer_name, issue, pal, cx,
                )),
        );
    }

    if overflow_count > 0 {
        card = card.child(
            div()
                .pb(px(6.0))
                .child(
                    div()
                        .id(gpui_kit::SharedString::from(format!(
                            "{id_prefix}-radar-overflow"
                        )))
                        .h(px(24.0))
                        .px(px(10.0))
                        .rounded(px(6.0))
                        .bg(pal.card_subtle)
                        .border_1()
                        .border_color(pal.border)
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_size(px(11.0))
                        .font_semibold()
                        .text_color(pal.accent)
                        .hover(move |s| s.bg(pal.card_hover))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.config.prefer_list_view = true;
                            this.save_config();
                            cx.notify();
                        }))
                        .child(format!("还有 {overflow_count} 台设备 · 切换列表视图查看全部")),
                ),
        );
    } else if let Some(hint) = footer_hint {
        card = card.child(
            div()
                .px(px(14.0))
                .pb(px(8.0))
                .text_size(px(11.0))
                .text_color(pal.text_muted)
                .child(hint),
        );
    }

    card
}

/// Inline failure inspection card surfaced when clicking a device's red warning icon
/// (modeled on oplus-connect-gui's cast/device error details feedback).
pub(crate) fn render_device_issue_panel(
    id_prefix: &'static str,
    peer_key: (std::net::Ipv4Addr, u16),
    peer_name: &str,
    issue: &super::DeviceIssue,
    pal: Palette,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    h_flex()
        .w_full()
        .px(px(11.0))
        .py(px(9.0))
        .rounded(px(theme::RADIUS_CARD_SM))
        .bg(pal.red_soft)
        .border_1()
        .border_color(pal.red_border)
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .items_start()
                .gap(px(8.0))
                .child(
                    theme::icon(AppIcon::TriangleAlert)
                        .flex_shrink_0()
                        .mt(px(2.0))
                        .size(px(14.0))
                        .text_color(pal.red),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(theme::FONT_CAPTION))
                                .font_semibold()
                                .text_color(pal.red)
                                .child(format!("{peer_name} · {}", issue.title)),
                        )
                        .child(
                            div()
                                .text_size(px(theme::FONT_XS))
                                .text_color(pal.text_secondary)
                                .child(issue.detail.clone()),
                        ),
                ),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .id(gpui_kit::SharedString::from(format!(
                            "{id_prefix}-issue-diag-{}-{}",
                            peer_key.0, peer_key.1
                        )))
                        .h(px(24.0))
                        .px(px(8.0))
                        .rounded(px(6.0))
                        .bg(pal.card_bg)
                        .border_1()
                        .border_color(pal.border)
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .text_size(px(11.0))
                        .font_semibold()
                        .text_color(pal.text_primary)
                        .hover(move |s| s.bg(pal.card_hover))
                        .on_click(cx.listener(|this, _, window, cx| {
                            cx.stop_propagation();
                            this.navigate_to(NavPage::Diagnostics, window, cx);
                        }))
                        .child("诊断"),
                )
                .child(
                    div()
                        .id(gpui_kit::SharedString::from(format!(
                            "{id_prefix}-issue-close-{}-{}",
                            peer_key.0, peer_key.1
                        )))
                        .h(px(24.0))
                        .px(px(8.0))
                        .rounded(px(6.0))
                        .bg(pal.subtle_btn_bg)
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .text_size(px(11.0))
                        .font_semibold()
                        .text_color(pal.text_secondary)
                        .hover(move |s| s.bg(pal.subtle_btn_hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.dismiss_peer_error(peer_key, cx);
                        }))
                        .child("忽略"),
                ),
        )
}

pub(crate) fn render_device_list_card(
    app: &HyperDropApp,
    pal: Palette,
    id_prefix: &'static str,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    if app.devices.is_empty() {
        return v_flex()
            .id(gpui_kit::SharedString::from(format!("{id_prefix}-list-card")))
            .w_full()
            .rounded(px(theme::RADIUS_CARD_LG))
            .bg(pal.elevated_bg)
            .border_1()
            .border_color(pal.border)
            .shadow(pal.card_shadows())
            .overflow_hidden()
            .on_drop::<ExternalPaths>(cx.listener(|this, paths: &ExternalPaths, _window, cx| {
                this.add_paths_to_queue(paths.paths(), cx);
            }))
            .child(
                v_flex()
                    .w_full()
                    .py(px(36.0))
                    .px(px(16.0))
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .h(px(44.0))
                            .w(px(44.0))
                            .rounded_full()
                            .bg(pal.card_subtle)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                theme::icon(AppIcon::Wifi)
                                    .size(px(20.0))
                                    .text_color(pal.text_muted),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(theme::FONT_BODY))
                            .font_semibold()
                            .text_color(pal.text_primary)
                            .child(if app.account.is_none() {
                                "请先登录小米账号"
                            } else {
                                "暂未发现附近的小米设备"
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(theme::FONT_CAPTION))
                            .text_color(pal.text_muted)
                            .child(if app.account.is_none() {
                                "登录同账号后自动发现同一局域网内的手机与平板"
                            } else {
                                "请确保手机/平板与电脑在同一局域网，并开启小米互传"
                            }),
                    )
                    .when(app.account.is_none(), |el| {
                        el.child(
                            Button::new(gpui_kit::SharedString::from(format!(
                                "{id_prefix}-list-login"
                            )))
                            .primary()
                            .label("前往扫码登录")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.navigate_to(NavPage::Account, window, cx);
                                this.start_qr_login(cx);
                            })),
                        )
                    }),
            );
    }

    let mut stack = v_flex()
        .id(gpui_kit::SharedString::from(format!("{id_prefix}-list-card")))
        .w_full()
        .gap(px(10.0))
        .on_drop::<ExternalPaths>(cx.listener(|this, paths: &ExternalPaths, window, cx| {
            cx.stop_propagation();
            this.handle_general_file_drop(paths.paths(), window, cx);
        }));

    for (idx, dev) in app.devices.iter().enumerate() {
        let peer_key = (dev.ip, dev.port);
        let connected = app.connected_peers.contains(&peer_key);
        let is_selected = app.selected_peer == Some(peer_key);
        let peer_issue = app.peer_errors.get(&peer_key);
        let inspecting_issue = app.inspecting_peer_error == Some(peer_key) && peer_issue.is_some();
        let phone_status = app.phone_statuses.get(&peer_key).copied();
        let battery = phone_status.and_then(|s| s.battery);
        let ringing = phone_status.and_then(|s| s.ringing);
        let transfer_info = peer_transfer_state(app.transfer.as_ref(), dev);
        let dev_send = dev.clone();
        let dev_drop = dev.clone();
        let dev_conn = dev.clone();
        let dev_mirror = dev.clone();
        let can_mirror = !app.is_send_window
            && app.account.is_some()
            && app.is_mirror_plugin_ready()
            && (dev.device_type == 1 || dev.device_type == 2);
        let can_ring = !app.is_send_window && connected && ringing.is_some();
        let is_ringing = ringing == Some(true);
        let has_queue = !app.send_queue.is_empty();

        let send_label = match transfer_info {
            Some((ratio, false, false, Some(bps))) if bps > 0 => {
                format!("{}% · {}", (ratio * 100.0).round() as u32, format_speed(bps))
            }
            Some((ratio, false, false, _)) => format!("{}%", (ratio * 100.0).round() as u32),
            _ if has_queue => "立即发送".to_string(),
            _ => "发送文件".to_string(),
        };

        let card_bg = if is_selected {
            pal.selection_bg
        } else {
            pal.elevated_bg
        };
        let card_border = if peer_issue.is_some() {
            pal.red_border
        } else if is_selected {
            pal.accent_border
        } else {
            pal.border
        };

        let subline = format!(
            "{} · {} · 拖入文件直传",
            theme::device_kind_label(dev.device_type),
            dev.ip
        );

        let mut device_card = v_flex()
            .id(gpui_kit::SharedString::from(format!(
                "{id_prefix}-list-row-{idx}"
            )))
            .w_full()
            .px(px(16.0))
            .py(px(13.0))
            .gap(px(9.0))
            .rounded(px(theme::RADIUS_CARD_LG))
            .bg(card_bg)
            .border_1()
            .border_color(card_border)
            .shadow(pal.card_shadows())
            .cursor_pointer()
            .hover(move |s| {
                s.bg(if is_selected {
                    pal.selection_bg
                } else {
                    pal.card_hover
                })
            })
            .drag_over::<ExternalPaths>(move |s, _, _, _| {
                s.bg(pal.drop_soft)
                    .border_2()
                    .border_color(pal.drop_border)
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.select_peer(peer_key, cx);
            }))
            .on_drop::<ExternalPaths>(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                cx.stop_propagation();
                this.select_peer(peer_key, cx);
                this.send_dropped_files_to_device(dev_drop.clone(), paths.paths(), window, cx);
            }))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(10.0))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(11.0))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .relative()
                                    .h(px(40.0))
                                    .w(px(40.0))
                                    .rounded(px(11.0))
                                    .bg(if peer_issue.is_some() {
                                        pal.red_soft
                                    } else if connected {
                                        pal.accent_soft
                                    } else {
                                        pal.card_subtle
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        theme::icon(theme::device_icon(dev.device_type))
                                            .size(px(19.0))
                                            .text_color(if peer_issue.is_some() {
                                                pal.red
                                            } else if connected {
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
                                            .h(px(11.0))
                                            .w(px(11.0))
                                            .rounded_full()
                                            .bg(if peer_issue.is_some() {
                                                pal.red
                                            } else if connected {
                                                pal.green
                                            } else {
                                                pal.amber
                                            })
                                            .border_2()
                                            .border_color(pal.card_bg),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(3.0))
                                    .child(
                                        h_flex()
                                            .min_w_0()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .text_size(px(theme::FONT_BODY))
                                                    .font_semibold()
                                                    .text_color(pal.text_primary)
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .child(dev.name.clone()),
                                            )
                                            .child(
                                                h_flex()
                                                    .flex_shrink_0()
                                                    .px(px(6.5))
                                                    .py(px(1.5))
                                                    .rounded_full()
                                                    .bg(if connected {
                                                        pal.green_soft
                                                    } else {
                                                        pal.amber_soft
                                                    })
                                                    .items_center()
                                                    .gap(px(4.0))
                                                    .text_size(px(10.0))
                                                    .font_semibold()
                                                    .text_color(if connected {
                                                        pal.green_text
                                                    } else {
                                                        pal.amber
                                                    })
                                                    .child(
                                                        div()
                                                            .h(px(5.0))
                                                            .w(px(5.0))
                                                            .rounded_full()
                                                            .bg(if connected {
                                                                pal.green
                                                            } else {
                                                                pal.amber
                                                            }),
                                                    )
                                                    .child(if connected {
                                                        "Wi-Fi · 已连接"
                                                    } else {
                                                        "附近发现"
                                                    }),
                                            )
                                            .when_some(battery.filter(|_| connected), |el, bat| {
                                                let (bat_icon, bat_bg, bat_fg) = if bat.charging {
                                                    (AppIcon::BatteryCharging, pal.green_soft, pal.green_text)
                                                } else if bat.percent <= 20 {
                                                    (AppIcon::BatteryLow, pal.red_soft, pal.red)
                                                } else if bat.percent <= 60 {
                                                    (AppIcon::BatteryMedium, pal.card_subtle, pal.text_secondary)
                                                } else {
                                                    (AppIcon::BatteryFull, pal.card_subtle, pal.text_secondary)
                                                };
                                                el.child(
                                                    h_flex()
                                                        .flex_shrink_0()
                                                        .px(px(6.0))
                                                        .py(px(1.5))
                                                        .rounded_full()
                                                        .bg(bat_bg)
                                                        .items_center()
                                                        .gap(px(3.0))
                                                        .text_size(px(10.0))
                                                        .font_semibold()
                                                        .text_color(bat_fg)
                                                        .child(
                                                            theme::icon(bat_icon)
                                                                .size(px(11.0))
                                                                .text_color(bat_fg),
                                                        )
                                                        .child(format!("{}%", bat.percent)),
                                                )
                                            })
                                            .when(peer_issue.is_some(), |el| {
                                                el.child(
                                                    h_flex()
                                                        .id(gpui_kit::SharedString::from(format!(
                                                            "{id_prefix}-list-err-{idx}"
                                                        )))
                                                        .flex_shrink_0()
                                                        .h(px(20.0))
                                                        .px(px(6.0))
                                                        .rounded_full()
                                                        .bg(pal.red_soft)
                                                        .border_1()
                                                        .border_color(pal.red_border)
                                                        .items_center()
                                                        .gap(px(3.0))
                                                        .cursor_pointer()
                                                        .text_size(px(10.0))
                                                        .font_semibold()
                                                        .text_color(pal.red)
                                                        .hover(move |s| s.bg(pal.red_border))
                                                        .on_click(cx.listener(move |this, _, _, cx| {
                                                            cx.stop_propagation();
                                                            this.toggle_inspect_peer_error(peer_key, cx);
                                                        }))
                                                        .child(
                                                            theme::icon(AppIcon::TriangleAlert)
                                                                .size(px(11.0))
                                                                .text_color(pal.red),
                                                        )
                                                        .child(if inspecting_issue {
                                                            "收起原因"
                                                        } else {
                                                            "查看异常"
                                                        }),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .text_size(px(theme::FONT_XS))
                                            .text_color(pal.text_muted)
                                            .child(subline),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .items_center()
                            .gap(px(6.0))
                            .when(!connected && app.account.is_some(), |el| {
                                el.child(
                                    div()
                                        .id(gpui_kit::SharedString::from(format!(
                                            "{id_prefix}-list-conn-{idx}"
                                        )))
                                        .flex_shrink_0()
                                        .h(px(28.0))
                                        .px(px(10.0))
                                        .rounded_full()
                                        .bg(pal.subtle_btn_bg)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .whitespace_nowrap()
                                        .text_size(px(11.5))
                                        .font_semibold()
                                        .text_color(pal.text_primary)
                                        .hover(move |s| s.bg(pal.subtle_btn_hover))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.connect_device(dev_conn.clone());
                                            cx.notify();
                                        }))
                                        .child("连接"),
                                )
                            })
                            .when(can_ring, |el| {
                                let ring_bg = if is_ringing {
                                    pal.amber_soft
                                } else {
                                    pal.subtle_btn_bg
                                };
                                let ring_fg = if is_ringing {
                                    pal.amber
                                } else {
                                    pal.text_primary
                                };
                                let ring_icon = if is_ringing {
                                    AppIcon::BellRing
                                } else {
                                    AppIcon::Bell
                                };
                                let next_enabled = !is_ringing;
                                el.child(
                                    div()
                                        .id(gpui_kit::SharedString::from(format!(
                                            "{id_prefix}-list-ring-{idx}"
                                        )))
                                        .flex_shrink_0()
                                        .h(px(28.0))
                                        .px(px(10.0))
                                        .rounded_full()
                                        .bg(ring_bg)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .gap(px(4.0))
                                        .cursor_pointer()
                                        .whitespace_nowrap()
                                        .text_size(px(11.5))
                                        .font_semibold()
                                        .text_color(ring_fg)
                                        .hover(move |s| s.bg(pal.subtle_btn_hover))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.toggle_ring_phone(peer_key, next_enabled, cx);
                                        }))
                                        .child(
                                            theme::icon(ring_icon)
                                                .size(px(12.0))
                                                .text_color(ring_fg),
                                        )
                                        .child(if is_ringing { "停止响铃" } else { "响铃" }),
                                )
                            })
                            .when(can_mirror, |el| {
                                el.child(
                                    div()
                                        .id(gpui_kit::SharedString::from(format!(
                                            "{id_prefix}-list-mirror-{idx}"
                                        )))
                                        .flex_shrink_0()
                                        .h(px(28.0))
                                        .px(px(10.0))
                                        .rounded_full()
                                        .bg(pal.accent_soft)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .gap(px(4.0))
                                        .cursor_pointer()
                                        .whitespace_nowrap()
                                        .text_size(px(11.5))
                                        .font_semibold()
                                        .text_color(pal.accent)
                                        .hover(move |s| s.bg(pal.subtle_btn_hover))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.launch_mirror(Some(dev_mirror.clone()), None, cx);
                                        }))
                                        .child(
                                            theme::icon(AppIcon::MonitorPlay)
                                                .size(px(12.5))
                                                .text_color(pal.accent),
                                        )
                                        .child("投屏"),
                                )
                            })
                            .child(
                                div()
                                    .id(gpui_kit::SharedString::from(format!(
                                        "{id_prefix}-list-send-{idx}"
                                    )))
                                    .flex_shrink_0()
                                    .h(px(28.0))
                                    .px(px(11.0))
                                    .rounded_full()
                                    .bg(pal.accent)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .whitespace_nowrap()
                                    .text_size(px(11.5))
                                    .font_semibold()
                                    .text_color(pal.accent_fg)
                                    .hover(move |s| s.bg(pal.accent_hover))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.select_peer(peer_key, cx);
                                        this.trigger_device_send(dev_send.clone(), window, cx);
                                    }))
                                    .child(send_label),
                            ),
                    ),
            );

        if inspecting_issue
            && let Some(issue) = peer_issue
        {
            device_card = device_card.child(render_device_issue_panel(
                id_prefix, peer_key, &dev.name, issue, pal, cx,
            ));
        }

        stack = stack.child(device_card);
    }

    stack
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxes_overlap(a: (f32, f32, f32, f32), b: (f32, f32, f32, f32)) -> bool {
        a.0 < b.2 && a.2 > b.0 && a.1 < b.3 && a.3 > b.1
    }

    #[test]
    fn radar_orbit_positions_fit_cleanly_inside_stage() {
        // Center hub ("本机"): 44px circle + 4px gap + ~17px pill label, expanded by 6px clearance.
        let hub_box = (
            RADAR_CENTER_X - 32.0,
            RADAR_CENTER_Y - 28.0,
            RADAR_CENTER_X + 32.0,
            RADAR_CENTER_Y + 49.0,
        );
        let half_w = RADAR_NODE_W * 0.5;

        for count in 1..=8 {
            let pts = compute_orbit_positions(count, RADAR_STAGE_W, RADAR_STAGE_H);
            assert_eq!(pts.len(), count.min(MAX_RADAR_DEVICES));
            let mut node_boxes = Vec::with_capacity(pts.len());
            for (idx, &(x, y)) in pts.iter().enumerate() {
                // Node box is RADAR_NODE_W wide centered on x, circle top is y - 23, label bottom ~ y + 55.
                assert!(
                    x - half_w >= 0.0,
                    "left clip for count={count} idx={idx}: x={x}"
                );
                assert!(
                    x + half_w <= RADAR_STAGE_W,
                    "right clip for count={count} idx={idx}: x={x}"
                );
                assert!(
                    y - 23.0 >= 0.0,
                    "top clip for count={count} idx={idx}: y={y}"
                );
                assert!(
                    y + 55.0 <= RADAR_STAGE_H,
                    "bottom clip for count={count} idx={idx}: y={y}"
                );

                let circle_box = (x - 23.0, y - 23.0, x + 23.0, y + 23.0);
                let label_box = (x - half_w, y + 27.0, x + half_w, y + 55.0);
                assert!(
                    !boxes_overlap(circle_box, hub_box),
                    "node circle crowds center hub for count={count} idx={idx}: ({x}, {y})"
                );
                assert!(
                    !boxes_overlap(label_box, hub_box),
                    "node label crowds center hub for count={count} idx={idx}: ({x}, {y})"
                );
                node_boxes.push((circle_box, label_box));
            }
            for i in 0..node_boxes.len() {
                for j in (i + 1)..node_boxes.len() {
                    let (ci, li) = node_boxes[i];
                    let (cj, lj) = node_boxes[j];
                    assert!(
                        !boxes_overlap(ci, cj)
                            && !boxes_overlap(ci, lj)
                            && !boxes_overlap(li, cj)
                            && !boxes_overlap(li, lj),
                        "node overlap for count={count}: {i} vs {j}"
                    );
                }
            }
        }
    }
}
