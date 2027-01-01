//! NekoDrop-inspired Fluent theme palette, user-selectable accent colors,
//! CJK system font resolution, and selectively bundled Lucide SVG icons.
use gpui_kit::{
    App, AssetSource, Hsla, Result, SharedString, Window, WindowAppearance,
    assets::{Assets as BaseAssets, IconName as LucideIcon, icon_assets},
    component::{Colorize as _, Theme, ThemeMode},
    px, rgb,
};
use hyperdrop_core::config::{AccentColor, ThemePreference};
use std::{
    borrow::Cow,
    time::{SystemTime, UNIX_EPOCH},
};

icon_assets!(
    ExtraIcons,
    [
        Activity,
        ArrowDownLeft,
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
        Folder,
        FolderOpen,
        House,
        Image,
        Info,
        Laptop,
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
        Sun,
        Tablet,
        Trash,
        TriangleAlert,
        Upload,
        User,
        Wifi,
        WindowClose,
        WindowMinimize,
        X,
        Zap,
    ]
);

/// Combined AssetSource serving gpui-component defaults plus HyperDrop's Lucide icons.
#[derive(Clone, Copy, Debug, Default)]
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        BaseAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = BaseAssets.list(path)?;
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

// ── Shared layout & typography design tokens (inspired by oplus-connect-gui) ──
pub const SIDEBAR_WIDTH_EXPANDED_PX: f32 = 178.0;
pub const SIDEBAR_WIDTH_COMPACT_PX: f32 = 56.0;
pub const SIDEBAR_ITEM_HEIGHT_PX: f32 = 36.0;
pub const FONT_XS: f32 = 11.0;
pub const FONT_CAPTION: f32 = 12.0;
pub const FONT_BODY: f32 = 13.0;
#[allow(dead_code)]
pub const FONT_TITLE: f32 = 15.0;
#[allow(dead_code)]
pub const RADIUS_CONTROL: f32 = 7.0;
pub const RADIUS_CARD_SM: f32 = 10.0;

/// Native desktop surface & semantic token set combining HyperDrop's customizable accents/radius
/// with oplus-connect-gui's crisp neutral canvas + floating card depth.
#[derive(Clone, Copy)]
pub struct Palette {
    pub is_dark: bool,
    pub radius: f32,
    pub canvas_bg: Hsla,
    pub sidebar_bg: Hsla,
    pub card_bg: Hsla,
    pub card_hover: Hsla,
    pub card_subtle: Hsla,
    pub subtle_btn_bg: Hsla,
    pub subtle_btn_hover: Hsla,
    pub selection_bg: Hsla,
    #[allow(dead_code)]
    pub drop_tint: Hsla,
    #[allow(dead_code)]
    pub drop_soft: Hsla,
    #[allow(dead_code)]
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
                canvas_bg: rgb(0x131417).into(),
                sidebar_bg: rgb(0x1A1B1F).into(),
                card_bg: rgb(0x1F2127).into(),
                card_hover: rgb(0x272A32).into(),
                card_subtle: rgb(0x191B20).into(),
                subtle_btn_bg: Hsla::from(rgb(0xFFFFFF)).opacity(0.07),
                subtle_btn_hover: Hsla::from(rgb(0xFFFFFF)).opacity(0.12),
                selection_bg: accent.opacity(0.13),
                drop_tint: rgb(0xFF8A3D).into(),
                drop_soft: Hsla::from(rgb(0xFF6900)).opacity(0.16),
                drop_border: Hsla::from(rgb(0xFF8A3D)).opacity(0.55),
                border: Hsla::from(rgb(0xFFFFFF)).opacity(0.09),
                divider: Hsla::from(rgb(0xFFFFFF)).opacity(0.07),
                radar_ring: Hsla::from(rgb(0x94A3B8)).opacity(0.24),
                text_primary: rgb(0xF6F6F7).into(),
                text_secondary: rgb(0xA6A7B0).into(),
                text_muted: rgb(0x767782).into(),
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
                red: rgb(0xF87171).into(),
                red_soft: Hsla::from(rgb(0xEF4444)).opacity(0.18),
                red_border: Hsla::from(rgb(0xFCA5A5)).opacity(0.36),
            }
        } else {
            Self {
                is_dark: false,
                radius,
                canvas_bg: rgb(0xF4F5F7).into(),
                sidebar_bg: rgb(0xFFFFFF).into(),
                card_bg: rgb(0xFFFFFF).into(),
                card_hover: rgb(0xF5F6F8).into(),
                card_subtle: rgb(0xF2F3F5).into(),
                subtle_btn_bg: Hsla::from(rgb(0x000000)).opacity(0.045),
                subtle_btn_hover: Hsla::from(rgb(0x000000)).opacity(0.08),
                selection_bg: accent.opacity(0.075),
                drop_tint: rgb(0xEA580C).into(),
                drop_soft: rgb(0xFFF7ED).into(),
                drop_border: rgb(0xFDBA74).into(),
                border: rgb(0xE5E7EB).into(),
                divider: rgb(0xECEEF2).into(),
                radar_ring: Hsla::from(rgb(0x94A3B8)).opacity(0.32),
                text_primary: rgb(0x1D1E20).into(),
                text_secondary: rgb(0x5E5E66).into(),
                text_muted: rgb(0x8A8A94).into(),
                accent,
                accent_hover,
                accent_soft,
                accent_border,
                accent_fg,
                green: rgb(0x1C8B54).into(),
                green_soft: rgb(0xE7F6EE).into(),
                green_border: rgb(0xBCE4CE).into(),
                green_text: rgb(0x166534).into(),
                amber: rgb(0xD97706).into(),
                amber_soft: rgb(0xFEF3C7).into(),
                amber_border: rgb(0xFDE68A).into(),
                red: rgb(0xDC2626).into(),
                red_soft: rgb(0xFEF2F2).into(),
                red_border: rgb(0xFECACA).into(),
            }
        }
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
