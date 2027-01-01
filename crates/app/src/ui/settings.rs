//! Completely separated NekoDrop-inspired Settings pages rendered in the Main window's
//! content pane when navigating via the collapsible sidebar:
//! - General (常规): device name, receive folder, theme mode, accent swatches, card radius, autostart, tray
//! - Transfer (传输与剪贴板): clipboard sync, popups, auto-open folder, default device view, Explorer menu
//! - Account (小米账号): active profile card, inline QR login / switch / logout
//! - History (传输历史): filterable persisted transfer log with open / reveal / clear
//! - Diagnostics (诊断与日志): log analyzer, stats, redacted Markdown copy, live daemon logs
//! - About (关于): HyperDrop brand, architecture summary, quick paths
use super::{
    HistoryFilter, HyperDropApp, NavPage, home,
    theme::{self, AppIcon, Palette},
};
use crate::{daemon::format_bytes, diagnostics::Severity};
use gpui_kit::{
    ClipboardItem, Context, InteractiveElement as _, IntoElement, ObjectFit, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Window, div, img,
    prelude::FluentBuilder as _, px, rgb,
    component::{
        StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::Input,
        scroll::ScrollableElement as _,
        switch::Switch,
        v_flex,
    },
};
use hyperdrop_core::config::{AccentColor, ThemePreference};

pub fn render_settings_page(
    app: &HyperDropApp,
    pal: Palette,
    cx: &mut Context<HyperDropApp>,
) -> gpui_kit::AnyElement {
    match app.page {
        NavPage::General => render_general(app, pal, cx).into_any_element(),
        NavPage::Transfer => render_transfer(app, pal, cx).into_any_element(),
        NavPage::Account => render_account(app, pal, cx).into_any_element(),
        NavPage::History => render_history(app, pal, cx).into_any_element(),
        NavPage::Diagnostics => render_diagnostics(app, pal, cx).into_any_element(),
        NavPage::About => render_about(app, pal, cx).into_any_element(),
        NavPage::Plugins => super::plugins::render_plugins_page(app, pal, cx).into_any_element(),
        NavPage::TransferHub => home::render_file_transfer_page(app, pal, cx).into_any_element(),
        NavPage::Home => home::render_devices_hub_page(app, pal, cx).into_any_element(),
    }
}

fn page_header(title: &'static str, subtitle: &'static str, pal: Palette) -> impl IntoElement {
    h_flex()
        .w_full()
        .items_baseline()
        .gap(px(8.0))
        .pb(px(2.0))
        .child(
            div()
                .text_size(px(14.0))
                .font_semibold()
                .text_color(pal.text_primary)
                .child(title),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_size(px(12.0))
                .text_color(pal.text_muted)
                .child(subtitle),
        )
}

fn section_title(label: &'static str, pal: Palette) -> impl IntoElement {
    div()
        .pt(px(4.0))
        .px(px(4.0))
        .text_size(px(12.0))
        .font_semibold()
        .text_color(pal.text_muted)
        .child(label)
}

fn setting_card(pal: Palette) -> gpui_kit::Div {
    v_flex()
        .w_full()
        .rounded(px(theme::RADIUS_CARD_LG))
        .bg(pal.elevated_bg)
        .border_1()
        .border_color(pal.border)
        .shadow(pal.card_shadows())
        .overflow_hidden()
}

fn setting_row(
    title: &'static str,
    subtitle: &str,
    pal: Palette,
    divider: bool,
    control: impl IntoElement,
) -> impl IntoElement {
    let mut row = h_flex()
        .w_full()
        .px(px(14.0))
        .py(px(12.0))
        .items_center()
        .justify_between()
        .gap(px(12.0));

    if divider {
        row = row.border_b_1().border_color(pal.divider);
    }

    row.child(
        v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(2.0))
            .child(
                div()
                    .text_size(px(13.0))
                    .font_semibold()
                    .text_color(pal.text_primary)
                    .child(title),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(pal.text_muted)
                    .child(subtitle.to_string()),
            ),
    )
    .child(control)
}

