//! NekoDrop-inspired Fluent theme palette, user-selectable accent colors,
//! CJK system font resolution, and selectively bundled Lucide SVG icons.
use gpui_kit::{
    App, AssetSource, BoxShadow, Hsla, Result, SharedString, Window, WindowAppearance,
    assets::{Assets as BaseAssets, IconName as LucideIcon, icon_assets},
    component::{Colorize as _, Theme, ThemeMode},
    point, px, rgb, rgba,
};
use hyperdrop_core::config::{AccentColor, ThemePreference};
use std::{
    borrow::Cow,
    time::{SystemTime, UNIX_EPOCH},
};

pub const AMBIENT_GLOW_ASSET_PATH: &str = "assets/ambient_glow.svg";

/// Soft radial sky-glow backdrop modeled on oplus-connect-gui's DeviceDetailView.
/// Kept at 320x240 intrinsic size so GPUI rasterizes it smoothly on a dedicated texture.
const AMBIENT_GLOW_SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="320" height="240" viewBox="0 0 1200 900">
  <defs>
    <radialGradient id="sky-primary" cx="44%" cy="48%" r="65%">
      <stop offset="0%" stop-color="#6ba3ff" stop-opacity="0.34"/>
      <stop offset="60%" stop-color="#87bfff" stop-opacity="0.15"/>
      <stop offset="100%" stop-color="#9ed5ff" stop-opacity="0"/>
    </radialGradient>
    <radialGradient id="sky-secondary" cx="92%" cy="74%" r="58%">
      <stop offset="0%" stop-color="#a297ff" stop-opacity="0.26"/>
      <stop offset="100%" stop-color="#bcadff" stop-opacity="0"/>
    </radialGradient>
    <radialGradient id="sky-accent" cx="8%" cy="94%" r="60%">
      <stop offset="0%" stop-color="#5adbf8" stop-opacity="0.24"/>
      <stop offset="100%" stop-color="#8de9ff" stop-opacity="0"/>
    </radialGradient>
  </defs>
  <rect width="1200" height="900" fill="url(#sky-primary)"/>
  <rect width="1200" height="900" fill="url(#sky-secondary)"/>
  <rect width="1200" height="900" fill="url(#sky-accent)"/>
</svg>"##;

icon_assets!(
    ExtraIcons,
    [
        Activity,
        ArrowDownLeft,
        ArrowLeftRight,
        ArrowUpRight,
        BatteryCharging,
        BatteryFull,
        BatteryLow,
        BatteryMedium,
        Bell,
        BellRing,
        Blocks,
        Camera,
        Cast,
        Check,
        ChevronLeft,
        ChevronRight,
        CircleAlert,
        CircleCheck,
        Clipboard,
        ClipboardPaste,
        Clock,
        Copy,
        Download,
        ExternalLink,
        File,
        FileText,
        FileUp,
        Folder,
        FolderOpen,
        FolderUp,
        House,
        Image,
        ImageUp,
        Info,
        Keyboard,
        Laptop,
        LayoutGrid,
        List,
        LogOut,
        Menu,
        Minus,
        Monitor,
        MonitorPlay,
        Moon,
        PanelLeft,
        Plus,
        QrCode,
        Radar,
        RefreshCw,
        Send,
        Settings,
        ShieldCheck,
        SlidersHorizontal,
        Smartphone,
        Sparkles,
        Sun,
        Tablet,
        Trash,
        TriangleAlert,
        Upload,
        User,
        Volume2,
        VolumeX,
        Wifi,
        WindowClose,
        WindowMinimize,
        X,
        Zap,
    ]
);

/// Combined AssetSource serving gpui-component defaults, HyperDrop's Lucide icons,
/// and embedded ambient SVG backdrops.
#[derive(Clone, Copy, Debug, Default)]
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == AMBIENT_GLOW_ASSET_PATH {
            return Ok(Some(Cow::Borrowed(AMBIENT_GLOW_SVG)));
        }
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        BaseAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = BaseAssets.list(path)?;
        if path.is_empty() || path == "assets" {
            items.push(SharedString::from(AMBIENT_GLOW_ASSET_PATH));
        }
        for extra in ExtraIcons.list(path)? {
            if !items.contains(&extra) {
                items.push(extra);
            }
        }
        Ok(items)
    }
}

pub type AppIcon = LucideIcon;

