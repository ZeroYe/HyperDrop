//! Mouse, keyboard, IME text, and standalone app resize input controls for Xiaomi Mirror.
use super::Screen;
use crate::{
    Result,
    protocol::messages::mirror::{ScreenCommand, key_input, mouse_input, text_input},
};
use anyhow::bail;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum MouseAction {
    LeftDown = 0,
    LeftUp = 1,
    RightDown = 2,
    RightUp = 3,
    LeftDoubleClick = 4,
    Move = 5,
    WheelForward = 6,
    WheelBackward = 7,
    WheelLeft = 8,
    WheelRight = 9,
}

impl MouseAction {
    pub fn from_u32(value: u32) -> Option<Self> {
        match value {
            0 => Some(Self::LeftDown),
            1 => Some(Self::LeftUp),
            2 => Some(Self::RightDown),
            3 => Some(Self::RightUp),
            4 => Some(Self::LeftDoubleClick),
            5 => Some(Self::Move),
            6 => Some(Self::WheelForward),
            7 => Some(Self::WheelBackward),
            8 => Some(Self::WheelLeft),
            9 => Some(Self::WheelRight),
            _ => None,
        }
    }
}

impl Screen {
    /// Resize a standalone app virtual display while preserving phone-native DPI (`density = 0`).
    pub async fn resize_app(&self, width: u32, height: u32) -> Result<()> {
        let Some(package) = &self.inner.package else {
            return Ok(());
        };
        if width == 0 || height == 0 {
            bail!("dimensions must be greater than 0");
        }
        let cfg = self.configuration();
        let request = ScreenCommand::App {
            package: package.clone(),
            width,
            height,
            density: 0,
            screen_id: cfg.screen_id,
            resize: true,
            prefer_phone_ime: false,
        };
        self.inner.channel.send(&request.encode()).await
    }

    /// Commit UTF-8 text via Mirror input channel.
    pub async fn commit_text(&self, text: &str) -> Result<()> {
        let cfg = self.configuration();
        self.inner
            .channel
            .send(&text_input(cfg.session_id, cfg.screen_id, text.to_owned()))
            .await
    }

    /// Send mouse input at phone canvas pixel coordinates.
    pub async fn mouse(
        &self,
        action: MouseAction,
        x: i32,
        y: i32,
        state: u32,
        scroll_delta: i32,
    ) -> Result<()> {
        let cfg = self.configuration();
        self.inner
            .channel
            .send(&mouse_input(
                cfg.session_id,
                cfg.screen_id,
                action as u32,
                state,
                x,
                y,
                scroll_delta,
            ))
            .await
    }

    /// Send Android KeyEvent code (`down = true` press, `false` release).
    pub async fn key(&self, code: u32, down: bool, meta_info: u32) -> Result<()> {
        let cfg = self.configuration();
        self.inner
            .channel
            .send(&key_input(
                cfg.session_id,
                cfg.screen_id,
                code,
                meta_info,
                down,
            ))
            .await
    }
}