fn render_general(
    app: &HyperDropApp,
    pal: Palette,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    let recv_dir_open = app.config.receive_dir.clone();

    let mut presets_row = h_flex().w_full().flex_wrap().gap(px(6.0));
    for (idx, (label, path)) in app.dir_presets.iter().enumerate() {
        let target = path.clone();
        let active = app.config.receive_dir == *path;
        presets_row = presets_row.child(
            div()
                .id(gpui_kit::SharedString::from(format!("preset-dir-{idx}")))
                .px(px(9.0))
                .py(px(4.0))
                .rounded(px(7.0))
                .cursor_pointer()
                .text_size(px(11.5))
                .bg(if active { pal.accent_soft } else { pal.card_subtle })
                .border_1()
                .border_color(if active { pal.accent_border } else { pal.border })
                .text_color(if active { pal.accent } else { pal.text_secondary })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.set_receive_dir(target.clone(), window, cx);
                }))
                .child(*label),
        );
    }

    let mut swatch_row = h_flex().items_center().gap(px(8.0));
    for accent in AccentColor::ALL {
        let accent = *accent;
        let selected = app.config.accent_color == accent;
        let swatch_bg = rgb(accent.rgb_hex(pal.is_dark));
        swatch_row = swatch_row.child(
            div()
                .id(gpui_kit::SharedString::from(format!(
                    "accent-swatch-{}",
                    accent.label()
                )))
                .h(px(24.0))
                .w(px(24.0))
                .rounded_full()
                .bg(swatch_bg)
                .cursor_pointer()
                .border_2()
                .border_color(if selected {
                    pal.text_primary
                } else {
                    pal.card_bg
                })
                .flex()
                .items_center()
                .justify_center()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.config.accent_color = accent;
                    theme::apply_theme(
                        this.config.theme_mode,
                        this.config.accent_color,
                        this.config.card_radius,
                        Some(window),
                        cx,
                    );
                    this.save_config();
                    cx.notify();
                }))
                .when(selected, |el| {
                    el.child(
                        theme::icon(AppIcon::Check)
                            .size(px(12.0))
                            .text_color(rgb(0xFFFFFF)),
                    )
                }),
        );
    }

    let radius_choices: &[(u8, &'static str)] = &[(8, "紧凑"), (12, "默认"), (16, "圆润")];
    let mut radius_pills = h_flex()
        .p(px(2.0))
        .rounded(px(8.0))
        .bg(pal.card_subtle)
        .border_1()
        .border_color(pal.border);
    for &(r, label) in radius_choices {
        let active = app.config.card_radius == r;
        radius_pills = radius_pills.child(seg_pill(
            format!("radius-{r}"),
            label,
            active,
            pal,
            cx.listener(move |this, _, window, cx| {
                this.config.card_radius = r;
                theme::apply_theme(
                    this.config.theme_mode,
                    this.config.accent_color,
                    this.config.card_radius,
                    Some(window),
                    cx,
                );
                this.save_config();
                cx.notify();
            }),
        ));
    }

    let theme_pills = h_flex()
        .p(px(2.0))
        .rounded(px(8.0))
        .bg(pal.card_subtle)
        .border_1()
        .border_color(pal.border)
        .child(seg_pill(
            "theme-sys".into(),
            "跟随系统",
            app.config.theme_mode == ThemePreference::System,
            pal,
            cx.listener(|this, _, window, cx| {
                this.set_theme_mode(ThemePreference::System, window, cx);
            }),
        ))
        .child(seg_pill(
            "theme-light".into(),
            "浅色",
            app.config.theme_mode == ThemePreference::Light,
            pal,
            cx.listener(|this, _, window, cx| {
                this.set_theme_mode(ThemePreference::Light, window, cx);
            }),
        ))
        .child(seg_pill(
            "theme-dark".into(),
            "深色",
            app.config.theme_mode == ThemePreference::Dark,
            pal,
            cx.listener(|this, _, window, cx| {
                this.set_theme_mode(ThemePreference::Dark, window, cx);
            }),
        ));

    v_flex()
        .w_full()
        .p(px(20.0))
        .gap(px(12.0))
        .child(page_header("常规设置", "设备名称、接收路径、外观与系统集成", pal))
        .child(section_title("设备与存储", pal))
        .child(
            setting_card(pal)
                .child(setting_row(
                    "本机设备名称",
                    "小米手机和平板上看到的电脑名称",
                    pal,
                    true,
                    div()
                        .w(px(210.0))
                        .child(Input::new(&app.device_name_input)),
                ))
                .child(
                    v_flex()
                        .w_full()
                        .px(px(14.0))
                        .py(px(12.0))
                        .gap(px(8.0))
                        .child(
                            h_flex()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .child(
                                    v_flex()
                                        .gap(px(2.0))
                                        .child(
                                            div()
                                                .text_size(px(13.0))
                                                .font_semibold()
                                                .text_color(pal.text_primary)
                                                .child("文件接收文件夹"),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .text_color(if app.dir_exists {
                                                    pal.text_muted
                                                } else {
                                                    pal.amber
                                                })
                                                .child(if app.dir_exists {
                                                    "从手机/平板接收到的文件将自动保存到此目录"
                                                } else {
                                                    "目录尚不存在，收到文件时将自动创建"
                                                }),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(
                                            Button::new("settings-open-recv-dir")
                                                .ghost()
                                                .label("打开")
                                                .on_click(move |_, _, cx| {
                                                    let _ = std::fs::create_dir_all(&recv_dir_open);
                                                    cx.open_with_system(&recv_dir_open);
                                                }),
                                        )
                                        .child(
                                            Button::new("settings-browse-recv-dir")
                                                .primary()
                                                .label("更改…")
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.pick_receive_dir_async(window, cx);
                                                })),
                                        ),
                                ),
                        )
                        .child(Input::new(&app.path_input))
                        .child(presets_row),
                ),
        )
        .child(section_title("外观与主题", pal))
        .child(
            setting_card(pal)
                .child(setting_row(
                    "主题模式",
                    "跟随 Windows 系统深浅色外观或手动锁定",
                    pal,
                    true,
                    theme_pills,
                ))
                .child(setting_row(
                    "主题强调色",
                    app.config.accent_color.label(),
                    pal,
                    true,
                    swatch_row,
                ))
                .child(setting_row(
                    "卡片圆角风格",
                    "调整界面卡片和控件的圆角弧度",
                    pal,
                    false,
                    radius_pills,
                )),
        )
        .child(section_title("系统行为", pal))
        .child(
            setting_card(pal)
                .child(setting_row(
                    "开机自动启动后台服务",
                    "登录 Windows 后自动启动低内存托盘后台，随开随传",
                    pal,
                    true,
                    Switch::new("sw-autostart")
                        .checked(app.config.auto_start)
                        .on_click(cx.listener(|this, checked, _, cx| {
                            this.config.auto_start = *checked;
                            this.save_config();
                            cx.notify();
                        })),
                ))
                .child(setting_row(
                    "在系统托盘显示图标",
                    "左键快速打开主页雷达，右键弹出快捷菜单",
                    pal,
                    false,
                    Switch::new("sw-tray")
                        .checked(app.config.show_tray_icon)
                        .on_click(cx.listener(|this, checked, _, cx| {
                            this.config.show_tray_icon = *checked;
                            this.save_config();
                            cx.notify();
                        })),
                )),
        )
        .child(section_title("更新", pal))
        .child(render_update_card(app, pal, "gen", cx))
}

fn render_transfer(
    app: &HyperDropApp,
    pal: Palette,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    let view_pills = h_flex()
        .p(px(2.0))
        .rounded(px(8.0))
        .bg(pal.card_subtle)
        .border_1()
        .border_color(pal.border)
        .child(seg_pill(
            "pref-view-radar".into(),
            "雷达视图",
            !app.config.prefer_list_view,
            pal,
            cx.listener(|this, _, _, cx| {
                this.config.prefer_list_view = false;
                this.save_config();
                cx.notify();
            }),
        ))
        .child(seg_pill(
            "pref-view-list".into(),
            "列表视图",
            app.config.prefer_list_view,
            pal,
            cx.listener(|this, _, _, cx| {
                this.config.prefer_list_view = true;
                this.save_config();
                cx.notify();
            }),
        ));

    #[allow(unused_mut)]
    let mut root = v_flex()
        .w_full()
        .p(px(20.0))
        .gap(px(12.0))
        .child(page_header(
            "传输与剪贴板",
            "管理跨设备剪贴板同步、文件传输提示和系统右键菜单",
            pal,
        ))
        .child(section_title("跨设备剪贴板", pal))
        .child(
            setting_card(pal)
                .child(setting_row(
                    "跨设备剪贴板双向同步",
                    "与所有已连接的小米手机/平板自动实时同步文本和图片",
                    pal,
                    true,
                    Switch::new("sw-clip-sync")
                        .checked(app.config.clipboard_sync_enabled)
                        .on_click(cx.listener(|this, checked, _, cx| {
                            this.config.clipboard_sync_enabled = *checked;
                            this.save_config();
                            cx.notify();
                        })),
                ))
                .child(setting_row(
                    "剪贴板同步浮窗提醒",
                    "剪贴板内容在设备间同步时显示轻量卡片通知",
                    pal,
                    false,
                    Switch::new("sw-clip-popup")
                        .checked(app.config.show_clipboard_popup)
                        .on_click(cx.listener(|this, checked, _, cx| {
                            this.config.show_clipboard_popup = *checked;
                            this.save_config();
                            cx.notify();
                        })),
                )),
        )
        .child(section_title("文件互传", pal))
        .child(
            setting_card(pal)
                .child(setting_row(
                    "传输进度悬浮窗提醒",
                    "后台收发文件时显示传输进度与完成状态通知",
                    pal,
                    true,
                    Switch::new("sw-transfer-popup")
                        .checked(app.config.show_transfer_popup)
                        .on_click(cx.listener(|this, checked, _, cx| {
                            this.config.show_transfer_popup = *checked;
                            this.save_config();
                            cx.notify();
                        })),
                ))
                .child(setting_row(
                    "收到文件后自动打开目录",
                    "接收完成后立即在资源管理器 / 访达中打开保存位置",
                    pal,
                    true,
                    Switch::new("sw-auto-open")
                        .checked(app.config.auto_open_folder_on_receive)
                        .on_click(cx.listener(|this, checked, _, cx| {
                            this.config.auto_open_folder_on_receive = *checked;
                            this.save_config();
                            cx.notify();
                        })),
                ))
                .child(setting_row(
                    "高速传输（Wi-Fi 直连 P2P）",
                    "Windows 默认开启（HyperOS 手机向电脑发送文件需 5GHz 直连握手）；关闭后仅使用纯局域网",
                    pal,
                    true,
                    Switch::new("sw-high-speed-p2p")
                        .checked(app.config.high_speed_transfer)
                        .on_click(cx.listener(|this, checked, _, cx| {
                            this.config.high_speed_transfer = *checked;
                            this.save_config();
                            cx.notify();
                        })),
                ))
                .child(setting_row(
                    "默认设备展示方式",
                    "主页和独立发送窗口默认展示雷达视图或设备列表",
                    pal,
                    false,
                    view_pills,
                )),
        );

    #[cfg(target_os = "windows")]
    {
        let fw_btn_label = if app.fw_configuring {
            "授权配置中…"
        } else {
            "一键放行防火墙"
        };
        root = root
            .child(section_title("Windows 系统集成与防火墙", pal))
            .child(
                setting_card(pal)
                    .child(setting_row(
                        "右键菜单与「发送到」快捷发送",
                        "选中文件或文件夹右键 ->「用 HyperDrop 发送」，直接唤起独立发送弹窗",
                        pal,
                        true,
                        Switch::new("sw-shell-menu")
                            .checked(app.config.show_shell_menu)
                            .on_click(cx.listener(|this, checked, _, cx| {
                                this.config.show_shell_menu = *checked;
                                this.save_config();
                                cx.notify();
                            })),
                    ))
                    .child(setting_row(
                        "Windows 防火墙入站放行（自动提权）",
                        "一键为当前程序放行专用与公用网络（含 P2P 直连热点）TCP/UDP 入站，并自动清理冲突阻止规则",
                        pal,
                        false,
                        Button::new("transfer-fw-allow")
                            .primary()
                            .label(fw_btn_label)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.configure_firewall(window, cx);
                            })),
                    )),
            );

        if let Some((ok, ref msg)) = app.fw_notice {
            root = root.child(
                h_flex()
                    .w_full()
                    .px(px(12.0))
                    .py(px(9.0))
                    .rounded(px(pal.radius))
                    .bg(if ok { pal.green_soft } else { pal.red_soft })
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        theme::icon(if ok {
                            AppIcon::ShieldCheck
                        } else {
                            AppIcon::CircleAlert
                        })
                        .size(px(15.0))
                        .text_color(if ok { pal.green_text } else { pal.red }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(11.5))
                            .text_color(if ok { pal.green_text } else { pal.red })
                            .child(msg.clone()),
                    ),
            );
        }
    }

    root
}

