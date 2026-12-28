//! Dedicated compact Send Files window (`--send-ui`), completely decoupled from Settings.
//! Mirrors NekoDrop's distraction-free send popover: file summary + nearby radar/list + footer.
use super::{
    HyperDropApp, SendUiMode, home, radar,
    theme::{self, AppIcon, Palette},
};
use crate::daemon::{format_bytes, format_speed};
use gpui_kit::{
    Context, ExternalPaths, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
    component::{
        StyledExt as _,
        h_flex,
        scroll::ScrollableElement as _,
        v_flex,
    },
};

pub fn render_send_window_body(
    app: &HyperDropApp,
    pal: Palette,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    let mut content = v_flex()
        .w_full()
        .px(px(16.0))
        .py(px(12.0))
        .gap(px(12.0));

    // 1. Account warning if logged out.
    if app.account.is_none() {
        content = content.child(
            h_flex()
                .w_full()
                .px(px(12.0))
                .py(px(9.0))
                .rounded(px(pal.radius))
                .bg(pal.amber_soft)
                .border_1()
                .border_color(pal.amber_border)
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.0))
                        .font_semibold()
                        .text_color(pal.text_primary)
                        .child("尚未登录小米账号，请先在主窗口扫码登录"),
                )
                .child(compact_pill_btn(
                    "send-open-login",
                    "去登录",
                    pal.accent,
                    pal.accent,
                    pal.accent_fg,
                    pal.accent_hover,
                    pal.accent_fg,
                    |_, _, _| {
                        crate::ipc::spawn_main_window("account");
                    },
                )),
        );
    }

    // 2. File summary / drop staging area.
    content = content.child(render_send_file_card(app, pal, cx));

    // 3. Transfer progress or completion banner.
    if let Some((ok, msg)) = &app.send_result_overlay {
        let ok = *ok;
        let btn_border = if ok { pal.green_border } else { pal.red_border };
        let btn_fg = if ok { pal.green_text } else { pal.red };
        content = content.child(
            h_flex()
                .w_full()
                .px(px(12.0))
                .py(px(8.0))
                .rounded(px(pal.radius))
                .bg(if ok { pal.green_soft } else { pal.red_soft })
                .border_1()
                .border_color(btn_border)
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
                            theme::icon(if ok {
                                AppIcon::CircleCheck
                            } else {
                                AppIcon::CircleAlert
                            })
                            .flex_shrink_0()
                            .size(px(16.0))
                            .text_color(btn_fg),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(12.0))
                                .font_semibold()
                                .text_color(pal.text_primary)
                                .child(msg.clone()),
                        ),
                )
                .child(compact_pill_btn(
                    "send-result-dismiss",
                    if ok { "继续发送" } else { "关闭提示" },
                    pal.card_bg,
                    btn_border,
                    btn_fg,
                    pal.card_hover,
                    btn_fg,
                    cx.listener(|this, _, _, cx| {
                        this.send_result_overlay = None;
                        this.send_mode = SendUiMode::InApp;
                        cx.notify();
                    }),
                )),
        );
    } else if let Some(tr) = &app.transfer
        && !tr.done
    {
        let ratio = if tr.total > 0 {
            (tr.transferred as f32 / tr.total as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let pct = (ratio * 100.0).round() as u32;
        let is_outgoing = tr.direction.starts_with("发送");
        let cancel_label = if is_outgoing { "取消发送" } else { "取消接收" };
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
            .filter(|&bps| bps > 0)
            .map(format_speed);
        content = content.child(
            v_flex()
                .w_full()
                .px(px(12.0))
                .py(px(10.0))
                .gap(px(6.0))
                .rounded(px(pal.radius))
                .bg(pal.card_bg)
                .border_1()
                .border_color(pal.accent_border)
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
                                .gap(px(7.0))
                                .child(
                                    theme::icon(if is_outgoing {
                                        AppIcon::Upload
                                    } else {
                                        AppIcon::Download
                                    })
                                    .flex_shrink_0()
                                    .size(px(14.0))
                                    .text_color(pal.accent),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(12.0))
                                        .font_semibold()
                                        .text_color(pal.text_primary)
                                        .child(format!("{} · {}", tr.direction, tr.filename)),
                                ),
                        )
                        .child(
                            h_flex()
                                .id("send-cancel-transfer")
                                .flex_shrink_0()
                                .h(px(24.0))
                                .px(px(9.0))
                                .rounded(px(6.0))
                                .bg(pal.red_soft)
                                .border_1()
                                .border_color(pal.red_border)
                                .items_center()
                                .gap(px(4.0))
                                .cursor_pointer()
                                .text_size(px(11.0))
                                .font_semibold()
                                .text_color(pal.red)
                                .hover(move |s| s.border_color(pal.red))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.cancel_transfer(cx);
                                }))
                                .child(
                                    theme::icon(AppIcon::X)
                                        .size(px(11.0))
                                        .text_color(pal.red),
                                )
                                .child(cancel_label),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(5.0))
                        .rounded_full()
                        .bg(pal.card_subtle)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(gpui_kit::relative(ratio.max(0.05)))
                                .rounded_full()
                                .bg(pal.accent),
                        ),
                )
                .child(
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
                                .text_size(px(11.0))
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
                                            .text_size(px(11.5))
                                            .font_semibold()
                                            .text_color(pal.accent)
                                            .child(spd),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(pal.text_muted)
                                            .child("·"),
                                    )
                                })
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .font_semibold()
                                        .text_color(pal.text_primary)
                                        .child(format!("{pct}%")),
                                ),
                        ),
                ),
        );
    } else if let Some(tr) = &app.transfer
        && tr.done
        && tr.cancelled
    {
        content = content.child(
            h_flex()
                .w_full()
                .px(px(12.0))
                .py(px(9.0))
                .rounded(px(pal.radius))
                .bg(pal.amber_soft)
                .border_1()
                .border_color(pal.amber_border)
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(7.0))
                        .child(
                            theme::icon(AppIcon::X)
                                .flex_shrink_0()
                                .size(px(14.0))
                                .text_color(pal.amber),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(12.0))
                                .font_semibold()
                                .text_color(pal.text_primary)
                                .child(format!("{} · {}", tr.direction, tr.status)),
                        ),
                )
                .child(
                    div()
                        .id("send-dismiss-cancelled")
                        .flex_shrink_0()
                        .h(px(22.0))
                        .w(px(22.0))
                        .rounded(px(6.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(move |s| s.bg(pal.card_hover))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.transfer = None;
                            cx.notify();
                        }))
                        .child(
                            theme::icon(AppIcon::X)
                                .size(px(12.0))
                                .text_color(pal.text_muted),
                        ),
                ),
        );
    }

    // 4. Nearby devices radar / list.
    content = content
        .child(radar::render_nearby_header(app, pal, "send", cx))
        .child(radar::render_nearby_devices(app, pal, "send", cx));

    let body = div()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scrollbar()
        .child(content);

    // Footer bar pinned cleanly at the bottom without ever shrinking or clipping.
    let footer = h_flex()
        .flex_shrink_0()
        .w_full()
        .px(px(16.0))
        .py(px(9.0))
        .gap(px(10.0))
        .border_t_1()
        .border_color(pal.divider)
        .bg(pal.card_bg)
        .items_center()
        .justify_between()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(11.5))
                .text_color(pal.text_muted)
                .child(if app.send_queue.is_empty() {
                    "添加文件或直接点击设备选择发送"
                } else {
                    "点击上方设备立即发送"
                }),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(6.0))
                .child(compact_pill_btn(
                    "send-footer-open-home",
                    "打开主窗口",
                    pal.card_subtle,
                    pal.border,
                    pal.text_primary,
                    pal.card_hover,
                    pal.text_primary,
                    |_, _, _| {
                        crate::ipc::spawn_main_window("home");
                    },
                ))
                .child(compact_pill_btn(
                    "send-footer-close",
                    "关闭",
                    pal.card_bg,
                    pal.border,
                    pal.text_secondary,
                    pal.card_hover,
                    pal.text_primary,
                    |_, window, _| {
                        window.remove_window();
                    },
                )),
        );

    v_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden()
        .child(body)
        .child(footer)
}

