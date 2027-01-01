//! Multi-device drag-and-drop recipient picker and paginated clipboard image review modal
//! (modeled on oplus-connect-gui's `app/recipient.rs` and `views/confirm_modal.rs`).
//!
//! Features:
//! - Dragging files onto a specific device card sends directly; dragging elsewhere when multiple
//!   devices are available opens this picker so the user picks the target device (or stages files).
//! - Reviewing clipboard images stages bitmaps or image paths, displays a paginated preview grid
//!   (up to 4 images per page), lets the user flip pages and choose a target device, or press `Esc`
//!   to cancel cleanly and remove temporary staged files.

use super::{
    HyperDropApp,
    theme::{self, AppIcon, Palette},
};
use crate::daemon::format_bytes;
use gpui_kit::{
    Context, FocusHandle, Hsla, Image, ImageFormat, InteractiveElement as _, IntoElement,
    KeyDownEvent, MouseButton, ObjectFit, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Window, div, img,
    prelude::FluentBuilder as _, px, rgb,
    component::{StyledExt as _, h_flex, v_flex},
};
use hyperdrop_core::discovery::DeviceEndpoint;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const PREVIEWS_PER_PAGE: usize = 4;

#[derive(Clone)]
pub struct StagedPreviewImage {
    pub path: PathBuf,
    pub label: String,
    pub size_bytes: u64,
    pub dimensions: Option<(u32, u32)>,
    pub preview: Arc<Image>,
}

pub enum RecipientModalKind {
    Files {
        paths: Vec<PathBuf>,
    },
    ClipboardImages {
        images: Vec<StagedPreviewImage>,
        page: usize,
        temp_dir: Option<PathBuf>,
    },
}

pub struct RecipientModalState {
    pub focus_handle: FocusHandle,
    pub targets: Vec<DeviceEndpoint>,
    pub selected_idx: usize,
    pub kind: RecipientModalKind,
}

impl RecipientModalState {
    pub fn total_pages(&self) -> usize {
        match &self.kind {
            RecipientModalKind::Files { .. } => 1,
            RecipientModalKind::ClipboardImages { images, .. } => {
                page_count(images.len(), PREVIEWS_PER_PAGE)
            }
        }
    }

    pub fn current_page(&self) -> usize {
        match &self.kind {
            RecipientModalKind::Files { .. } => 0,
            RecipientModalKind::ClipboardImages { page, .. } => *page,
        }
    }

    pub fn step_page(&mut self, delta: isize) -> bool {
        let total = self.total_pages();
        if total <= 1 {
            return false;
        }
        if let RecipientModalKind::ClipboardImages { page, .. } = &mut self.kind {
            let next = ((*page as isize) + delta).clamp(0, (total - 1) as isize) as usize;
            if next != *page {
                *page = next;
                return true;
            }
        }
        false
    }

    pub fn step_target(&mut self, delta: isize) -> bool {
        if self.targets.is_empty() {
            return false;
        }
        let len = self.targets.len() as isize;
        let next = ((self.selected_idx as isize) + delta).rem_euclid(len) as usize;
        if next != self.selected_idx {
            self.selected_idx = next;
            return true;
        }
        false
    }

    pub fn paths(&self) -> Vec<PathBuf> {
        match &self.kind {
            RecipientModalKind::Files { paths } => paths.clone(),
            RecipientModalKind::ClipboardImages { images, .. } => {
                images.iter().map(|i| i.path.clone()).collect()
            }
        }
    }