pub fn icon(name: AppIcon) -> gpui_kit::component::Icon {
    gpui_kit::component::Icon::empty().path(name.path())
}

// ── Shared layout & typography design tokens (modeled on oplus-connect-gui) ──
pub const SIDEBAR_WIDTH_PX: f32 = 174.0;
pub const SIDEBAR_PADDING_X_PX: f32 = 10.0;
pub const SIDEBAR_ITEM_HEIGHT_PX: f32 = 36.0;
pub const PAGE_HEADER_HEIGHT_PX: f32 = 52.0;
pub const FONT_XS: f32 = 11.0;
pub const FONT_CAPTION: f32 = 12.0;
pub const FONT_BODY: f32 = 13.0;
pub const FONT_TITLE: f32 = 15.0;
pub const FONT_PAGE_TITLE: f32 = 19.0;
pub const RADIUS_CARD_SM: f32 = 10.0;
pub const RADIUS_CARD_LG: f32 = 14.0;

/// Native desktop surface & semantic token set combining HyperDrop's customizable accents/radius
/// with oplus-connect-gui's crisp white/slate sidebar, airy neutral canvas, and soft elevated cards.
#[derive(Clone, Copy)]
pub struct Palette {
    pub is_dark: bool,
    pub radius: f32,
    pub canvas_bg: Hsla,
    pub list_canvas: Hsla,
    pub list_control: Hsla,
    pub sidebar_bg: Hsla,
    pub card_bg: Hsla,
    pub elevated_bg: Hsla,
    pub card_hover: Hsla,
    pub card_subtle: Hsla,
    pub subtle_btn_bg: Hsla,
    pub subtle_btn_hover: Hsla,
    pub selection_overlay: Hsla,
    pub segmented_active_bg: Hsla,
    pub selection_bg: Hsla,
    pub drop_soft: Hsla,
    pub drop_border: Hsla,
    pub border: Hsla,
    pub divider: Hsla,
    pub radar_ring: Hsla,
    pub text_primary: Hsla,
    pub text_secondary: Hsla,
    pub text_muted: Hsla,
    pub accent: Hsla,
    pub accent_hover: Hsla,
    pub accent_soft: Hsla,
    pub accent_border: Hsla,
    pub accent_fg: Hsla,
    pub green: Hsla,
    pub green_soft: Hsla,
    pub green_border: Hsla,
    pub green_text: Hsla,
    pub amber: Hsla,
    pub amber_soft: Hsla,
    pub amber_border: Hsla,
    pub red: Hsla,
    pub red_soft: Hsla,
    pub red_border: Hsla,
    pub shadow_sm: Hsla,
    pub shadow_md: Hsla,
    pub shadow_lg: Hsla,
}