fn render_account(
    app: &HyperDropApp,
    pal: Palette,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    let mut root = v_flex()
        .w_full()
        .p(px(20.0))
        .gap(px(12.0))
        .child(page_header(
            "小米账号",
            "同账号局域网自动互信认证与 PC 设备证书管理",
            pal,
        ));

    if let Some(acc) = &app.account {
        let initial_char = acc
            .display_name()
            .chars()
            .next()
            .unwrap_or('M')
            .to_uppercase()
            .to_string();
        let avatar_el = if let Some(avatar) = &app.avatar_image {
            div()
                .h(px(52.0))
                .w(px(52.0))
                .rounded_full()
                .overflow_hidden()
                .border_2()
                .border_color(pal.accent_border)
                .child(img(avatar.clone()).size_full().object_fit(ObjectFit::Cover))
        } else {
            div()
                .h(px(52.0))
                .w(px(52.0))
                .rounded_full()
                .bg(pal.accent_soft)
                .border_1()
                .border_color(pal.accent_border)
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(20.0))
                .font_bold()
                .text_color(pal.accent)
                .child(initial_char)
        };

        root = root.child(
            setting_card(pal).child(
                h_flex()
                    .w_full()
                    .p(px(16.0))
                    .items_center()
                    .justify_between()
                    .gap(px(14.0))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(12.0))
                            .child(avatar_el)
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(3.0))
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap(px(8.0))
                                            .child(
                                                div()
                                                    .text_size(px(15.0))
                                                    .font_bold()
                                                    .text_color(pal.text_primary)
                                                    .child(acc.display_name().to_string()),
                                            )
                                            .child(
                                                div()
                                                    .px(px(7.0))
                                                    .py(px(1.5))
                                                    .rounded_full()
                                                    .bg(pal.green_soft)
                                                    .text_size(px(10.5))
                                                    .font_semibold()
                                                    .text_color(pal.green_text)
                                                    .child("已认证"),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(pal.text_muted)
                                            .child(format!(
                                                "小米 ID：{} · {}",
                                                acc.user_id,
                                                acc.profile.label()
                                            )),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                Button::new("acc-switch-qr")
                                    .ghost()
                                    .label("切换账号")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.start_qr_login(cx);
                                    })),
                            )
                            .child(
                                Button::new("acc-logout")
                                    .danger()
                                    .label("退出登录")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.logout(cx);
                                    })),
                            ),
                    ),
            ),
        );

        let mut cloud_card = setting_card(pal)
            .child(setting_row(
                "同步本机名称到小米云端",
                &format!(
                    "当前名称「{}」（注：部分 HyperOS 分享面板对 PC 仍固定显示「我的 小米笔记本」）",
                    app.config.device_name
                ),
                pal,
                true,
                h_flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        Button::new("acc-fetch-cloud-pcs")
                            .ghost()
                            .label(if app.cloud_busy {
                                "查询中…"
                            } else {
                                "刷新列表"
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.fetch_cloud_pcs(cx);
                            })),
                    )
                    .child(
                        Button::new("acc-sync-cloud-name")
                            .ghost()
                            .label("同步名称")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sync_cloud_device_name(cx);
                            })),
                    ),
            ))
            .child(setting_row(
                "清理云端残留电脑副本",
                "自动清理历史/重登残留的云端 PC 记录；下方也列出全部云端电脑供按需手动删除",
                pal,
                !app.cloud_pcs.is_empty(),
                Button::new("acc-cleanup-cloud-dups")
                    .primary()
                    .label(if app.cloud_busy {
                        "处理中…"
                    } else {
                        "一键清理残留副本"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.cleanup_cloud_duplicates(cx);
                    })),
            ));

        let pc_total = app.cloud_pcs.len();
        for (idx, pc) in app.cloud_pcs.iter().enumerate() {
            let name_label = if pc.display_name.trim().is_empty() {
                "未命名电脑".to_owned()
            } else {
                pc.display_name.clone()
            };
            let type_label = match pc.device_type {
                4 => "PC (4)",
                21 => "OTHER_PC (21)",
                other => {
                    let _ = other;
                    "PC"
                }
            };
            let did_short: String = pc.did.chars().take(10).collect();
            let sub = format!("{type_label} · ID: {did_short}…");
            let mut row = h_flex()
                .w_full()
                .px(px(14.0))
                .py(px(10.0))
                .items_center()
                .justify_between()
                .gap(px(10.0));
            if idx + 1 < pc_total {
                row = row.border_b_1().border_color(pal.divider);
            }
            let right_el = if pc.is_current {
                div()
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded_full()
                    .bg(pal.green_soft)
                    .text_size(px(11.0))
                    .font_semibold()
                    .text_color(pal.green_text)
                    .child("当前电脑")
                    .into_any_element()
            } else {
                let pc_clone = pc.clone();
                Button::new(gpui_kit::SharedString::from(format!("acc-del-cloud-pc-{idx}")))
                    .danger()
                    .label("从云端删除")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.delete_cloud_pc(&pc_clone, cx);
                    }))
                    .into_any_element()
            };
            row = row
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_semibold()
                                .text_color(pal.text_primary)
                                .child(name_label),
                        )
                        .child(
                            div()
                                .text_size(px(11.0))
                                .text_color(pal.text_muted)
                                .child(sub),
                        ),
                )
                .child(right_el);
            cloud_card = cloud_card.child(row);
        }

        root = root
            .child(section_title("云端电脑设备管理", pal))
            .child(cloud_card);

        if let Some((ok, ref msg)) = app.cloud_notice {
            root = root.child(
                h_flex()
                    .w_full()
                    .px(px(12.0))
                    .py(px(9.0))
                    .rounded(px(pal.radius))
                    .bg(if ok { pal.green_soft } else { pal.red_soft })
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        theme::icon(if ok {
                            AppIcon::ShieldCheck
                        } else {
                            AppIcon::CircleAlert
                        })
                        .size(px(15.0))
                        .text_color(if ok { pal.green_text } else { pal.red }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(11.5))
                            .text_color(if ok { pal.green_text } else { pal.red })
                            .child(msg.clone()),
                    ),
            );
        }
    }

    // Inline QR login panel when signed out or explicitly switching account.
    if app.account.is_none() || app.show_qr_panel {
        let qr_box = if let Some(qr) = &app.qr_image {
            div()
                .h(px(184.0))
                .w(px(184.0))
                .p(px(10.0))
                .rounded(px(14.0))
                .bg(rgb(0xFFFFFF))
                .border_1()
                .border_color(pal.border)
                .shadow_sm()
                .child(img(qr.clone()).size_full().object_fit(ObjectFit::Contain))
        } else {
            v_flex()
                .h(px(184.0))
                .w(px(184.0))
                .rounded(px(14.0))
                .bg(pal.card_subtle)
                .border_1()
                .border_color(pal.border)
                .items_center()
                .justify_center()
                .gap(px(8.0))
                .child(
                    theme::icon(AppIcon::QrCode)
                        .size(px(36.0))
                        .text_color(pal.text_muted),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(pal.text_muted)
                        .child("等待生成二维码"),
                )
        };

        root = root.child(
            setting_card(pal).child(
                v_flex()
                    .w_full()
                    .p(px(20.0))
                    .items_center()
                    .gap(px(12.0))
                    .child(qr_box)
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_semibold()
                            .text_color(pal.text_primary)
                            .child(app.qr_status.clone()),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                Button::new("acc-gen-qr")
                                    .primary()
                                    .label(if app.qr_image.is_some() {
                                        "刷新二维码"
                                    } else {
                                        "生成登录二维码"
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.start_qr_login(cx);
                                    })),
                            )
                            .when(app.show_qr_panel, |el| {
                                el.child(
                                    Button::new("acc-cancel-qr")
                                        .ghost()
                                        .label("取消")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.cancel_qr_login(cx);
                                        })),
                                )
                            }),
                    ),
            ),
        );
    }

    root.child(
        h_flex()
            .w_full()
            .px(px(12.0))
            .py(px(10.0))
            .rounded(px(pal.radius))
            .bg(pal.card_subtle)
            .items_center()
            .gap(px(8.0))
            .child(
                theme::icon(AppIcon::ShieldCheck)
                    .size(px(15.0))
                    .text_color(pal.accent),
            )
            .child(
                div()
                    .flex_1()
                    .text_size(px(11.5))
                    .text_color(pal.text_secondary)
                    .child("设备证书与账号凭据仅保存在本机私有目录，局域网设备间采用双向 TLS 证书加密直连。"),
            ),
    )
}

