//! Phone recent apps listing over Xiaomi Mirror's `com.xiaomi.mirror:RecentApps` channel.
use crate::{
    Result,
    protocol::messages::mirror::{
        FrameDecoder, TYPE_RECENT_APPS, decode_recent_apps, recent_apps_request,
    },
    session::{Channel, ChannelEvent, Session},
};
use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use std::time::Duration;

const RECENT_APPS_SERVICE: &str = crate::protocol::service::RECENT_APPS;
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PhoneApp {
    pub package: String,
    pub name: String,
    #[serde(default)]
    pub icon: Vec<u8>,
}

#[derive(Default)]
struct AppRuntime {
    channel: tokio::sync::Mutex<Option<Channel>>,
}

impl AppRuntime {
    async fn ensure_channel(slot: &mut Option<Channel>, session: &Session) -> Result<Channel> {
        if let Some(channel) = slot.as_ref().filter(|channel| !channel.is_closed()) {
            return Ok(channel.clone());
        }
        *slot = None;
        let channel = session
            .open_channel(
                RECENT_APPS_SERVICE,
                crate::protocol::service::TRUST_PAIR,
                session.sdk_platform(),
            )
            .await?;
        *slot = Some(channel.clone());
        Ok(channel)
    }

    async fn invalidate_slot(slot: &mut Option<Channel>, channel: &Channel) {
        if slot
            .as_ref()
            .is_some_and(|value| value.id() == channel.id())
        {
            *slot = None;
            let _ = channel.close().await;
        }
    }

    async fn request(
        &self,
        session: &Session,
        packet: Vec<u8>,
        response_type: u8,
    ) -> Result<Vec<u8>> {
        let mut slot = self.channel.lock().await;
        for attempt in 0..2 {
            let channel =
                tokio::time::timeout(RESPONSE_TIMEOUT, Self::ensure_channel(&mut slot, session))
                    .await
                    .context("打开最近应用通道超时")??;
            let mut incoming = channel.subscribe();
            if let Err(error) = channel.send(&packet).await {
                Self::invalidate_slot(&mut slot, &channel).await;
                if attempt == 0 {
                    continue;
                }
                return Err(error);
            }
            let result = tokio::time::timeout(RESPONSE_TIMEOUT, async {
                let mut decoder = FrameDecoder::default();
                loop {
                    let bytes = match incoming.recv().await.context("等待手机应用列表失败")? {
                        ChannelEvent::Data(bytes) => bytes,
                        ChannelEvent::Closed(reason) => bail!("应用列表通道已关闭：{reason}"),
                    };
                    for frame in decoder.feed(&bytes)? {
                        if frame.message_type == response_type {
                            return Ok(frame.payload);
                        }
                    }
                }
            })
            .await
            .context("获取手机最近应用列表超时")
            .and_then(|r| r);

            match result {
                Ok(payload) => return Ok(payload),
                Err(error) => {
                    let closed = channel.is_closed();
                    Self::invalidate_slot(&mut slot, &channel).await;
                    if attempt == 0 && closed {
                        continue;
                    }
                    return Err(error);
                }
            }
        }
        unreachable!("app request retry loop always returns")
    }
}

impl Session {
    /// Query recent phone apps that can be launched as standalone Mirror app windows.
    pub async fn recent_apps(&self) -> Result<Vec<PhoneApp>> {
        let runtime = self.extension::<AppRuntime>();
        let payload = runtime
            .request(self, recent_apps_request(), TYPE_RECENT_APPS)
            .await?;
        let apps = decode_recent_apps(&payload)?;
        Ok(apps
            .into_iter()
            .map(|a| PhoneApp {
                package: a.package,
                name: a.name,
                icon: a.icon,
            })
            .collect())
    }
}
