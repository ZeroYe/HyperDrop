//! Desktop and standalone App screen projection, input routing, and audio focus
//! over Xiaomi Mirror's CAST channel (`com.xiaomi.mirror:cast`).
use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;

pub mod audio;
mod input;
mod screen;

pub use audio::AudioFocus;
pub use input::MouseAction;
pub use screen::Screen;

/// Requested standalone App virtual display canvas.
/// Leaving `width`, `height`, or `density` as `None` follows the phone's native metrics.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AppOptions {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub density: Option<u32>,
    pub prefer_phone_ime: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScreenConfiguration {
    pub phone_ip: Ipv4Addr,
    pub screen_id: u32,
    pub session_id: u64,
    pub port: u16,
    pub width: u32,
    pub height: u32,
    pub real_width: u32,
    pub real_height: u32,
    pub landscape: bool,
    pub app_name: String,
    pub configuration: u32,
    pub support_max: u32,
    pub supports_volume: bool,
    pub volume_value: i32,
}

#[derive(Clone, Debug)]
pub enum ScreenEvent {
    ConfigurationChanged(ScreenConfiguration),
    AudioFocusChanged(AudioFocus),
    Closed(String),
    Error(String),
}