#[allow(clippy::too_many_arguments)]
fn compact_pill_btn(
    id: &'static str,
    label: &'static str,
    bg: Hsla,
    border: Hsla,
    fg: Hsla,
    hover_bg: Hsla,
    hover_fg: Hsla,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex_shrink_0()
        .h(px(26.0))
        .px(px(10.0))
        .rounded(px(7.0))
        .bg(bg)
        .border_1()
        .border_color(border)
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .whitespace_nowrap()
        .text_size(px(11.5))
        .font_semibold()
        .text_color(fg)
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .on_click(on_click)
        .child(label)
}

fn render_send_file_card(
    app: &HyperDropApp,
    pal: Palette,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    let mut card = v_flex()
        .id("send-file-drop-card")
        .w_full()
        .rounded(px(pal.radius))
        .bg(pal.card_bg)
        .border_1()
        .border_color(if app.send_queue.is_empty() {
            pal.border
        } else {
            pal.accent_border
        })
        .p(px(12.0))
        .gap(px(8.0))
        .on_drop::<ExternalPaths>(cx.listener(|this, paths: &ExternalPaths, _window, cx| {
            this.add_paths_to_queue(paths.paths(), cx);
        }));

    if app.send_mode == SendUiMode::ContextMenu && !app.send_queue.is_empty() {
        let first_name = app.send_queue[0]
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "文件".into());
        let label = if app.send_queue.len() > 1 {
            format!("{first_name} 等 {} 项", app.send_queue.len())
        } else {
            first_name
        };
        let total_size: u64 = app
            .send_queue
            .iter()
            .filter_map(|p| std::fs::metadata(p).ok().map(|m| m.len()))
            .sum();

        return card.child(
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
                        .gap(px(9.0))
                        .child(
                            div()
                                .flex_shrink_0()
                                .h(px(34.0))
                                .w(px(34.0))
                                .rounded(px(9.0))
                                .bg(pal.accent_soft)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    theme::icon(AppIcon::Send)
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
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(13.0))
                                        .font_semibold()
                                        .text_color(pal.text_primary)
                                        .child(label),
                                )
                                .child(
                                    div()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .text_size(px(11.0))
                                        .text_color(pal.text_muted)
                                        .child(if total_size > 0 {
                                            format!(
                                                "{} · 请在下方选择接收设备",
                                                format_bytes(total_size)
                                            )
                                        } else {
                                            "请在下方选择接收设备".into()
                                        }),
                                ),
                        ),
                )
                .child(home::action_chip(
                    "send-ctx-add-more",
                    AppIcon::Plus,
                    "追加",
                    false,
                    pal,
                    cx.listener(|this, _, window, cx| {
                        this.send_mode = SendUiMode::InApp;
                        this.pick_files_async(window, cx, None);
                    }),
                )),
        );
    }

    // InApp mode: interactive drop zone + staged file chips.
    card = card.child(
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap(px(6.0))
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
                    .child(if app.send_queue.is_empty() {
                        "拖放文件到此窗口，或选择文件".to_string()
                    } else {
                        format!("待发送队列（{} 项）", app.send_queue.len())
                    }),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(6.0))
                    .child(home::action_chip(
                        "send-add-files",
                        AppIcon::Plus,
                        "文件",
                        app.send_queue.is_empty(),
                        pal,
                        cx.listener(|this, _, window, cx| {
                            this.pick_files_async(window, cx, None);
                        }),
                    ))
                    .child(home::action_chip(
                        "send-add-folder",
                        AppIcon::Folder,
                        "文件夹",
                        false,
                        pal,
                        cx.listener(|this, _, window, cx| {
                            this.pick_folders_async(window, cx, None);
                        }),
                    ))
                    .when(!app.send_queue.is_empty(), |el| {
                        el.child(home::action_chip(
                            "send-clear-queue",
                            AppIcon::Trash,
                            "清空",
                            false,
                            pal,
                            cx.listener(|this, _, _, cx| {
                                this.send_queue.clear();
                                cx.notify();
                            }),
                        ))
                    }),
            ),
    );

    if !app.send_queue.is_empty() {
        card = card.child(home::render_staged_chips(&app.send_queue, pal, "send", cx));
    }

    card
}
