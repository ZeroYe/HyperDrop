//! Audio focus state tracking for Xiaomi Mirror screens.
use super::{
    ScreenEvent,
    screen::{Screen, ScreenKey, ScreenRegistry},
};
use crate::{
    Result,
    protocol::messages::mirror::{AudioFocusMsg, TYPE_AUDIO_FOCUS, audio_focus_sync},
};
use prost::Message as _;
use serde::{Deserialize, Serialize};
use std::sync::Mutex;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AudioFocus {
    pub screen_id: u32,
    pub muted: bool,
    pub channel_type: u32,
    pub focus_gain: u32,
    pub usage: u32,
    pub package_name: String,
    pub client_id: String,
}

pub(super) fn receive(
    message_type: u8,
    payload: &[u8],
    screen_id: Option<u32>,
    package: Option<&str>,
    registry: &ScreenRegistry,
    focus_state: &Mutex<Option<AudioFocus>>,
) -> Result<Option<ScreenEvent>> {
    if message_type != TYPE_AUDIO_FOCUS {
        return Ok(None);
    }
    let message = AudioFocusMsg::decode(payload)?;
    if message.update_flag() != 0 {
        return Ok(None);
    }
    let Some(screen_id) = screen_id else {
        return Ok(None);
    };
    let package_name = message.package_name.clone().unwrap_or_default();
    let matches = if let Some(id) = message.screen_id {
        id == screen_id
    } else {
        match package {
            Some(name) => name == package_name,
            None => !registry
                .active
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&ScreenKey::App(package_name.clone())),
        }
    };
    if !matches {
        return Ok(None);
    }
    let focus = AudioFocus {
        screen_id,
        muted: message.muted(),
        channel_type: message.channel_type(),
        focus_gain: message.focus_gain(),
        usage: message.usage(),
        package_name,
        client_id: message.client_id.unwrap_or_default(),
    };
    if focus.channel_type == 0 {
        *focus_state.lock().unwrap_or_else(|e| e.into_inner()) = Some(focus.clone());
    }
    Ok(Some(ScreenEvent::AudioFocusChanged(focus)))
}

impl Screen {
    pub fn focus_muted(&self) -> bool {
        self.inner
            .audio_focus
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|f| f.muted)
    }

    pub async fn sync_audio_focus(&self) -> Result<()> {
        let cfg = self.configuration();
        self.inner
            .channel
            .send(&audio_focus_sync(cfg.session_id, cfg.screen_id))
            .await
    }
}