    pub fn cleanup_temp_dir(&mut self) {
        if let RecipientModalKind::ClipboardImages { temp_dir, .. } = &mut self.kind
            && let Some(dir) = temp_dir.take()
        {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

pub fn page_count(total_items: usize, per_page: usize) -> usize {
    total_items.max(1).div_ceil(per_page.max(1))
}

pub fn page_slice_range(total_items: usize, page: usize, per_page: usize) -> std::ops::Range<usize> {
    let per = per_page.max(1);
    let pages = page_count(total_items, per);
    let clamped = page.min(pages.saturating_sub(1));
    let start = (clamped * per).min(total_items);
    let end = (start + per).min(total_items);
    start..end
}

pub fn sort_targets_connected_first(
    devices: &[DeviceEndpoint],
    connected_peers: &[(std::net::Ipv4Addr, u16)],
) -> Vec<DeviceEndpoint> {
    let mut out = devices.to_vec();
    out.sort_by_key(|d| {
        let is_conn = connected_peers.contains(&(d.ip, d.port));
        (!is_conn, d.name.to_lowercase())
    });
    out
}

pub fn is_supported_image_path(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp"
    )
}

fn gpui_image_format(path: &Path) -> ImageFormat {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("png") => ImageFormat::Png,
        Some("webp") => ImageFormat::Webp,
        Some("gif") => ImageFormat::Gif,
        Some("bmp") => ImageFormat::Bmp,
        _ => ImageFormat::Jpeg,
    }
}

/// Remove stale clipboard staging temp folders older than 2 hours so cancelled or old sends
/// never accumulate disk space.
pub fn cleanup_stale_clip_dirs() {
    let root = std::env::temp_dir();
    let Ok(entries) = std::fs::read_dir(&root) else {
        return;
    };
    let cutoff = SystemTime::now()
        .checked_sub(Duration::from_secs(2 * 3600))
        .unwrap_or(UNIX_EPOCH);
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("hyperdrop-clip-") {
            continue;
        }
        if let Ok(meta) = entry.metadata()
            && meta.is_dir()
            && meta.modified().is_ok_and(|t| t < cutoff)
        {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// Stage clipboard images from either an OS bitmap (`arboard`) or existing image file paths
/// copied to the clipboard, producing PNG-backed `StagedPreviewImage` entries ready for preview.
pub fn stage_clipboard_images(
    clipboard_text: Option<&str>,
) -> Option<(Vec<StagedPreviewImage>, Option<PathBuf>)> {
    cleanup_stale_clip_dirs();

    // 1. Check copied local image file paths (supports multi-image batches -> paginated review).
    if let Some(text) = clipboard_text {
        let mut staged = Vec::new();
        for line in text.lines() {
            let trimmed = line
                .trim()
                .trim_matches('"')
                .strip_prefix("file://")
                .unwrap_or_else(|| line.trim().trim_matches('"'));
            let p = PathBuf::from(trimmed);
            if p.is_file() && is_supported_image_path(&p)
                && let Ok(bytes) = std::fs::read(&p)
            {
                let size_bytes = bytes.len() as u64;
                let dimensions = image::load_from_memory(&bytes)
                    .ok()
                    .map(|img| (img.width(), img.height()));
                let label = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "图片".into());
                let preview = Arc::new(Image::from_bytes(gpui_image_format(&p), bytes));
                staged.push(StagedPreviewImage {
                    path: p,
                    label,
                    size_bytes,
                    dimensions,
                    preview,
                });
            }
        }
        if !staged.is_empty() {
            return Some((staged, None));
        }
    }

    // 2. Fallback to OS bitmap image via arboard (screenshots / browser "Copy Image").
    let mut cb = arboard::Clipboard::new().ok()?;
    let img_data = cb.get_image().ok()?;
    let w = img_data.width as u32;
    let h = img_data.height as u32;
    if w == 0 || h == 0 {
        return None;
    }
    let rgba = image::RgbaImage::from_raw(w, h, img_data.bytes.into_owned())?;
    let mut png_bytes = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut png_bytes);
    image::DynamicImage::ImageRgba8(rgba)
        .write_to(&mut cursor, image::ImageFormat::Png)
        .ok()?;

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let temp_dir = std::env::temp_dir().join(format!("hyperdrop-clip-{stamp}"));
    std::fs::create_dir_all(&temp_dir).ok()?;
    let file_name = format!("剪贴板图片_{stamp}.png");
    let file_path = temp_dir.join(&file_name);
    std::fs::write(&file_path, &png_bytes).ok()?;
    let size_bytes = png_bytes.len() as u64;
    let preview = Arc::new(Image::from_bytes(ImageFormat::Png, png_bytes));

    Some((
        vec![StagedPreviewImage {
            path: file_path,
            label: file_name,
            size_bytes,
            dimensions: Some((w, h)),
            preview,
        }],
        Some(temp_dir),
    ))
}

/// Build 5 synthetic preview cards for offline preview mode so multi-page review can be verified.
pub fn build_demo_preview_images() -> Vec<StagedPreviewImage> {
    let colors: [(u8, u8, u8, &str); 5] = [
        (37, 99, 235, "屏幕截图_01.png"),
        (15, 118, 110, "会议白板_02.png"),
        (217, 119, 6, "设计稿对比_03.png"),
        (124, 58, 237, "架构草图_04.png"),
        (225, 29, 72, "配色样例_05.png"),
    ];
    let mut out = Vec::with_capacity(colors.len());
    for (r, g, b, name) in colors {
        let mut rgba = image::RgbaImage::new(160, 100);
        for (x, y, px_val) in rgba.enumerate_pixels_mut() {
            let shade = ((x + y) % 32) as u8;
            *px_val = image::Rgba([
                r.saturating_add(shade / 2),
                g.saturating_add(shade / 2),
                b.saturating_add(shade / 2),
                255,
            ]);
        }
        let mut bytes = Vec::new();
        let mut cur = std::io::Cursor::new(&mut bytes);
        if image::DynamicImage::ImageRgba8(rgba)
            .write_to(&mut cur, image::ImageFormat::Png)
            .is_ok()
        {
            let size_bytes = bytes.len() as u64;
            out.push(StagedPreviewImage {
                path: PathBuf::from(name),
                label: name.into(),
                size_bytes,
                dimensions: Some((1600, 1000)),
                preview: Arc::new(Image::from_bytes(ImageFormat::Png, bytes)),
            });
        }
    }
    out
}

pub fn handle_modal_key_down(
    app: &mut HyperDropApp,
    ev: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<HyperDropApp>,
) {
    if app.recipient_modal.is_none() {
        return;
    }
    match ev.keystroke.key.as_str() {
        "escape" => {
            app.cancel_recipient_modal(cx);
            window.prevent_default();
            cx.stop_propagation();
        }
        "up" => {
            if let Some(ref mut modal) = app.recipient_modal
                && modal.step_target(-1)
            {
                cx.notify();
            }
            window.prevent_default();
            cx.stop_propagation();
        }
        "down" => {
            if let Some(ref mut modal) = app.recipient_modal
                && modal.step_target(1)
            {
                cx.notify();
            }
            window.prevent_default();
            cx.stop_propagation();
        }
        "left" => {
            if let Some(ref mut modal) = app.recipient_modal
                && modal.step_page(-1)
            {
                cx.notify();
            }
            window.prevent_default();
            cx.stop_propagation();
        }
        "right" => {
            if let Some(ref mut modal) = app.recipient_modal
                && modal.step_page(1)
            {
                cx.notify();
            }
            window.prevent_default();
            cx.stop_propagation();
        }
        "enter" => {
            let idx = app.recipient_modal.as_ref().map(|m| m.selected_idx);
            if let Some(idx) = idx {
                app.confirm_recipient_modal(idx, cx);
            }
            window.prevent_default();
            cx.stop_propagation();
        }
        _ => {}
    }
}

pub fn render_recipient_modal(
    app: &HyperDropApp,
    pal: Palette,
    cx: &mut Context<HyperDropApp>,
) -> Option<impl IntoElement> {
    let modal = app.recipient_modal.as_ref()?;
    let scrim: Hsla = Hsla::from(rgb(0x000000)).opacity(if pal.is_dark { 0.56 } else { 0.36 });

    let (title, subtitle, is_files_modal) = match &modal.kind {
        RecipientModalKind::Files { paths } => {
            let total_size: u64 = paths
                .iter()
                .filter_map(|p| std::fs::metadata(p).ok().map(|m| m.len()))
                .sum();
            let sub = if total_size > 0 {
                format!("已选择 {} 项（{}），请选择接收设备", paths.len(), format_bytes(total_size))
            } else {
                format!("已选择 {} 项，请选择接收设备", paths.len())
            };
            ("选择目标设备".to_string(), sub, true)
        }
        RecipientModalKind::ClipboardImages { images, .. } => {
            let pages = modal.total_pages();
            let cur = modal.current_page() + 1;
            let sub = if pages > 1 {
                format!("共 {} 张图片 · 第 {cur}/{pages} 页（←/→ 翻页，Esc 取消）", images.len())
            } else {
                format!("共 {} 张剪贴板图片 · 确认后发送到选定设备（Esc 取消）", images.len())
            };
            ("发送剪贴板图片".to_string(), sub, false)
        }
    };

    let mut card = v_flex()
        .id("recipient-modal-card")
        .w(px(430.0))
        .max_w(px(460.0))
        .rounded(px((pal.radius + 3.0).min(18.0)))
        .bg(pal.card_bg)
        .border_1()
        .border_color(pal.border)
        .shadow_lg()
        .p(px(18.0))
        .gap(px(12.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        // Header
        .child(
            h_flex()
                .w_full()
                .items_start()
                .justify_between()
                .gap(px(10.0))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap(px(3.0))
                        .child(
                            div()
                                .text_size(px(theme::FONT_TITLE))
                                .font_semibold()
                                .text_color(pal.text_primary)
                                .child(title),
                        )
                        .child(
                            div()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(pal.text_secondary)
                                .child(subtitle),
                        ),
                )
                .child(
                    div()
                        .id("recipient-modal-close")
                        .h(px(28.0))
                        .w(px(28.0))
                        .rounded_full()
                        .bg(pal.subtle_btn_bg)
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(move |s| s.bg(pal.subtle_btn_hover))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.cancel_recipient_modal(cx);
                        }))
                        .child(
                            theme::icon(AppIcon::X)
                                .size(px(14.0))
                                .text_color(pal.text_secondary),
                        ),
                ),
        );

    // Content preview section
    match &modal.kind {
        RecipientModalKind::Files { paths } => {
            let mut preview_list = v_flex()
                .w_full()
                .p(px(10.0))
                .gap(px(4.0))
                .rounded(px(theme::RADIUS_CARD_SM))
                .bg(pal.card_subtle)
                .border_1()
                .border_color(pal.divider);
            for p in paths.iter().take(4) {
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| p.display().to_string());
                let icon_kind = if p.is_dir() {
                    AppIcon::Folder
                } else {
                    AppIcon::File
                };
                preview_list = preview_list.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .gap(px(6.0))
                        .child(
                            theme::icon(icon_kind)
                                .flex_shrink_0()
                                .size(px(13.0))
                                .text_color(pal.accent),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(px(theme::FONT_CAPTION))
                                .text_color(pal.text_primary)
                                .child(name),
                        ),
                );
            }
            if paths.len() > 4 {
                preview_list = preview_list.child(
                    div()
                        .text_size(px(theme::FONT_XS))
                        .text_color(pal.text_muted)
                        .child(format!("以及其余 {} 项…", paths.len() - 4)),
                );
            }
            card = card.child(preview_list);
        }
        RecipientModalKind::ClipboardImages { images, page, .. } => {
            let range = page_slice_range(images.len(), *page, PREVIEWS_PER_PAGE);
            let slice = &images[range];
            let pages = modal.total_pages();

            let mut preview_box = v_flex()
                .w_full()
                .gap(px(8.0));

            if slice.len() == 1 {
                let item = &slice[0];
                let meta = match item.dimensions {
                    Some((w, h)) => format!("{w}×{h} · {}", format_bytes(item.size_bytes)),
                    None => format_bytes(item.size_bytes),
                };
                preview_box = preview_box.child(
                    v_flex()
                        .w_full()
                        .p(px(10.0))
                        .gap(px(6.0))
                        .rounded(px(theme::RADIUS_CARD_SM))
                        .bg(pal.card_subtle)
                        .border_1()
                        .border_color(pal.divider)
                        .items_center()
                        .child(
                            img(item.preview.clone())
                                .w_full()
                                .h(px(180.0))
                                .rounded(px(8.0))
                                .object_fit(ObjectFit::Contain),
                        )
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
                                        .text_size(px(theme::FONT_XS))
                                        .font_semibold()
                                        .text_color(pal.text_primary)
                                        .child(item.label.clone()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(theme::FONT_XS))
                                        .text_color(pal.text_muted)
                                        .child(meta),
                                ),
                        ),
                );
            } else {
                // 2x2 grid for multi-image batches (matches oplus-connect 4-per-page preview).
                let mut rows = v_flex().w_full().gap(px(8.0));
                for pair in slice.chunks(2) {
                    let mut row = h_flex().w_full().gap(px(8.0));
                    for item in pair {
                        let meta = match item.dimensions {
                            Some((w, h)) => format!("{w}×{h}"),
                            None => format_bytes(item.size_bytes),
                        };
                        row = row.child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .p(px(7.0))
                                .gap(px(5.0))
                                .rounded(px(theme::RADIUS_CARD_SM))
                                .bg(pal.card_subtle)
                                .border_1()
                                .border_color(pal.divider)
                                .child(
                                    img(item.preview.clone())
                                        .w_full()
                                        .h(px(86.0))
                                        .rounded(px(6.0))
                                        .object_fit(ObjectFit::Contain),
                                )
                                .child(
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(4.0))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .overflow_hidden()
                                                .whitespace_nowrap()
                                                .text_ellipsis()
                                                .text_size(px(10.5))
                                                .text_color(pal.text_primary)
                                                .child(item.label.clone()),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(px(10.0))
                                                .text_color(pal.text_muted)
                                                .child(meta),
                                        ),
                                ),
                        );
                    }
                    if pair.len() == 1 {
                        row = row.child(div().flex_1());
                    }
                    rows = rows.child(row);
                }
                preview_box = preview_box.child(rows);
            }

            if pages > 1 {
                let cur = *page;
                let has_prev = cur > 0;
                let has_next = cur + 1 < pages;
                preview_box = preview_box.child(
                    h_flex()
                        .w_full()
                        .items_center()
                        .justify_between()
                        .child(
                            h_flex()
                                .id("clip-prev-page")
                                .h(px(26.0))
                                .px(px(10.0))
                                .rounded_full()
                                .bg(pal.subtle_btn_bg)
                                .items_center()
                                .gap(px(4.0))
                                .when(has_prev, |el| {
                                    el.cursor_pointer()
                                        .hover(move |s| s.bg(pal.subtle_btn_hover))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(ref mut m) = this.recipient_modal
                                                && m.step_page(-1)
                                            {
                                                cx.notify();
                                            }
                                        }))
                                })
                                .when(!has_prev, |el| el.opacity(0.45))
                                .text_size(px(11.5))
                                .font_semibold()
                                .text_color(pal.text_primary)
                                .child(
                                    theme::icon(AppIcon::ChevronLeft)
                                        .size(px(12.0))
                                        .text_color(pal.text_secondary),
                                )
                                .child("上一页"),
                        )
                        .child(
                            div()
                                .text_size(px(theme::FONT_XS))
                                .text_color(pal.text_muted)
                                .child(format!("{} / {}", cur + 1, pages)),
                        )
                        .child(
                            h_flex()
                                .id("clip-next-page")
                                .h(px(26.0))
                                .px(px(10.0))
                                .rounded_full()
                                .bg(pal.subtle_btn_bg)
                                .items_center()
                                .gap(px(4.0))
                                .when(has_next, |el| {
                                    el.cursor_pointer()
                                        .hover(move |s| s.bg(pal.subtle_btn_hover))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(ref mut m) = this.recipient_modal
                                                && m.step_page(1)
                                            {
                                                cx.notify();
                                            }
                                        }))
                                })
                                .when(!has_next, |el| el.opacity(0.45))
                                .text_size(px(11.5))
                                .font_semibold()
                                .text_color(pal.text_primary)
                                .child("下一页")
                                .child(
                                    theme::icon(AppIcon::ChevronRight)
                                        .size(px(12.0))
                                        .text_color(pal.text_secondary),
                                ),
                        ),
                );
            }

            card = card.child(preview_box);
        }
    }

    // Target device picker list
    let mut target_list = v_flex().w_full().gap(px(6.0));
    if modal.targets.is_empty() {
        target_list = target_list.child(
            div()
                .w_full()
                .p(px(12.0))
                .rounded(px(theme::RADIUS_CARD_SM))
                .bg(pal.card_subtle)
                .text_size(px(theme::FONT_CAPTION))
                .text_color(pal.text_muted)
                .child("当前未发现可用设备，可先放入暂存区待设备上线后发送"),
        );
    } else {
        for (idx, dev) in modal.targets.iter().enumerate() {
            let connected = app.connected_peers.contains(&(dev.ip, dev.port));
            let selected = modal.selected_idx == idx;
            let bat = app
                .phone_statuses
                .get(&(dev.ip, dev.port))
                .and_then(|s| s.battery);
            target_list = target_list.child(
                h_flex()
                    .id(SharedString::from(format!("recipient-target-{idx}")))
                    .w_full()
                    .px(px(11.0))
                    .py(px(9.0))
                    .rounded(px(theme::RADIUS_CARD_SM))
                    .bg(if selected {
                        pal.selection_bg
                    } else {
                        pal.card_subtle
                    })
                    .border_1()
                    .border_color(if selected {
                        pal.accent_border
                    } else {
                        pal.divider
                    })
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .cursor_pointer()
                    .hover(move |s| s.bg(pal.selection_bg))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.confirm_recipient_modal(idx, cx);
                    }))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(9.0))
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .h(px(32.0))
                                    .w(px(32.0))
                                    .rounded(px(8.0))
                                    .bg(if connected {
                                        pal.accent_soft
                                    } else {
                                        pal.card_bg
                                    })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        theme::icon(theme::device_icon(dev.device_type))
                                            .size(px(16.0))
                                            .text_color(if connected {
                                                pal.accent
                                            } else {
                                                pal.text_secondary
                                            }),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(1.5))
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap(px(6.0))
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .overflow_hidden()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .text_size(px(theme::FONT_BODY))
                                                    .font_semibold()
                                                    .text_color(pal.text_primary)
                                                    .child(dev.name.clone()),
                                            )
                                            .when_some(bat.filter(|_| connected), |el, b| {
                                                el.child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .text_size(px(10.5))
                                                        .text_color(pal.text_muted)
                                                        .child(format!("{}%", b.percent)),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(theme::FONT_XS))
                                            .text_color(if connected {
                                                pal.green_text
                                            } else {
                                                pal.text_muted
                                            })
                                            .child(if connected {
                                                format!("Wi-Fi · 已连接 · {}", dev.ip)
                                            } else {
                                                format!("附近发现 · {}", dev.ip)
                                            }),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded_full()
                            .bg(if selected {
                                pal.accent
                            } else {
                                pal.subtle_btn_bg
                            })
                            .text_size(px(11.0))
                            .font_semibold()
                            .text_color(if selected {
                                pal.accent_fg
                            } else {
                                pal.text_primary
                            })
                            .child("发送"),
                    ),
            );
        }
    }
    card = card.child(target_list);

    // Footer actions
    let selected_idx = modal.selected_idx;
    let has_target = !modal.targets.is_empty();
    let footer = h_flex()
        .w_full()
        .pt(px(2.0))
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .child(
            div()
                .text_size(px(10.5))
                .text_color(pal.text_muted)
                .child("↑/↓ 选设备 · Enter 发送 · Esc 取消"),
        )
        .child(
            h_flex()
                .items_center()
                .gap(px(6.0))
                .when(is_files_modal, |el| {
                    el.child(
                        div()
                            .id("recipient-modal-stage")
                            .h(px(28.0))
                            .px(px(10.0))
                            .rounded_full()
                            .bg(pal.subtle_btn_bg)
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .font_semibold()
                            .text_color(pal.text_primary)
                            .hover(move |s| s.bg(pal.subtle_btn_hover))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.stage_recipient_modal_files(cx);
                            }))
                            .child("放入暂存区"),
                    )
                })
                .child(
                    div()
                        .id("recipient-modal-cancel")
                        .h(px(28.0))
                        .px(px(10.0))
                        .rounded_full()
                        .bg(pal.subtle_btn_bg)
                        .flex()
                        .items_center()
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .font_semibold()
                        .text_color(pal.text_secondary)
                        .hover(move |s| s.bg(pal.subtle_btn_hover))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.cancel_recipient_modal(cx);
                        }))
                        .child("取消"),
                )
                .when(has_target, |el| {
                    el.child(
                        div()
                            .id("recipient-modal-confirm")
                            .h(px(28.0))
                            .px(px(12.0))
                            .rounded_full()
                            .bg(pal.accent)
                            .flex()
                            .items_center()
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .font_semibold()
                            .text_color(pal.accent_fg)
                            .hover(move |s| s.bg(pal.accent_hover))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.confirm_recipient_modal(selected_idx, cx);
                            }))
                            .child("确认发送"),
                    )
                }),
        );

    card = card.child(footer);

    Some(
        div()
            .id("recipient-modal-scrim")
            .absolute()
            .inset_0()
            .bg(scrim)
            .flex()
            .items_center()
            .justify_center()
            .p(px(16.0))
            .track_focus(&modal.focus_handle)
            .on_key_down(cx.listener(handle_modal_key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.cancel_recipient_modal(cx);
                }),
            )
            .child(card),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn dev(ip: u8, name: &str) -> DeviceEndpoint {
        DeviceEndpoint {
            local_ip: Ipv4Addr::new(192, 168, 1, 10),
            ip: Ipv4Addr::new(192, 168, 1, ip),
            port: 51888,
            name: name.into(),
            device_type: 1,
            instance: name.into(),
        }
    }

    #[test]
    fn pagination_ranges_cover_multi_page_image_batches() {
        assert_eq!(page_count(0, 4), 1);
        assert_eq!(page_count(4, 4), 1);
        assert_eq!(page_count(5, 4), 2);
        assert_eq!(page_count(9, 4), 3);

        assert_eq!(page_slice_range(5, 0, 4), 0..4);
        assert_eq!(page_slice_range(5, 1, 4), 4..5);
        assert_eq!(page_slice_range(5, 99, 4), 4..5);
    }

    #[test]
    fn sort_targets_puts_connected_devices_first() {
        let d1 = dev(24, "Xiaomi Pad");
        let d2 = dev(25, "Xiaomi 17 Pro");
        let d3 = dev(26, "Redmi Note");
        let sorted = sort_targets_connected_first(&[d1, d2, d3], &[(Ipv4Addr::new(192, 168, 1, 25), 51888)]);
        assert_eq!(sorted[0].name, "Xiaomi 17 Pro");
        assert_eq!(sorted[1].name, "Redmi Note");
        assert_eq!(sorted[2].name, "Xiaomi Pad");
    }

    #[test]
    fn supported_image_extensions_filter_correctly() {
        assert!(is_supported_image_path(Path::new("shot.PNG")));
        assert!(is_supported_image_path(Path::new("/tmp/a.webp")));
        assert!(!is_supported_image_path(Path::new("doc.pdf")));
        assert!(!is_supported_image_path(Path::new("no_ext")));
    }
}
