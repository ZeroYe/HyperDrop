//! Extension Plugins Center (`扩展插件`) UI page.
//! Allows users to browse official isolated plugins (`hyperdrop-mirror` and planned Phase 2
//! wireless camera), install/update via rate-limit-free SHA-256 verified downloads, import
//! local `.zip` bundles, uninstall, and launch Mirror directly.
use super::{
    HyperDropApp,
    theme::{self, AppIcon, Palette},
};
use crate::{
    daemon::format_bytes,
    plugins::{PluginInstallState, PluginItemSnapshot},
};
use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, px,
    component::{StyledExt as _, h_flex, v_flex},
};
use hyperdrop_plugin_ipc::{CAMERA_PLUGIN_ID, MIRROR_PLUGIN_ID};

pub fn render_plugins_page(
    app: &HyperDropApp,
    pal: Palette,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    let snap = &app.plugins;
    let refreshing = snap.refreshing;
    let plugins_dir_open = snap.plugins_dir.clone();
    let release_url = snap.release_url.clone();

    let mut page = v_flex()
        .w_full()
        .p(px(20.0))
        .gap(px(14.0))
        .child(
            h_flex()
                .w_full()
                .items_start()
                .justify_between()
                .gap(px(12.0))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(3.0))
                        .child(
                            div()
                                .text_size(px(18.0))
                                .font_bold()
                                .text_color(pal.text_primary)
                                .child("扩展插件"),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(pal.text_muted)
                                .child("按需安装独立功能模块，主程序保持轻量；插件以隔离进程运行并采用本地挑战-响应认证。"),
                        ),
                )
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(px(6.0))
                        .child(action_btn(
                            "plugins-import-local",
                            AppIcon::FolderOpen,
                            "导入本地包",
                            false,
                            pal,
                            cx.listener(|this, _, window, cx| {
                                this.pick_plugin_zip_async(
                                    MIRROR_PLUGIN_ID.to_string(),
                                    window,
                                    cx,
                                );
                            }),
                        ))
                        .child(action_btn(
                            "plugins-refresh-catalog",
                            AppIcon::RefreshCw,
                            if refreshing { "刷新中…" } else { "刷新目录" },
                            false,
                            pal,
                            cx.listener(|this, _, _, cx| {
                                this.refresh_plugins(cx);
                            }),
                        )),
                ),
        );

    if let Some((ok, ref msg)) = snap.notice {
        page = page.child(
            h_flex()
                .w_full()
                .px(px(12.0))
                .py(px(9.0))
                .rounded(px(10.0))
                .bg(if ok { pal.accent_soft } else { pal.red_soft })
                .border_1()
                .border_color(if ok { pal.accent_border } else { pal.red_border })
                .items_center()
                .gap(px(8.0))
                .child(
                    theme::icon(if ok {
                        AppIcon::Info
                    } else {
                        AppIcon::TriangleAlert
                    })
                    .size(px(14.0))
                    .text_color(if ok { pal.accent } else { pal.red }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.5))
                        .text_color(if ok { pal.text_primary } else { pal.red })
                        .child(msg.clone()),
                ),
        );
    }

    // Plugin cards
    let mut cards = v_flex().w_full().gap(px(12.0));
    for item in &snap.items {
        cards = cards.child(render_plugin_card(app, item, pal, cx));
    }
    page = page.child(cards);

    // Security & isolation summary card
    page = page.child(
        v_flex()
            .w_full()
            .rounded(px(pal.radius))
            .bg(pal.card_bg)
            .border_1()
            .border_color(pal.border)
            .p(px(14.0))
            .gap(px(10.0))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .h(px(26.0))
                                    .w(px(26.0))
                                    .rounded(px(7.0))
                                    .bg(pal.green_soft)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        theme::icon(AppIcon::ShieldCheck)
                                            .size(px(14.0))
                                            .text_color(pal.green_text),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(13.0))
                                    .font_semibold()
                                    .text_color(pal.text_primary)
                                    .child("隔离安全与按需加载架构"),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(subtle_link_btn(
                                "plugins-open-dir",
                                AppIcon::FolderOpen,
                                "插件目录",
                                pal,
                                move |_, _, _| {
                                    let _ = std::fs::create_dir_all(&plugins_dir_open);
                                    let _ = open::that(&plugins_dir_open);
                                },
                            ))
                            .child(subtle_link_btn(
                                "plugins-open-release",
                                AppIcon::ExternalLink,
                                "发布页",
                                pal,
                                move |_, _, _| {
                                    let _ = open::that(&release_url);
                                },
                            )),
                    ),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.0))
                    .child(arch_pill(
                        "独立进程隔离",
                        "解码器崩溃不影响主程序文件传输与剪贴板，断连自动回收手机虚拟屏",
                        pal,
                    ))
                    .child(arch_pill(
                        "SHA-256 + 挑战认证",
                        "下载严格校验哈希与防路径穿越，本地 IPC 使用一次性 256-bit 令牌",
                        pal,
                    )),
            ),
    );

    page
}