fn render_history(
    app: &HyperDropApp,
    pal: Palette,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    let filtered = app.filtered_history_records();

    let filter_pills = h_flex()
        .p(px(2.5))
        .rounded_full()
        .bg(pal.list_control)
        .gap(px(2.0))
        .child(seg_pill(
            "hist-f-all".into(),
            "全部",
            app.history_filter == HistoryFilter::All,
            pal,
            cx.listener(|this, _, _, cx| {
                this.history_filter = HistoryFilter::All;
                this.selected_history_idx = None;
                cx.notify();
            }),
        ))
        .child(seg_pill(
            "hist-f-recv".into(),
            "已收到",
            app.history_filter == HistoryFilter::Received,
            pal,
            cx.listener(|this, _, _, cx| {
                this.history_filter = HistoryFilter::Received;
                this.selected_history_idx = None;
                cx.notify();
            }),
        ))
        .child(seg_pill(
            "hist-f-sent".into(),
            "已发送",
            app.history_filter == HistoryFilter::Sent,
            pal,
            cx.listener(|this, _, _, cx| {
                this.history_filter = HistoryFilter::Sent;
                this.selected_history_idx = None;
                cx.notify();
            }),
        ));

    let mut list_card = setting_card(pal);
    if filtered.is_empty() {
        list_card = list_card.child(
            v_flex()
                .w_full()
                .py(px(48.0))
                .items_center()
                .gap(px(8.0))
                .child(
                    theme::icon(AppIcon::Clock)
                        .size(px(26.0))
                        .text_color(pal.text_muted),
                )
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_semibold()
                        .text_color(pal.text_primary)
                        .child("暂无匹配的传输历史"),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(pal.text_muted)
                        .child("完成发送或接收文件后，记录会自动保存在这里"),
                ),
        );
    } else {
        let len = filtered.len();
        for (idx, rec) in filtered.into_iter().enumerate() {
            let selected = app.selected_history_idx == Some(idx);
            let open_p = rec.path.clone();
            let reveal_p = rec.path.clone();
            let copy_p = rec.path.display().to_string();
            let copy_title = rec.display_title();
            let del_id = rec.id.clone();
            let dir_label = if rec.is_sent {
                format!("发送至 {}", rec.peer_name)
            } else {
                format!("来自 {}", rec.peer_name)
            };
            let sub = if rec.failed {
                format!("{dir_label} · 失败：{}", rec.error)
            } else {
                format!(
                    "{dir_label} · {} · {}",
                    format_bytes(rec.bytes),
                    theme::format_relative_time(rec.timestamp_secs)
                )
            };

            let mut row = h_flex()
                .id(gpui_kit::SharedString::from(format!("hist-row-{idx}")))
                .relative()
                .w_full()
                .min_h(px(62.0))
                .px(px(16.0))
                .py(px(10.0))
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .cursor_pointer()
                .when(selected, |el| el.bg(pal.selection_overlay))
                .when(!selected, |el| el.hover(move |s| s.bg(pal.card_hover)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.selected_history_idx = Some(idx);
                    this.history_notice = None;
                    cx.notify();
                }));

            if idx + 1 < len {
                row = row.border_b_1().border_color(pal.divider);
            }

            row = row
                .when(selected, |el| {
                    el.child(
                        div()
                            .absolute()
                            .left_0()
                            .top(px(10.0))
                            .bottom(px(10.0))
                            .w(px(3.0))
                            .rounded_r(px(3.0))
                            .bg(pal.accent),
                    )
                })
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(12.0))
                        .child(
                            div()
                                .size(px(36.0))
                                .flex_shrink_0()
                                .rounded(px(10.0))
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
                                    .size(px(16.0))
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
                                        .text_size(px(13.5))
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
                                        .text_color(if rec.failed {
                                            pal.red
                                        } else {
                                            pal.text_muted
                                        })
                                        .child(sub),
                                ),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(4.0))
                        .when(!rec.failed, |el| {
                            el.child(home::icon_action_btn(
                                format!("hist-open-{idx}"),
                                AppIcon::ExternalLink,
                                pal,
                                cx.listener(move |_, _, _, cx| {
                                    cx.stop_propagation();
                                    if open_p.exists() {
                                        cx.open_with_system(&open_p);
                                    }
                                }),
                            ))
                            .child(home::icon_action_btn(
                                format!("hist-reveal-{idx}"),
                                AppIcon::FolderOpen,
                                pal,
                                cx.listener(move |_, _, _, cx| {
                                    cx.stop_propagation();
                                    if reveal_p.exists() {
                                        cx.reveal_path(&reveal_p);
                                    }
                                }),
                            ))
                        })
                        .child(home::icon_action_btn(
                            format!("hist-copy-{idx}"),
                            AppIcon::Copy,
                            pal,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                cx.write_to_clipboard(ClipboardItem::new_string(copy_p.clone()));
                                this.history_notice = Some(format!("已复制路径：{copy_title}"));
                                cx.notify();
                            }),
                        ))
                        .child(home::icon_action_btn(
                            format!("hist-del-{idx}"),
                            AppIcon::Trash,
                            pal,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.delete_history_entry(del_id.clone(), cx);
                            }),
                        )),
                );

            list_card = list_card.child(row);
        }
    }

    v_flex()
        .w_full()
        .px(px(24.0))
        .pt(px(6.0))
        .pb(px(24.0))
        .gap(px(12.0))
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(filter_pills)
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(pal.text_muted)
                        .child("↑↓ 选择 · Enter 打开 · Ctrl+C 复制路径 · Del 删除"),
                ),
        )
        .when_some(app.history_notice.as_ref(), |el, note| {
            el.child(
                h_flex()
                    .px(px(12.0))
                    .py(px(7.0))
                    .rounded(px(theme::RADIUS_CARD_SM))
                    .bg(pal.accent_soft)
                    .border_1()
                    .border_color(pal.accent_border)
                    .items_center()
                    .gap(px(7.0))
                    .child(
                        theme::icon(AppIcon::Check)
                            .size(px(13.0))
                            .text_color(pal.accent),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(pal.text_primary)
                            .child(note.clone()),
                    ),
            )
        })
        .child(list_card)
}

