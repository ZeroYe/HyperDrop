//! Phone battery reporting and remote ringer ("find phone") control sharing one same-account
//! SDK channel (`com.milink.service:shared_channel`).
use crate::{
    Result,
    protocol::{
        messages::phone::{self, Battery, PhoneReply, QUERY_BATTERY, QUERY_RING},
        service,
    },
    session::{Channel, ChannelEvent, LinkKind, Session},
};
use anyhow::{Context, bail, ensure};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::{
    sync::{broadcast, mpsc, oneshot, watch},
    task::JoinHandle,
    time::{self, MissedTickBehavior},
};

const REFRESH: Duration = Duration::from_secs(60);
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct PhoneStatus {
    pub battery: Option<Battery>,
    /// `None` until the phone confirms ringer support/state via `FIND_DEVICE` + `QUERY_RING`.
    pub ringing: Option<bool>,
}

struct RingCommand {
    enabled: bool,
    reply: oneshot::Sender<Result<()>>,
}

/// Live phone status poller & remote ringer controller bound to an active [`Session`].
pub struct PhoneControl {
    commands: mpsc::Sender<RingCommand>,
    status: watch::Receiver<PhoneStatus>,
    task: JoinHandle<()>,
}

impl PhoneControl {
    /// Start monitoring phone battery & ringer state if the connected peer advertises
    /// `com.milink.service:shared_channel` over a non-BLE link.
    pub fn start(session: &Session, local_name: String) -> Option<Self> {
        if session.link_kind() == Some(LinkKind::Ble)
            || !session.has_peer_service(service::PHONE_CONTROL)
        {
            return None;
        }
        let (commands, rx) = mpsc::channel(2);
        let (status_tx, status) = watch::channel(PhoneStatus::default());
        let task = tokio::spawn(monitor(session.clone(), local_name, rx, status_tx));
        Some(Self {
            commands,
            status,
            task,
        })
    }

    pub fn status(&self) -> PhoneStatus {
        *self.status.borrow()
    }

    pub fn subscribe(&self) -> watch::Receiver<PhoneStatus> {
        self.status.clone()
    }

    /// Ask the peer phone to start or stop ringing (find-my-phone).
    pub async fn set_ringing(&self, enabled: bool) -> Result<()> {
        let (reply, result) = oneshot::channel();
        self.commands
            .try_send(RingCommand { enabled, reply })
            .context("设备控制通道暂不可用")?;
        result.await.context("设备控制通道已关闭")?
    }
}

impl Drop for PhoneControl {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct ControlLink {
    channel: Channel,
    events: broadcast::Receiver<ChannelEvent>,
}

impl ControlLink {
    async fn open(session: &Session) -> Result<Self> {
        let channel = time::timeout(
            TIMEOUT,
            session.open_channel(
                service::PHONE_CONTROL,
                service::TRUST_PAIR,
                session.sdk_platform(),
            ),
        )
        .await
        .context("phone control channel timed out")??;
        let events = channel.subscribe();
        Ok(Self { channel, events })
    }

    async fn receive(
        &mut self,
        status_tx: &watch::Sender<PhoneStatus>,
    ) -> Result<Option<PhoneReply>> {
        let data = match self.events.recv().await {
            Ok(ChannelEvent::Data(data)) => data,
            Ok(ChannelEvent::Closed(reason)) => bail!("phone control closed: {reason}"),
            Err(broadcast::error::RecvError::Lagged(_)) => return Ok(None),
            Err(broadcast::error::RecvError::Closed) => bail!("phone control events closed"),
        };
        let reply = match phone::decode(&data) {
            Ok(reply) => reply,
            Err(err) => {
                tracing::debug!("[phone] ignored invalid phone reply: {err}");
                return Ok(None);
            }
        };
        apply_reply(status_tx, reply);
        Ok(reply)
    }