fn render_plugin_card(
    app: &HyperDropApp,
    item: &PluginItemSnapshot,
    pal: Palette,
    cx: &mut Context<HyperDropApp>,
) -> impl IntoElement {
    let icon_kind = match item.id.as_str() {
        MIRROR_PLUGIN_ID => AppIcon::MonitorPlay,
        CAMERA_PLUGIN_ID => AppIcon::Camera,
        _ => AppIcon::Blocks,
    };

    let (status_label, status_bg, status_fg) = match &item.state {
        PluginInstallState::Installed {
            local_bundled: true,
            ..
        } => ("已就绪 · 本地内置", pal.green_soft, pal.green_text),
        PluginInstallState::Installed { .. } => ("已安装", pal.green_soft, pal.green_text),
        PluginInstallState::UpdateAvailable { .. } => ("可更新", pal.accent_soft, pal.accent),
        PluginInstallState::Downloading { .. } => ("下载中", pal.accent_soft, pal.accent),
        PluginInstallState::Installing => ("安装中", pal.accent_soft, pal.accent),
        PluginInstallState::NotInstalled => ("未安装", pal.card_subtle, pal.text_muted),
        PluginInstallState::Planned => ("二期规划", pal.amber_soft, pal.amber),
        PluginInstallState::Failed { .. } => ("安装失败", pal.red_soft, pal.red),
    };

    let version_text = match &item.state {
        PluginInstallState::Installed { version, .. } => format!("v{version}"),
        PluginInstallState::UpdateAvailable {
            installed_version,
            latest_version,
            ..
        } => format!("v{installed_version} → v{latest_version}"),
        PluginInstallState::Planned => item.latest_version.clone(),
        _ => format!("v{}", item.latest_version),
    };

    let mut caps_row = h_flex().w_full().flex_wrap().gap(px(6.0));
    for cap in &item.capabilities {
        caps_row = caps_row.child(
            div()
                .px(px(8.0))
                .py(px(2.5))
                .rounded(px(6.0))
                .bg(pal.card_subtle)
                .border_1()
                .border_color(pal.divider)
                .text_size(px(10.5))
                .text_color(pal.text_secondary)
                .child(cap.clone()),
        );
    }

    let mut card = v_flex()
        .w_full()
        .rounded(px(pal.radius))
        .bg(pal.card_bg)
        .border_1()
        .border_color(if item.is_ready() {
            pal.accent_border
        } else {
            pal.border
        })
        .overflow_hidden()
        .child(
            v_flex()
                .w_full()
                .p(px(15.0))
                .gap(px(10.0))
                .child(
                    h_flex()
                        .w_full()
                        .items_start()
                        .gap(px(12.0))
                        .child(
                            div()
                                .flex_shrink_0()
                                .h(px(44.0))
                                .w(px(44.0))
                                .rounded(px(11.0))
                                .bg(if item.available {
                                    pal.accent_soft
                                } else {
                                    pal.card_subtle
                                })
                                .border_1()
                                .border_color(if item.available {
                                    pal.accent_border
                                } else {
                                    pal.border
                                })
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    theme::icon(icon_kind)
                                        .size(px(21.0))
                                        .text_color(if item.available {
                                            pal.accent
                                        } else {
                                            pal.text_muted
                                        }),
                                ),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(4.0))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(7.0))
                                        .child(
                                            div()
                                                .text_size(px(14.5))
                                                .font_bold()
                                                .text_color(pal.text_primary)
                                                .child(item.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .px(px(7.0))
                                                .py(px(1.5))
                                                .rounded_full()
                                                .bg(pal.card_subtle)
                                                .text_size(px(10.5))
                                                .font_semibold()
                                                .text_color(pal.text_secondary)
                                                .child(version_text),
                                        )
                                        .child(
                                            div()
                                                .px(px(7.0))
                                                .py(px(1.5))
                                                .rounded_full()
                                                .bg(status_bg)
                                                .text_size(px(10.5))
                                                .font_semibold()
                                                .text_color(status_fg)
                                                .child(status_label),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(12.0))
                                        .font_medium()
                                        .text_color(pal.text_secondary)
                                        .child(item.summary.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(pal.text_muted)
                                        .child(item.description.clone()),
                                ),
                        ),
                )
                .child(caps_row),
        );

    // Download progress bar
    if let PluginInstallState::Downloading {
        downloaded_bytes,
        total_bytes,
    } = item.state
    {
        let ratio = if total_bytes > 0 {
            (downloaded_bytes as f32 / total_bytes as f32).clamp(0.02, 1.0)
        } else {
            0.25
        };
        let label = if total_bytes > 0 {
            format!(
                "正在下载 {} / {} ({:.0}%)",
                format_bytes(downloaded_bytes),
                format_bytes(total_bytes),
                ratio * 100.0
            )
        } else {
            format!("正在下载 {}…", format_bytes(downloaded_bytes))
        };
        card = card.child(
            v_flex()
                .w_full()
                .px(px(15.0))
                .pb(px(12.0))
                .gap(px(5.0))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(pal.accent)
                        .child(label),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(6.0))
                        .rounded_full()
                        .bg(pal.card_subtle)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .rounded_full()
                                .bg(pal.accent)
                                .w(gpui_kit::relative(ratio)),
                        ),
                ),
        );
    }

    if let PluginInstallState::Failed { ref message } = item.state {
        card = card.child(
            div()
                .mx(px(15.0))
                .mb(px(12.0))
                .px(px(10.0))
                .py(px(7.0))
                .rounded(px(8.0))
                .bg(pal.red_soft)
                .border_1()
                .border_color(pal.red_border)
                .text_size(px(11.0))
                .text_color(pal.red)
                .child(message.clone()),
        );
    }

    // Bottom footer bar with metadata + action buttons
    let meta_text = if !item.available {
        "按需插件 · 二期开放下载".to_string()
    } else if let Some(ref exe) = item.executable_path {
        format!(
            "可执行文件：{}",
            exe.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| item.entry_exe.clone())
        )
    } else if item.size_bytes > 0 {
        format!(
            "独立安装包：{} · {}",
            item.asset_name,
            format_bytes(item.size_bytes)
        )
    } else {
        format!("独立安装包：{}（SHA-256 校验）", item.asset_name)
    };

    let plugin_id_install = item.id.clone();
    let plugin_id_import = item.id.clone();
    let plugin_id_uninstall = item.id.clone();
    let can_uninstall = matches!(
        item.state,
        PluginInstallState::Installed {
            local_bundled: false,
            ..
        } | PluginInstallState::UpdateAvailable {
            local_bundled: false,
            ..
        }
    );
    let has_update = matches!(item.state, PluginInstallState::UpdateAvailable { .. });
    let online_count = app.connected_peers.len();

    let mut actions = h_flex().flex_shrink_0().items_center().gap(px(6.0));
    if !item.available {
        actions = actions.child(
            div()
                .h(px(30.0))
                .px(px(11.0))
                .rounded(px(8.0))
                .bg(pal.card_subtle)
                .border_1()
                .border_color(pal.border)
                .flex()
                .items_center()
                .text_size(px(11.5))
                .text_color(pal.text_muted)
                .child("敬请期待"),
        );
    } else if item.is_busy() {
        actions = actions.child(
            div()
                .h(px(30.0))
                .px(px(12.0))
                .rounded(px(8.0))
                .bg(pal.accent_soft)
                .flex()
                .items_center()
                .text_size(px(11.5))
                .font_semibold()
                .text_color(pal.accent)
                .child("处理中…"),
        );
    } else if item.is_ready() {
        if can_uninstall {
            actions = actions.child(action_btn(
                format!("plugin-uninstall-{}", item.id),
                AppIcon::Trash,
                "卸载",
                false,
                pal,
                cx.listener(move |this, _, _, cx| {
                    this.uninstall_plugin(plugin_id_uninstall.clone(), cx);
                }),
            ));
        }
        if has_update {
            let pid_upd = item.id.clone();
            actions = actions.child(action_btn(
                format!("plugin-update-{}", item.id),
                AppIcon::Download,
                "更新",
                false,
                pal,
                cx.listener(move |this, _, _, cx| {
                    this.install_plugin(pid_upd.clone(), cx);
                }),
            ));
        }
        if item.id == MIRROR_PLUGIN_ID {
            let launch_label = if online_count > 0 {
                "启动投屏"
            } else {
                "打开投屏窗口"
            };
            actions = actions.child(action_btn(
                format!("plugin-launch-{}", item.id),
                AppIcon::Cast,
                launch_label,
                true,
                pal,
                cx.listener(|this, _, _, cx| {
                    this.launch_mirror(None, None, cx);
                }),
            ));
        }
    } else {
        actions = actions
            .child(action_btn(
                format!("plugin-import-{}", item.id),
                AppIcon::FolderOpen,
                "导入 ZIP",
                false,
                pal,
                cx.listener(move |this, _, window, cx| {
                    this.pick_plugin_zip_async(plugin_id_import.clone(), window, cx);
                }),
            ))
            .child(action_btn(
                format!("plugin-install-{}", item.id),
                AppIcon::Download,
                "安装插件",
                true,
                pal,
                cx.listener(move |this, _, _, cx| {
                    this.install_plugin(plugin_id_install.clone(), cx);
                }),
            ));
    }

    card.child(
        h_flex()
            .w_full()
            .px(px(15.0))
            .py(px(10.0))
            .bg(pal.card_subtle)
            .border_t_1()
            .border_color(pal.divider)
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
                    .text_color(pal.text_muted)
                    .child(meta_text),
            )
            .child(actions),
    )
}