fn render_diagnostics(
    app: &HyperDropApp,
    pal: Palette,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    let mut root = v_flex()
        .w_full()
        .p(px(20.0))
        .gap(px(12.0))
        .child(page_header(
            "诊断与日志",
            "一键分析局域网发现、会话建连和传输异常，支持复制脱敏诊断报告",
            pal,
        ));

    let log_dir = app.logs_dir.clone();

    #[cfg(target_os = "windows")]
    let fw_needs_attention = app
        .diag_report
        .as_ref()
        .is_some_and(|r| r.has_firewall_issue());
    #[cfg(not(target_os = "windows"))]
    let fw_needs_attention = false;

    let scope_pills = h_flex()
        .p(px(2.0))
        .rounded(px(8.0))
        .bg(pal.card_subtle)
        .border_1()
        .border_color(pal.border)
        .child(seg_pill(
            "diag-scope-cur".into(),
            "本次运行",
            app.diag_current_run_only,
            pal,
            cx.listener(|this, _, window, cx| {
                this.set_diag_scope(true, window, cx);
            }),
        ))
        .child(seg_pill(
            "diag-scope-all".into(),
            "全部日志",
            !app.diag_current_run_only,
            pal,
            cx.listener(|this, _, window, cx| {
                this.set_diag_scope(false, window, cx);
            }),
        ));

    let status_badge = if let Some(rep) = &app.diag_report {
        let (bg, fg) = match rep.overall {
            Severity::Ok => (pal.green_soft, pal.green_text),
            Severity::Warn => (pal.amber_soft, pal.amber),
            Severity::Error => (pal.red_soft, pal.red),
        };
        let suffix = if app.diag_loading { " · 更新中…" } else { "" };
        div()
            .px(px(10.0))
            .py(px(4.0))
            .rounded_full()
            .bg(bg)
            .text_size(px(11.5))
            .font_semibold()
            .text_color(fg)
            .child(format!(
                "{} · 已扫描 {} 行日志{suffix}",
                rep.overall_label(),
                rep.stats.lines_scanned
            ))
    } else if app.diag_loading {
        div()
            .px(px(10.0))
            .py(px(4.0))
            .rounded_full()
            .bg(pal.accent_soft)
            .text_size(px(11.5))
            .font_semibold()
            .text_color(pal.accent)
            .child("正在后台分析日志与防火墙状态…")
    } else {
        div()
            .text_size(px(11.5))
            .text_color(pal.text_muted)
            .child("点击下方按钮开始日志诊断")
    };

    let status_row = h_flex()
        .w_full()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(status_badge)
        .child(scope_pills);

    #[allow(unused_mut)]
    let mut actions_row = h_flex().w_full().items_center().justify_between().gap(px(8.0));

    #[allow(unused_mut)]
    let mut left_actions = h_flex().items_center().gap(px(6.0));
    #[cfg(target_os = "windows")]
    {
        let fw_btn = Button::new("diag-fw-allow").label(if app.fw_configuring {
            "授权配置中…"
        } else {
            "一键放行防火墙（自动提权）"
        });
        let fw_btn = if fw_needs_attention {
            fw_btn.primary()
        } else {
            fw_btn.ghost()
        }
        .on_click(cx.listener(|this, _, window, cx| {
            this.configure_firewall(window, cx);
        }));
        left_actions = left_actions.child(fw_btn);
    }

    let copy_btn = Button::new("diag-copy").label(if app.diag_copied {
        "已复制报告"
    } else {
        "复制脱敏报告"
    });
    let copy_btn = if fw_needs_attention {
        copy_btn.ghost()
    } else {
        copy_btn.primary()
    }
    .on_click(cx.listener(|this, _, _, cx| {
        if let Some(rep) = &this.diag_report {
            cx.write_to_clipboard(ClipboardItem::new_string(rep.to_feedback_markdown()));
            this.diag_copied = true;
            cx.notify();
        }
    }));

    let right_actions = h_flex()
        .items_center()
        .gap(px(6.0))
        .child(
            Button::new("diag-refresh")
                .ghost()
                .label(if app.diag_loading {
                    "分析中…"
                } else {
                    "重新解析"
                })
                .on_click(cx.listener(|this, _, window, cx| {
                    if !this.diag_loading {
                        this.run_diagnostics(window, cx);
                    }
                })),
        )
        .child(copy_btn)
        .child(
            Button::new("diag-open-dir")
                .ghost()
                .label("日志目录")
                .on_click(move |_, _, cx| {
                    let _ = std::fs::create_dir_all(&log_dir);
                    cx.open_with_system(&log_dir);
                }),
        );

    actions_row = actions_row.child(left_actions).child(right_actions);

    root = root.child(status_row).child(actions_row);

    #[cfg(target_os = "windows")]
    if let Some((ok, ref msg)) = app.fw_notice {
        root = root.child(
            h_flex()
                .w_full()
                .px(px(12.0))
                .py(px(9.0))
                .rounded(px(pal.radius))
                .bg(if ok { pal.green_soft } else { pal.red_soft })
                .items_center()
                .gap(px(8.0))
                .child(
                    theme::icon(if ok {
                        AppIcon::ShieldCheck
                    } else {
                        AppIcon::CircleAlert
                    })
                    .size(px(15.0))
                    .text_color(if ok { pal.green_text } else { pal.red }),
                )
                .child(
                    div()
                        .flex_1()
                        .text_size(px(11.5))
                        .text_color(if ok { pal.green_text } else { pal.red })
                        .child(msg.clone()),
                ),
        );
    }

    if let Some(rep) = &app.diag_report {
        let stats = &rep.stats;
        let kpi = |label: &'static str, value: String| {
            v_flex()
                .flex_1()
                .p(px(10.0))
                .rounded(px(pal.radius))
                .bg(pal.card_bg)
                .border_1()
                .border_color(pal.border)
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(16.0))
                        .font_bold()
                        .text_color(pal.text_primary)
                        .child(value),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(pal.text_muted)
                        .child(label),
                )
        };

        root = root.child(
            h_flex()
                .w_full()
                .gap(px(8.0))
                .child(kpi("发现设备", stats.discovered_events.to_string()))
                .child(kpi("会话建连", stats.sessions_connected.to_string()))
                .child(kpi("传输成功", stats.transfers_completed.to_string()))
                .child(kpi(
                    "异常告警",
                    (stats.transfers_failed.max(stats.tcp_timeout_count)
                        + stats.auth_error_count
                        + stats.code_36018_count)
                        .to_string(),
                )),
        );

        if !rep.issues.is_empty() {
            let mut issue_card = setting_card(pal);
            let total = rep.issues.len();
            for (idx, issue) in rep.issues.iter().enumerate() {
                let color = match issue.severity {
                    Severity::Error => pal.red,
                    Severity::Warn => pal.amber,
                    Severity::Ok => pal.green_text,
                };
                let mut item = v_flex().w_full().p(px(12.0)).gap(px(5.0));
                if idx + 1 < total {
                    item = item.border_b_1().border_color(pal.divider);
                }
                item = item
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_semibold()
                                    .text_color(color)
                                    .child(issue.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(pal.text_muted)
                                    .child(format!("{} 次", issue.count)),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(pal.text_secondary)
                            .child(format!("原因：{}", issue.cause)),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(pal.text_primary)
                            .child(format!("建议：{}", issue.suggestion)),
                    );
                if !issue.evidence.trim().is_empty() {
                    item = item.child(
                        div()
                            .w_full()
                            .px(px(8.0))
                            .py(px(5.0))
                            .rounded(px(6.0))
                            .bg(pal.card_subtle)
                            .border_1()
                            .border_color(pal.border)
                            .text_size(px(10.5))
                            .text_color(pal.text_muted)
                            .child(format!("日志证据：{}", issue.evidence)),
                    );
                }
                issue_card = issue_card.child(item);
            }
            root = root.child(section_title("检测到的问题", pal)).child(issue_card);
        }

        if !rep.env_notes.is_empty() {
            let mut env_card = setting_card(pal).p(px(12.0)).gap(px(4.0));
            for note in &rep.env_notes {
                env_card = env_card.child(
                    div()
                        .text_size(px(11.5))
                        .text_color(pal.text_secondary)
                        .child(format!("• {note}")),
                );
            }
            root = root.child(section_title("环境自检", pal)).child(env_card);
        }
    }

    // Live runtime log tail rendered from a single cached SharedString (avoids 60 per-frame div layouts).
    let mut log_box = v_flex()
        .w_full()
        .max_h(px(220.0))
        .overflow_y_scrollbar()
        .p(px(12.0))
        .rounded(px(pal.radius))
        .bg(pal.card_subtle)
        .border_1()
        .border_color(pal.border);

    if app.logs_text_cache.is_empty() {
        log_box = log_box.child(
            div()
                .text_size(px(11.5))
                .text_color(pal.text_muted)
                .child("暂无实时运行日志"),
        );
    } else {
        log_box = log_box.child(
            div()
                .w_full()
                .text_size(px(11.0))
                .text_color(pal.text_secondary)
                .child(app.logs_text_cache.clone()),
        );
    }

    root.child(section_title("实时运行日志", pal))
        .child(log_box)
}