impl Palette {
    pub fn build(is_dark: bool, accent_kind: AccentColor, card_radius: u8) -> Self {
        let radius = card_radius.clamp(6, 20) as f32;
        let accent: Hsla = rgb(accent_kind.rgb_hex(is_dark)).into();
        let accent_hover = if is_dark {
            accent.lighten(0.08)
        } else {
            accent.darken(0.08)
        };
        let accent_soft = if is_dark {
            accent.opacity(0.18)
        } else {
            accent.opacity(0.11)
        };
        let accent_border = if is_dark {
            accent.opacity(0.45)
        } else {
            accent.opacity(0.35)
        };
        let accent_fg: Hsla = if is_dark && matches!(accent_kind, AccentColor::Graphite) {
            rgb(0x0F172A).into()
        } else {
            rgb(0xFFFFFF).into()
        };

        if is_dark {
            Self {
                is_dark: true,
                radius,
                canvas_bg: rgb(0x1B1B1E).into(),
                list_canvas: rgb(0x1B1B1E).into(),
                list_control: rgb(0x313136).into(),
                sidebar_bg: rgb(0x232327).into(),
                card_bg: rgb(0x28282B).into(),
                elevated_bg: rgb(0x2C2C30).into(),
                card_hover: rgb(0x323238).into(),
                card_subtle: rgb(0x222226).into(),
                subtle_btn_bg: rgba(0xFFFFFF12).into(),
                subtle_btn_hover: rgba(0xFFFFFF1E).into(),
                selection_overlay: rgba(0xFFFFFF1A).into(),
                segmented_active_bg: rgba(0xFFFFFF1E).into(),
                selection_bg: accent.opacity(0.14),
                drop_soft: Hsla::from(rgb(0xFF6900)).opacity(0.14),
                drop_border: Hsla::from(rgb(0xFF8A3D)).opacity(0.55),
                border: rgba(0xFFFFFF12).into(),
                divider: rgba(0xFFFFFF0D).into(),
                radar_ring: Hsla::from(rgb(0x94A3B8)).opacity(0.24),
                text_primary: rgb(0xF6F6F7).into(),
                text_secondary: rgb(0xA4A4AC).into(),
                text_muted: rgb(0x76767E).into(),
                accent,
                accent_hover,
                accent_soft,
                accent_border,
                accent_fg,
                green: rgb(0x33D17A).into(),
                green_soft: Hsla::from(rgb(0x22C55E)).opacity(0.18),
                green_border: Hsla::from(rgb(0x4ADE80)).opacity(0.32),
                green_text: rgb(0x6EE7B7).into(),
                amber: rgb(0xFFB340).into(),
                amber_soft: Hsla::from(rgb(0xF59E0B)).opacity(0.18),
                amber_border: Hsla::from(rgb(0xFCD34D)).opacity(0.32),
                red: rgb(0xF05252).into(),
                red_soft: rgba(0xE01B2428).into(),
                red_border: Hsla::from(rgb(0xFCA5A5)).opacity(0.36),
                shadow_sm: rgba(0x0000001A).into(),
                shadow_md: rgba(0x0000002E).into(),
                shadow_lg: rgba(0x00000042).into(),
            }
        } else {
            Self {
                is_dark: false,
                radius,
                canvas_bg: rgb(0xFAFAFA).into(),
                list_canvas: rgb(0xF4F5F7).into(),
                list_control: rgb(0xE9EAEE).into(),
                sidebar_bg: rgb(0xFFFFFF).into(),
                card_bg: rgb(0xFFFFFF).into(),
                elevated_bg: rgb(0xFFFFFF).into(),
                card_hover: rgb(0xF4F4F6).into(),
                card_subtle: rgb(0xF3F4F6).into(),
                subtle_btn_bg: rgba(0x00000008).into(),
                subtle_btn_hover: rgba(0x00000012).into(),
                selection_overlay: rgba(0x18181C14).into(),
                segmented_active_bg: rgb(0xFFFFFF).into(),
                selection_bg: accent.opacity(0.08),
                drop_soft: rgb(0xFFF7ED).into(),
                drop_border: rgb(0xFDBA74).into(),
                border: rgb(0xE5E5E8).into(),
                divider: rgb(0xECECEF).into(),
                radar_ring: Hsla::from(rgb(0x94A3B8)).opacity(0.32),
                text_primary: rgb(0x202022).into(),
                text_secondary: rgb(0x5E5E64).into(),
                text_muted: rgb(0x8A8A92).into(),
                accent,
                accent_hover,
                accent_soft,
                accent_border,
                accent_fg,
                green: rgb(0x1C7D4D).into(),
                green_soft: rgb(0xE7F6EE).into(),
                green_border: rgb(0xBCE4CE).into(),
                green_text: rgb(0x166534).into(),
                amber: rgb(0xD97706).into(),
                amber_soft: rgb(0xFEF3C7).into(),
                amber_border: rgb(0xFDE68A).into(),
                red: rgb(0xC82838).into(),
                red_soft: rgb(0xF6E4E7).into(),
                red_border: rgb(0xFECACA).into(),
                shadow_sm: rgba(0x00000012).into(),
                shadow_md: rgba(0x00000020).into(),
                shadow_lg: rgba(0x0000002E).into(),
            }
        }
    }

    pub fn card_shadows(self) -> Vec<BoxShadow> {
        vec![
            BoxShadow {
                color: self.shadow_sm,
                blur_radius: px(4.0),
                spread_radius: px(0.0),
                offset: point(px(0.0), px(1.0)),
                inset: false,
            },
            BoxShadow {
                color: self.shadow_md.opacity(if self.is_dark { 0.7 } else { 0.5 }),
                blur_radius: px(14.0),
                spread_radius: px(-2.0),
                offset: point(px(0.0), px(4.0)),
                inset: false,
            },
        ]
    }

    pub fn floating_shadows(self) -> Vec<BoxShadow> {
        vec![
            BoxShadow {
                color: self.shadow_sm,
                blur_radius: px(6.0),
                spread_radius: px(0.0),
                offset: point(px(0.0), px(2.0)),
                inset: false,
            },
            BoxShadow {
                color: self.shadow_lg,
                blur_radius: px(22.0),
                spread_radius: px(-2.0),
                offset: point(px(0.0), px(8.0)),
                inset: false,
            },
        ]
    }

