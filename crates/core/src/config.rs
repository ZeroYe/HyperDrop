//! Persisted application preferences shared across macOS and Windows.
use crate::{Result, common::write_private_file_sync, paths};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TrayOpenMode {
    #[default]
    DoubleClick,
    RightClick,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AccentColor {
    #[default]
    Teal,
    Blue,
    Indigo,
    Rose,
    Graphite,
}

impl AccentColor {
    pub const ALL: &'static [AccentColor] = &[
        AccentColor::Teal,
        AccentColor::Blue,
        AccentColor::Indigo,
        AccentColor::Rose,
        AccentColor::Graphite,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AccentColor::Teal => "青绿 · Teal",
            AccentColor::Blue => "蔚蓝 · Blue",
            AccentColor::Indigo => "靛紫 · Indigo",
            AccentColor::Rose => "绯红 · Rose",
            AccentColor::Graphite => "石墨 · Graphite",
        }
    }

    pub fn rgb_hex(self, dark: bool) -> u32 {
        match (self, dark) {
            (AccentColor::Teal, false) => 0x0F766E,
            (AccentColor::Teal, true) => 0x14B8A6,
            (AccentColor::Blue, false) => 0x0067C0,
            (AccentColor::Blue, true) => 0x3B82F6,
            (AccentColor::Indigo, false) => 0x4F46E5,
            (AccentColor::Indigo, true) => 0x818CF8,
            (AccentColor::Rose, false) => 0xBE123C,
            (AccentColor::Rose, true) => 0xFB7185,
            (AccentColor::Graphite, false) => 0x1F2937,
            (AccentColor::Graphite, true) => 0x94A3B8,
        }
    }
}

fn default_card_radius() -> u8 {
    12
}

pub const CURRENT_CONFIG_VERSION: u32 = 2;

fn default_high_speed_transfer() -> bool {
    cfg!(target_os = "windows")
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub config_version: u32,
    pub receive_dir: PathBuf,
    pub auto_start: bool,
    pub show_tray_icon: bool,
    /// Legacy setting retained for backward JSON compatibility.
    pub tray_open_mode: TrayOpenMode,
    pub theme_mode: ThemePreference,
    pub accent_color: AccentColor,
    #[serde(default = "default_card_radius")]
    pub card_radius: u8,
    pub prefer_list_view: bool,
    #[serde(default = "default_high_speed_transfer")]
    pub high_speed_transfer: bool,
    pub clipboard_sync_enabled: bool,
    pub auto_accept_incoming: bool,
    pub show_transfer_popup: bool,
    pub show_clipboard_popup: bool,
    pub auto_open_folder_on_receive: bool,
    pub show_shell_menu: bool,
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
    #[serde(default = "default_true")]
    pub auto_download_updates: bool,
    #[serde(default)]
    pub last_update_check_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_token: Option<String>,
    pub setup_completed: bool,
    pub device_name: String,
    pub settings_window_pos: Option<[f32; 2]>,
    pub send_window_pos: Option<[f32; 2]>,
}

impl Default for AppConfig {
    fn default() -> Self {
        let host = std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| {
                if cfg!(target_os = "windows") {
                    "Windows PC".into()
                } else if cfg!(target_os = "macos") {
                    "Mac".into()
                } else {
                    "Desktop PC".into()
                }
            });
        Self {
            config_version: CURRENT_CONFIG_VERSION,
            receive_dir: paths::default_receive_dir(),
            auto_start: true,
            show_tray_icon: true,
            tray_open_mode: TrayOpenMode::DoubleClick,
            theme_mode: ThemePreference::System,
            accent_color: AccentColor::Teal,
            card_radius: default_card_radius(),
            prefer_list_view: false,
            high_speed_transfer: default_high_speed_transfer(),
            clipboard_sync_enabled: true,
            auto_accept_incoming: false,
            show_transfer_popup: true,
            show_clipboard_popup: true,
            auto_open_folder_on_receive: false,
            show_shell_menu: true,
            auto_check_updates: true,
            auto_download_updates: true,
            last_update_check_secs: None,
            github_token: None,
            setup_completed: true,
            device_name: host,
            settings_window_pos: None,
            send_window_pos: None,
        }
    }
}