fn render_about(
    app: &HyperDropApp,
    pal: Palette,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    let data_dir = app.data_dir.clone();
    let logs_dir = app.logs_dir.clone();

    v_flex()
        .w_full()
        .p(px(20.0))
        .gap(px(14.0))
        .child(page_header(
            "关于 HyperDrop",
            "纯 Rust 原生 Windows x64 小米澎湃快传客户端",
            pal,
        ))
        .child(
            setting_card(pal).child(
                v_flex()
                    .w_full()
                    .p(px(18.0))
                    .gap(px(10.0))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .h(px(44.0))
                                    .w(px(44.0))
                                    .rounded(px(12.0))
                                    .bg(pal.accent)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        theme::icon(AppIcon::Zap)
                                            .size(px(22.0))
                                            .text_color(pal.accent_fg),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .gap(px(2.0))
                                    .child(
                                        div()
                                            .text_size(px(16.0))
                                            .font_bold()
                                            .text_color(pal.text_primary)
                                            .child("HyperDrop · 澎湃快传"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.0))
                                            .text_color(pal.text_muted)
                                            .child(format!(
                                                "版本 v{} · Windows x64 · GPUI 原生渲染",
                                                env!("CARGO_PKG_VERSION")
                                            )),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(pal.text_secondary)
                            .child("支持小米互传高速双向文件传输（LAN / Wi-Fi Direct）、多设备同时在线、跨设备文本与图片剪贴板同步，以及轻量化系统托盘常驻后台。"),
                    ),
            ),
        )
        .child(section_title("更新", pal))
        .child(render_update_card(app, pal, "about", cx))
        .child(section_title("快捷目录与链接", pal))
        .child(
            setting_card(pal)
                .child(setting_row(
                    "应用配置与数据目录",
                    &data_dir.display().to_string(),
                    pal,
                    true,
                    Button::new("about-open-data")
                        .ghost()
                        .label("打开")
                        .on_click(move |_, _, cx| {
                            let _ = std::fs::create_dir_all(&data_dir);
                            cx.open_with_system(&data_dir);
                        }),
                ))
                .child(setting_row(
                    "运行日志目录",
                    &logs_dir.display().to_string(),
                    pal,
                    true,
                    Button::new("about-open-logs")
                        .ghost()
                        .label("打开")
                        .on_click(move |_, _, cx| {
                            let _ = std::fs::create_dir_all(&logs_dir);
                            cx.open_with_system(&logs_dir);
                        }),
                ))
                .child(setting_row(
                    "开源项目仓库",
                    "https://github.com/ZeroYe/HyperDrop",
                    pal,
                    false,
                    Button::new("about-open-repo")
                        .ghost()
                        .label("访问 GitHub")
                        .on_click(|_, _, cx| {
                            cx.open_url("https://github.com/ZeroYe/HyperDrop");
                        }),
                )),
        )
}