fn action_btn(
    id: impl Into<SharedString>,
    icon_name: AppIcon,
    label: &'static str,
    primary: bool,
    pal: Palette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    let mut el = div()
        .id(id.into())
        .h(px(30.0))
        .px(px(11.0))
        .rounded(px(8.0))
        .flex()
        .items_center()
        .gap(px(5.0))
        .cursor_pointer()
        .whitespace_nowrap()
        .text_size(px(11.5))
        .font_semibold()
        .on_click(on_click);

    if primary {
        el = el
            .bg(pal.accent)
            .text_color(pal.accent_fg)
            .hover(move |s| s.bg(pal.accent_hover));
    } else {
        el = el
            .bg(pal.card_bg)
            .border_1()
            .border_color(pal.border)
            .text_color(pal.text_primary)
            .hover(move |s| s.bg(pal.card_hover));
    }

    el.child(
        theme::icon(icon_name)
            .size(px(13.0))
            .text_color(if primary {
                pal.accent_fg
            } else {
                pal.text_secondary
            }),
    )
    .child(label)
}

fn subtle_link_btn(
    id: &'static str,
    icon_name: AppIcon,
    label: &'static str,
    pal: Palette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .h(px(26.0))
        .px(px(9.0))
        .rounded(px(7.0))
        .bg(pal.card_subtle)
        .border_1()
        .border_color(pal.border)
        .flex()
        .items_center()
        .gap(px(4.0))
        .cursor_pointer()
        .text_size(px(11.0))
        .text_color(pal.text_secondary)
        .hover(move |s| s.bg(pal.card_hover).text_color(pal.text_primary))
        .on_click(on_click)
        .child(theme::icon(icon_name).size(px(12.0)).text_color(pal.text_muted))
        .child(label)
}

fn arch_pill(title: &'static str, detail: &'static str, pal: Palette) -> impl IntoElement {
    v_flex()
        .flex_1()
        .min_w_0()
        .p(px(10.0))
        .rounded(px(9.0))
        .bg(pal.card_subtle)
        .border_1()
        .border_color(pal.divider)
        .gap(px(3.0))
        .child(
            div()
                .text_size(px(11.5))
                .font_semibold()
                .text_color(pal.text_primary)
                .child(title),
        )
        .child(
            div()
                .text_size(px(10.5))
                .text_color(pal.text_muted)
                .child(detail),
        )
}