fn parse_and_migrate_config_with(
    bytes: &[u8],
    windows_default_p2p: bool,
) -> serde_json::Result<AppConfig> {
    let mut cfg: AppConfig = serde_json::from_slice(bytes)?;
    let explicit_ver = serde_json::from_slice::<serde_json::Value>(bytes)
        .ok()
        .and_then(|v| v.get("config_version").and_then(|n| n.as_u64()))
        .unwrap_or(0) as u32;
    if explicit_ver < CURRENT_CONFIG_VERSION {
        if windows_default_p2p {
            cfg.high_speed_transfer = true;
        }
        cfg.config_version = CURRENT_CONFIG_VERSION;
    }
    Ok(cfg)
}

impl AppConfig {
    pub fn load() -> Self {
        let path = paths::config_file();
        match std::fs::read(&path) {
            Ok(bytes) => {
                parse_and_migrate_config_with(&bytes, default_high_speed_transfer()).unwrap_or_default()
            }
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> Result<()> {
        let mut to_save = self.clone();
        to_save.config_version = CURRENT_CONFIG_VERSION;
        let json = serde_json::to_vec_pretty(&to_save)?;
        write_private_file_sync(&paths::config_file(), &json)
    }

    /// Persist only one window's saved position without clobbering concurrent changes
    /// made by another GUI process (e.g. Main vs SendFiles).
    pub fn save_window_pos(is_send: bool, pos: [f32; 2]) -> Result<()> {
        let mut latest = Self::load();
        if is_send {
            latest.send_window_pos = Some(pos);
        } else {
            latest.settings_window_pos = Some(pos);
        }
        latest.save()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_config_json_defaults_new_fields() {
        let legacy = r#"{"auto_start":false,"show_tray_icon":true,"device_name":"TestPC"}"#;
        let cfg: AppConfig = serde_json::from_str(legacy).unwrap();
        assert!(!cfg.auto_start);
        assert!(cfg.show_tray_icon);
        assert_eq!(cfg.tray_open_mode, TrayOpenMode::DoubleClick);
        assert_eq!(cfg.theme_mode, ThemePreference::System);
        assert_eq!(cfg.accent_color, AccentColor::Teal);
        assert_eq!(cfg.card_radius, 12);
        assert_eq!(cfg.high_speed_transfer, default_high_speed_transfer());
        assert!(cfg.auto_check_updates);
        assert!(cfg.auto_download_updates);
        assert_eq!(cfg.last_update_check_secs, None);
        assert_eq!(cfg.github_token, None);
        assert_eq!(cfg.device_name, "TestPC");
    }

    #[test]
    fn legacy_windows_config_migrates_high_speed_transfer_once_and_respects_v2_override() {
        let pre_v2 = br#"{"high_speed_transfer":false,"device_name":"ZERO"}"#;
        let migrated = parse_and_migrate_config_with(pre_v2, true).unwrap();
        assert!(migrated.high_speed_transfer);
        assert_eq!(migrated.config_version, CURRENT_CONFIG_VERSION);

        let v2_explicit_off =
            br#"{"config_version":2,"high_speed_transfer":false,"device_name":"ZERO"}"#;
        let kept = parse_and_migrate_config_with(v2_explicit_off, true).unwrap();
        assert!(!kept.high_speed_transfer);
        assert_eq!(kept.config_version, CURRENT_CONFIG_VERSION);
    }

    #[test]
    fn config_appearance_roundtrips_snake_case() {
        let mut cfg = AppConfig::default();
        cfg.theme_mode = ThemePreference::Dark;
        cfg.accent_color = AccentColor::Indigo;
        cfg.card_radius = 16;
        cfg.prefer_list_view = true;
        cfg.high_speed_transfer = true;
        cfg.auto_check_updates = false;
        cfg.auto_download_updates = false;
        cfg.last_update_check_secs = Some(1_766_800_000);
        cfg.github_token = Some("github_pat_demo123".into());
        let json = serde_json::to_string(&cfg).unwrap();
        assert!(json.contains("\"dark\""));
        assert!(json.contains("\"indigo\""));
        assert!(json.contains("\"high_speed_transfer\":true"));
        let decoded: AppConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded.theme_mode, ThemePreference::Dark);
        assert_eq!(decoded.accent_color, AccentColor::Indigo);
        assert_eq!(decoded.card_radius, 16);
        assert!(decoded.prefer_list_view);
        assert!(decoded.high_speed_transfer);
        assert!(!decoded.auto_check_updates);
        assert!(!decoded.auto_download_updates);
        assert_eq!(decoded.last_update_check_secs, Some(1_766_800_000));
        assert_eq!(decoded.github_token.as_deref(), Some("github_pat_demo123"));
    }
}