    pub fn hub_bubble_shadows(self, selected: bool, connected: bool) -> Vec<BoxShadow> {
        let mut shadows = vec![
            BoxShadow {
                color: self.shadow_sm,
                blur_radius: px(6.0),
                spread_radius: px(0.0),
                offset: point(px(0.0), px(2.0)),
                inset: false,
            },
            BoxShadow {
                color: self.shadow_md,
                blur_radius: px(22.0),
                spread_radius: px(-2.0),
                offset: point(px(0.0), px(10.0)),
                inset: false,
            },
        ];
        if selected || connected {
            shadows.push(BoxShadow {
                color: (if selected { self.accent } else { self.green })
                    .opacity(if selected { 0.24 } else { 0.14 }),
                blur_radius: px(24.0),
                spread_radius: px(0.0),
                offset: point(px(0.0), px(0.0)),
                inset: false,
            });
        }
        shadows
    }
}

pub fn resolve_is_dark(pref: ThemePreference, appearance: Option<WindowAppearance>) -> bool {
    match pref {
        ThemePreference::Light => false,
        ThemePreference::Dark => true,
        ThemePreference::System => matches!(
            appearance,
            Some(WindowAppearance::Dark | WindowAppearance::VibrantDark)
        ),
    }
}

pub fn apply_theme(
    pref: ThemePreference,
    accent: AccentColor,
    card_radius: u8,
    window: Option<&mut Window>,
    cx: &mut App,
) {
    let appearance = window.as_ref().map(|w| w.appearance());
    let is_dark = resolve_is_dark(pref, appearance);
    let mode = if is_dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    Theme::change(mode, window, cx);

    let pal = Palette::build(is_dark, accent, card_radius);
    let font = preferred_ui_font();
    Theme::update(cx, |theme| {
        theme.font_family = font.into();
        theme.radius = px((pal.radius - 2.0).max(6.0));
        theme.radius_lg = px(pal.radius);
        theme.colors.primary = pal.accent;
        theme.colors.primary_hover = pal.accent_hover;
        theme.colors.primary_active = pal.accent_hover;
        theme.colors.primary_foreground = pal.accent_fg;
        theme.colors.button_primary = pal.accent;
        theme.colors.button_primary_hover = pal.accent_hover;
        theme.colors.button_primary_active = pal.accent_hover;
        theme.colors.button_primary_foreground = pal.accent_fg;
        theme.colors.ring = pal.accent;
        theme.colors.background = pal.canvas_bg;
        theme.colors.border = pal.border;
        theme.colors.muted = pal.card_subtle;
        theme.colors.muted_foreground = pal.text_muted;
        theme.colors.secondary = pal.card_subtle;
        theme.colors.secondary_hover = pal.card_hover;
    });
}

/// Prefer MiSans if installed, falling back gracefully to native Windows CJK UI fonts.
pub fn preferred_ui_font() -> &'static str {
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

pub fn device_icon(device_type: u32) -> AppIcon {
    match device_type {
        1 => AppIcon::Smartphone,
        2 => AppIcon::Tablet,
        _ => AppIcon::Laptop,
    }
}

pub fn device_kind_label(device_type: u32) -> &'static str {
    match device_type {
        1 => "手机",
        2 => "平板",
        _ => "设备",
    }
}

pub fn format_relative_time(timestamp_secs: u64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(timestamp_secs);
    let diff = now.saturating_sub(timestamp_secs);
    if diff < 60 {
        "刚刚".into()
    } else if diff < 3600 {
        format!("{} 分钟前", diff / 60)
    } else if diff < 86400 {
        format!("{} 小时前", diff / 3600)
    } else {
        format!("{} 天前", diff / 86400)
    }
}

pub fn build_demo_qr_png() -> Option<Vec<u8>> {
    use qrcode::QrCode;
    let code = QrCode::new(b"https://hyperdrop.example.invalid/demo-login").ok()?;
    let img = code
        .render::<image::Luma<u8>>()
        .min_dimensions(240, 240)
        .quiet_zone(true)
        .build();
    let mut buf = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageLuma8(img)
        .write_to(&mut buf, image::ImageFormat::Png)
        .ok()?;
    Some(buf.into_inner())
}