fn format_last_checked_suffix(ts: Option<u64>) -> String {
    match ts {
        Some(secs) => {
            let rel = theme::format_relative_time(secs);
            if rel == "刚刚" {
                "上次检查于刚刚".into()
            } else {
                format!("上次检查于 {rel}")
            }
        }
        None => "尚未检查".into(),
    }
}

fn render_update_card(
    app: &HyperDropApp,
    pal: Palette,
    id_prefix: &'static str,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    use crate::updater::{RELEASES_PAGE_URL, UpdatePhase};

    let upd = &app.update;
    let ver = &upd.current_version;
    let last_checked = upd.last_checked_secs.or(app.config.last_update_check_secs);
    let latest_ver = upd.latest_version.as_deref().unwrap_or("");
    let release_url = upd
        .release_url
        .clone()
        .unwrap_or_else(|| RELEASES_PAGE_URL.to_string());

    let dl_ratio = if upd.total_bytes > 0 {
        (upd.downloaded_bytes as f32 / upd.total_bytes as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dl_pct = (dl_ratio * 100.0).round() as u32;

    let (subtitle, subtitle_color) = match upd.phase {
        UpdatePhase::Idle => (
            format!("HyperDrop {ver} · {}", format_last_checked_suffix(last_checked)),
            pal.text_muted,
        ),
        UpdatePhase::Checking => (
            format!("HyperDrop {ver} · 正在检查更新…"),
            pal.accent,
        ),
        UpdatePhase::UpToDate => (
            format!(
                "HyperDrop {ver} · 已是最新版本 · {}",
                format_last_checked_suffix(last_checked)
            ),
            pal.text_muted,
        ),
        UpdatePhase::Available => (
            format!("HyperDrop {ver} · 发现新版本 v{latest_ver}"),
            pal.accent,
        ),
        UpdatePhase::Downloading => {
            let progress_text = if upd.total_bytes > 0 {
                format!(
                    "正在下载 v{latest_ver}（{} / {} · {dl_pct}%）",
                    format_bytes(upd.downloaded_bytes),
                    format_bytes(upd.total_bytes)
                )
            } else {
                format!("正在下载 v{latest_ver}…")
            };
            (format!("HyperDrop {ver} · {progress_text}"), pal.accent)
        }
        UpdatePhase::ReadyToInstall => (
            format!("HyperDrop {ver} · 新版本 v{latest_ver} 已就绪，下次打开生效"),
            pal.green_text,
        ),
        UpdatePhase::Applying => (
            format!("HyperDrop {ver} · 正在重启并安装更新…"),
            pal.accent,
        ),
        UpdatePhase::Failed => (
            format!(
                "HyperDrop {ver} · 更新失败 · {}",
                format_last_checked_suffix(last_checked)
            ),
            pal.red,
        ),
    };

    let release_url_btn = release_url.clone();
    let version_action: gpui_kit::AnyElement = match upd.phase {
        UpdatePhase::Idle | UpdatePhase::UpToDate | UpdatePhase::Failed => div()
            .id(gpui_kit::SharedString::from(format!("{id_prefix}-upd-check")))
            .flex_shrink_0()
            .h(px(30.0))
            .px(px(14.0))
            .rounded(px(8.0))
            .bg(pal.card_bg)
            .border_1()
            .border_color(pal.border)
            .shadow_xs()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .whitespace_nowrap()
            .text_size(px(12.0))
            .font_semibold()
            .text_color(pal.text_primary)
            .hover(move |s| s.bg(pal.card_hover))
            .on_click(cx.listener(|this, _, _, cx| {
                this.check_for_updates(cx);
            }))
            .child("检查更新")
            .into_any_element(),
        UpdatePhase::Checking => div()
            .flex_shrink_0()
            .h(px(30.0))
            .px(px(14.0))
            .rounded(px(8.0))
            .bg(pal.card_subtle)
            .border_1()
            .border_color(pal.divider)
            .flex()
            .items_center()
            .justify_center()
            .whitespace_nowrap()
            .text_size(px(12.0))
            .font_semibold()
            .text_color(pal.text_muted)
            .child("检查中…")
            .into_any_element(),
        UpdatePhase::Available => h_flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .id(gpui_kit::SharedString::from(format!("{id_prefix}-upd-open-rel")))
                    .flex_shrink_0()
                    .h(px(30.0))
                    .px(px(11.0))
                    .rounded(px(8.0))
                    .bg(pal.card_bg)
                    .border_1()
                    .border_color(pal.border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .whitespace_nowrap()
                    .text_size(px(12.0))
                    .text_color(pal.text_secondary)
                    .hover(move |s| s.bg(pal.card_hover).text_color(pal.text_primary))
                    .on_click(move |_, _, cx| {
                        cx.open_url(&release_url_btn);
                    })
                    .child("查看说明"),
            )
            .child(
                div()
                    .id(gpui_kit::SharedString::from(format!("{id_prefix}-upd-download")))
                    .flex_shrink_0()
                    .h(px(30.0))
                    .px(px(13.0))
                    .rounded(px(8.0))
                    .bg(pal.accent)
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .whitespace_nowrap()
                    .text_size(px(12.0))
                    .font_semibold()
                    .text_color(pal.accent_fg)
                    .hover(move |s| s.bg(pal.accent_hover))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.download_update(cx);
                    }))
                    .child("下载更新"),
            )
            .into_any_element(),
        UpdatePhase::Downloading => div()
            .flex_shrink_0()
            .h(px(30.0))
            .px(px(12.0))
            .rounded(px(8.0))
            .bg(pal.accent_soft)
            .border_1()
            .border_color(pal.accent_border)
            .flex()
            .items_center()
            .justify_center()
            .whitespace_nowrap()
            .text_size(px(12.0))
            .font_semibold()
            .text_color(pal.accent)
            .child(if upd.total_bytes > 0 {
                format!("{dl_pct}%")
            } else {
                "下载中…".into()
            })
            .into_any_element(),
        UpdatePhase::ReadyToInstall => h_flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .id(gpui_kit::SharedString::from(format!("{id_prefix}-upd-ready-rel")))
                    .flex_shrink_0()
                    .h(px(30.0))
                    .px(px(11.0))
                    .rounded(px(8.0))
                    .bg(pal.card_bg)
                    .border_1()
                    .border_color(pal.border)
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .whitespace_nowrap()
                    .text_size(px(12.0))
                    .text_color(pal.text_secondary)
                    .hover(move |s| s.bg(pal.card_hover).text_color(pal.text_primary))
                    .on_click(move |_, _, cx| {
                        cx.open_url(&release_url_btn);
                    })
                    .child("更新日志"),
            )
            .child(
                div()
                    .id(gpui_kit::SharedString::from(format!("{id_prefix}-upd-install")))
                    .flex_shrink_0()
                    .h(px(30.0))
                    .px(px(13.0))
                    .rounded(px(8.0))
                    .bg(pal.accent)
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .whitespace_nowrap()
                    .text_size(px(12.0))
                    .font_semibold()
                    .text_color(pal.accent_fg)
                    .hover(move |s| s.bg(pal.accent_hover))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.install_update(cx);
                    }))
                    .child("立即重启更新"),
            )
            .into_any_element(),
        UpdatePhase::Applying => div()
            .flex_shrink_0()
            .h(px(30.0))
            .px(px(14.0))
            .rounded(px(8.0))
            .bg(pal.card_subtle)
            .border_1()
            .border_color(pal.divider)
            .flex()
            .items_center()
            .justify_center()
            .whitespace_nowrap()
            .text_size(px(12.0))
            .font_semibold()
            .text_color(pal.text_muted)
            .child("正在重启…")
            .into_any_element(),
    };

    let mut version_row = v_flex()
        .w_full()
        .px(px(14.0))
        .py(px(12.0))
        .gap(px(8.0))
        .border_b_1()
        .border_color(pal.divider)
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap(px(12.0))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .font_semibold()
                                .text_color(pal.text_primary)
                                .child("版本"),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(subtitle_color)
                                .child(subtitle),
                        ),
                )
                .child(version_action),
        );

    if upd.phase == UpdatePhase::Downloading {
        version_row = version_row.child(
            div()
                .w_full()
                .h(px(4.0))
                .rounded_full()
                .bg(pal.card_subtle)
                .overflow_hidden()
                .child(
                    div()
                        .h_full()
                        .w(gpui_kit::relative(dl_ratio.max(0.04)))
                        .rounded_full()
                        .bg(pal.accent),
                ),
        );
    }

    if matches!(
        upd.phase,
        UpdatePhase::Available | UpdatePhase::ReadyToInstall
    ) && let Some(ref notes) = upd.release_notes
    {
        version_row = version_row.child(
            div()
                .w_full()
                .px(px(10.0))
                .py(px(8.0))
                .rounded(px(8.0))
                .bg(pal.card_subtle)
                .border_1()
                .border_color(pal.divider)
                .text_size(px(11.0))
                .text_color(pal.text_secondary)
                .child(notes.clone()),
        );
    }

    if let Some(ref err) = upd.error {
        let manual_url = release_url.clone();
        version_row = version_row.child(
            h_flex()
                .w_full()
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(8.0))
                .bg(pal.red_soft)
                .border_1()
                .border_color(pal.red_border)
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.0))
                        .text_color(pal.red)
                        .child(err.clone()),
                )
                .child(
                    div()
                        .id(gpui_kit::SharedString::from(format!(
                            "{id_prefix}-upd-manual-dl"
                        )))
                        .flex_shrink_0()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .bg(pal.card_bg)
                        .border_1()
                        .border_color(pal.red_border)
                        .cursor_pointer()
                        .whitespace_nowrap()
                        .text_size(px(11.0))
                        .font_semibold()
                        .text_color(pal.red)
                        .hover(move |s| s.bg(pal.card_hover))
                        .on_click(move |_, _, cx| {
                            cx.open_url(&manual_url);
                        })
                        .child("手动下载"),
                ),
        );
    }

    let has_cfg_token = app.config.github_token.is_some();
    let has_env_token = crate::updater::has_env_github_token();
    let (token_badge_label, token_badge_bg, token_badge_fg) = if has_cfg_token {
        ("已配置 · 5000 次/小时", pal.green_soft, pal.green_text)
    } else if has_env_token {
        ("环境变量已启用", pal.green_soft, pal.green_text)
    } else {
        ("默认免限流", pal.accent_soft, pal.accent)
    };
    let token_busy = matches!(
        upd.phase,
        UpdatePhase::Checking | UpdatePhase::Downloading | UpdatePhase::Applying
    );

    let github_token_row = v_flex()
        .w_full()
        .px(px(14.0))
        .py(px(12.0))
        .gap(px(8.0))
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
                            div()
                                .text_size(px(13.0))
                                .font_semibold()
                                .text_color(pal.text_primary)
                                .child("GitHub Token（可选）"),
                        )
                        .child(
                            div()
                                .px(px(7.0))
                                .py(px(1.5))
                                .rounded_full()
                                .bg(token_badge_bg)
                                .text_size(px(10.5))
                                .font_semibold()
                                .text_color(token_badge_fg)
                                .child(token_badge_label),
                        ),
                )
                .child(
                    div()
                        .id(gpui_kit::SharedString::from(format!(
                            "{id_prefix}-upd-get-token"
                        )))
                        .flex_shrink_0()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .whitespace_nowrap()
                        .text_size(px(11.0))
                        .font_semibold()
                        .text_color(pal.accent)
                        .hover(move |s| s.bg(pal.accent_soft))
                        .on_click(|_, _, cx| {
                            cx.open_url(crate::updater::GITHUB_TOKENS_URL);
                        })
                        .child("申请只读 Token"),
                ),
        )
        .child(
            div()
                .text_size(px(11.5))
                .text_color(pal.text_muted)
                .child(
                    "默认已采用免限流方式检查更新；如配置公开只读 PAT（仅保存在本机），可将 GitHub API 限额提升至 5000 次/小时。",
                ),
        )
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            Input::new(&app.github_token_input)
                                .mask_toggle()
                                .cleanable(true),
                        ),
                )
                .child(
                    div()
                        .id(gpui_kit::SharedString::from(format!(
                            "{id_prefix}-upd-save-token"
                        )))
                        .flex_shrink_0()
                        .h(px(32.0))
                        .px(px(12.0))
                        .rounded(px(8.0))
                        .bg(if token_busy { pal.card_subtle } else { pal.card_bg })
                        .border_1()
                        .border_color(if token_busy { pal.divider } else { pal.border })
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(!token_busy, |el| {
                            el.cursor_pointer()
                                .shadow_xs()
                                .hover(move |s| s.bg(pal.card_hover))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.save_github_token_and_check(cx);
                                }))
                        })
                        .whitespace_nowrap()
                        .text_size(px(12.0))
                        .font_semibold()
                        .text_color(if token_busy {
                            pal.text_muted
                        } else {
                            pal.text_primary
                        })
                        .child("保存并检查"),
                ),
        );

    setting_card(pal)
        .child(version_row)
        .child(setting_row(
            "自动检查更新",
            "HyperDrop 打开期间每天一次。",
            pal,
            true,
            Switch::new(gpui_kit::SharedString::from(format!(
                "{id_prefix}-sw-auto-check-update"
            )))
            .checked(app.config.auto_check_updates)
            .on_click(cx.listener(|this, checked, _, cx| {
                this.config.auto_check_updates = *checked;
                this.save_config();
                cx.notify();
            })),
        ))
        .child(setting_row(
            "自动下载并安装更新",
            "更新会在下次打开 HyperDrop 时生效。",
            pal,
            true,
            Switch::new(gpui_kit::SharedString::from(format!(
                "{id_prefix}-sw-auto-dl-update"
            )))
            .checked(app.config.auto_download_updates)
            .on_click(cx.listener(|this, checked, _, cx| {
                this.config.auto_download_updates = *checked;
                this.save_config();
                cx.notify();
            })),
        ))
        .child(github_token_row)
}

fn seg_pill(
    id: String,
    label: &'static str,
    active: bool,
    pal: Palette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    let mut el = div()
        .id(gpui_kit::SharedString::from(id))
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
            .text_color(pal.text_primary)
            .shadow_xs();
    } else {
        el = el
            .text_color(pal.text_secondary)
            .hover(move |s| s.text_color(pal.text_primary));
    }

    el.child(label)
}