    async fn ring(
        &mut self,
        status_tx: &watch::Sender<PhoneStatus>,
        name: &str,
        enabled: bool,
    ) -> Result<()> {
        ensure!(
            status_tx.borrow().ringing.is_some(),
            "对方设备不支持或尚未就绪响铃寻机"
        );
        self.channel
            .send(&phone::ring_request(enabled, name))
            .await?;
        time::timeout(TIMEOUT, async {
            loop {
                match self.receive(status_tx).await? {
                    Some(PhoneReply::RingAck {
                        enabled: requested,
                        code,
                    }) if requested == enabled => {
                        ensure!(code == 0, "对方设备拒绝了响铃请求（错误码 {code}）");
                        status_tx.send_if_modified(|s| {
                            if s.ringing != Some(enabled) {
                                s.ringing = Some(enabled);
                                true
                            } else {
                                false
                            }
                        });
                        return Ok(());
                    }
                    Some(PhoneReply::RingStatus(active)) if active == enabled => return Ok(()),
                    _ => {}
                }
            }
        })
        .await
        .context("响铃控制超时")?
    }
}

fn apply_reply(status_tx: &watch::Sender<PhoneStatus>, reply: Option<PhoneReply>) {
    match reply {
        Some(PhoneReply::Battery(value)) => {
            status_tx.send_if_modified(|s| {
                if s.battery != Some(value) {
                    s.battery = Some(value);
                    true
                } else {
                    false
                }
            });
        }
        Some(PhoneReply::RingStatus(active)) => {
            status_tx.send_if_modified(|s| {
                if s.ringing != Some(active) {
                    s.ringing = Some(active);
                    true
                } else {
                    false
                }
            });
        }
        _ => {}
    }
}

async fn monitor(
    session: Session,
    local_name: String,
    mut commands: mpsc::Receiver<RingCommand>,
    status_tx: watch::Sender<PhoneStatus>,
) {
    let mut refresh = time::interval(REFRESH);
    refresh.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut link: Option<ControlLink> = None;
    loop {
        let command = tokio::select! {
            _ = refresh.tick() => None,
            cmd = commands.recv() => match cmd {
                Some(cmd) => Some(cmd),
                None => break,
            },
            event = async {
                match &mut link {
                    Some(active) => active.receive(&status_tx).await,
                    None => std::future::pending().await,
                }
            } => {
                if let Err(err) = event {
                    tracing::debug!("[phone] status stream ended: {err}");
                    link = None;
                }
                continue;
            }
        };
        if session.is_closed() {
            break;
        }
        if link.as_ref().is_none_or(|l| l.channel.is_closed()) {
            match ControlLink::open(&session).await {
                Ok(active) => link = Some(active),
                Err(err) => {
                    if let Some(cmd) = command {
                        let _ = cmd.reply.send(Err(err));
                    } else {
                        tracing::debug!("[phone] status channel unavailable: {err}");
                    }
                    continue;
                }
            }
        }
        let Some(active) = link.as_mut() else {
            continue;
        };
        if let Some(cmd) = command {
            let result = active.ring(&status_tx, &local_name, cmd.enabled).await;
            let _ = cmd.reply.send(result);
        } else {
            if session.has_peer_service(service::FIND_DEVICE) {
                let _ = active.channel.send(&QUERY_RING).await;
            }
            let _ = active.channel.send(&QUERY_BATTERY).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_reply_updates_battery_and_ringer_status_only_on_change() {
        let (tx, mut rx) = watch::channel(PhoneStatus::default());
        assert_eq!(*rx.borrow(), PhoneStatus::default());

        apply_reply(
            &tx,
            Some(PhoneReply::Battery(Battery {
                percent: 78,
                charging: true,
            })),
        );
        assert!(rx.has_changed().unwrap());
        let st = *rx.borrow_and_update();
        assert_eq!(
            st.battery,
            Some(Battery {
                percent: 78,
                charging: true
            })
        );
        assert_eq!(st.ringing, None);

        // Identical battery reply should not spuriously notify watchers.
        apply_reply(
            &tx,
            Some(PhoneReply::Battery(Battery {
                percent: 78,
                charging: true,
            })),
        );
        assert!(!rx.has_changed().unwrap());

        apply_reply(&tx, Some(PhoneReply::RingStatus(true)));
        assert!(rx.has_changed().unwrap());
        assert_eq!(rx.borrow_and_update().ringing, Some(true));

        apply_reply(&tx, Some(PhoneReply::RingStatus(false)));
        assert!(rx.has_changed().unwrap());
        assert_eq!(rx.borrow_and_update().ringing, Some(false));
    }
}
