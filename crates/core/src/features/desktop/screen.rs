//! Screen lifecycle, CAST reader, and volume/event controls for Xiaomi Mirror.
use super::{AppOptions, ScreenConfiguration, ScreenEvent, audio};
use crate::{
    Result,
    protocol::messages::mirror::{
        FrameDecoder, ScreenCommand, ScreenUpdate, TYPE_SCREEN, screen_ack, simple_event,
        volume_set,
    },
    session::{Channel, ChannelEvent, Session},
};
use anyhow::{Context, bail};
use prost::Message as _;
use std::{
    collections::BTreeSet,
    net::Ipv4Addr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Notify, broadcast, watch};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ScreenKey {
    Desktop,
    App(String),
    Attach(u64),
}

#[derive(Default)]
pub(super) struct ScreenRegistry {
    pub(super) creating: tokio::sync::Mutex<()>,
    pub(super) active: Mutex<BTreeSet<ScreenKey>>,
    pub(super) next_attach: AtomicU64,
}

pub(super) struct ScreenRegistration {
    registry: Arc<ScreenRegistry>,
    key: ScreenKey,
    released: AtomicBool,
}

impl ScreenRegistration {
    fn acquire(registry: Arc<ScreenRegistry>, key: ScreenKey) -> Result<Self> {
        let mut active = registry.active.lock().unwrap_or_else(|e| e.into_inner());
        if active.contains(&key) {
            match &key {
                ScreenKey::Desktop => bail!("该设备的手机主屏投屏已在运行中"),
                ScreenKey::App(pkg) => bail!("应用 {pkg} 投屏窗口已在运行中"),
                ScreenKey::Attach(_) => bail!("投屏会话冲突"),
            }
        }
        active.insert(key.clone());
        drop(active);
        Ok(Self {
            registry,
            key,
            released: AtomicBool::new(false),
        })
    }

    fn release(&self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            let mut active = self
                .registry
                .active
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            active.remove(&self.key);
        }
    }
}

impl Drop for ScreenRegistration {
    fn drop(&mut self) {
        self.release();
    }
}

pub(super) struct ScreenInner {
    pub(super) _session: Session,
    pub(super) channel: Channel,
    pub(super) package: Option<String>,
    pub(super) configuration: watch::Receiver<ScreenConfiguration>,
    pub(super) events: broadcast::Sender<ScreenEvent>,
    stopped: AtomicBool,
    stop: Arc<Notify>,
    pub(super) registration: ScreenRegistration,
    pub(super) audio_focus: Arc<Mutex<Option<audio::AudioFocus>>>,
}

impl Drop for ScreenInner {
    fn drop(&mut self) {
        self.stop.notify_one();
    }
}

#[derive(Clone)]
pub struct Screen {
    pub(super) inner: Arc<ScreenInner>,
}

impl Screen {
    pub async fn open_desktop(session: &Session) -> Result<Self> {
        Self::open(session, None, AppOptions::default(), false).await
    }

    pub async fn attach(session: &Session) -> Result<Self> {
        Self::open(session, None, AppOptions::default(), true).await
    }

    pub async fn open_app(session: &Session, package: &str, options: AppOptions) -> Result<Self> {
        if package.is_empty() {
            bail!("app package name cannot be empty");
        }
        if options.width.is_some() != options.height.is_some() {
            bail!("specify both width and height, or leave both empty");
        }
        if options.width == Some(0) || options.height == Some(0) || options.density == Some(0) {
            bail!("custom app dimensions and density must be greater than 0");
        }
        Self::open(session, Some(package.to_owned()), options, false).await
    }

    async fn open(
        session: &Session,
        package: Option<String>,
        options: AppOptions,
        attach: bool,
    ) -> Result<Self> {
        let registry = session.extension::<ScreenRegistry>();
        let _creating = registry.creating.lock().await;
        let key = if attach {
            ScreenKey::Attach(registry.next_attach.fetch_add(1, Ordering::Relaxed))
        } else if let Some(pkg) = &package {
            ScreenKey::App(pkg.clone())
        } else {
            ScreenKey::Desktop
        };
        let registration = ScreenRegistration::acquire(registry.clone(), key)?;
        let channel = session.open_cast().await?;
        let incoming = channel.subscribe();
        let requested_package = package.clone();
        let initial = ScreenConfiguration {
            phone_ip: channel.peer_ip(),
            screen_id: 0,
            session_id: 0,
            port: 0,
            width: 0,
            height: 0,
            real_width: 0,
            real_height: 0,
            landscape: false,
            app_name: String::new(),
            configuration: 0,
            support_max: 0,
            supports_volume: false,
            volume_value: 0,
        };
        let (config_tx, config_rx) = watch::channel(initial);
        let (events, _) = broadcast::channel(128);
        let audio_registry = registry.clone();
        let audio_focus = Arc::new(Mutex::new(None));
        let screen = Self {
            inner: Arc::new(ScreenInner {
                _session: session.clone(),
                channel: channel.clone(),
                package,
                configuration: config_rx.clone(),
                events: events.clone(),
                stopped: AtomicBool::new(false),
                stop: Arc::new(Notify::new()),
                registration,
                audio_focus: audio_focus.clone(),
            }),
        };
        let stop = screen.inner.stop.clone();
        tokio::spawn(run_screen_reader(ScreenReaderCtx {
            channel,
            incoming,
            stop,
            attach,
            requested_package,
            audio_registry,
            audio_focus,
            config_tx,
            events,
        }));

        let request = if let Some(package) = &screen.inner.package {
            let width = options.width.unwrap_or(0);
            let height = options.height.unwrap_or(0);
            let density = options.density.unwrap_or(0);
            tracing::info!(
                "[screen=pending cast={}] create requested: type=app package={:?} size={}x{} density={}",
                screen.inner.channel.id(),
                package,
                width,
                height,
                density,
            );
            ScreenCommand::App {
                package: package.clone(),
                width,
                height,
                density,
                screen_id: 0,
                resize: false,
                prefer_phone_ime: options.prefer_phone_ime,
            }
            .encode()
        } else {
            tracing::info!(
                "[screen=pending cast={}] create requested: type=desktop attach={attach}",
                screen.inner.channel.id(),
            );
            ScreenCommand::Desktop.encode()
        };

        if !attach
            && let Err(error) = screen.inner.channel.send(&request).await
        {
            tracing::info!(
                "[screen=pending cast={}] create send failed: {error:#}",
                screen.inner.channel.id()
            );
            let _ = screen.close().await;
            return Err(error);
        }

        let mut ready = config_rx;
        let is_app = screen.inner.package.is_some();
        let result = tokio::time::timeout(Duration::from_secs(12), async {
            loop {
                {
                    let config = ready.borrow();
                    match config.configuration {
                        3 => bail!("手机端已结束投屏"),
                        7 if config.support_max != 0 => {
                            bail!("已达到手机端最大投屏窗口数量上限（{}）", config.support_max)
                        }
                        7 => bail!("已达到手机端最大投屏窗口数量上限"),
                        _ if config.port != 0 => return Ok(()),
                        _ => {}
                    }
                }
                ready
                    .changed()
                    .await
                    .context("screen configuration channel closed")?;
            }
        })
        .await
        .with_context(|| {
            if is_app {
                "等待手机打开应用投屏超时（请确认手机已亮屏且已安装该应用）"
            } else {
                "等待手机开启妙享桌面超时（请确认手机已解锁并允许互联投屏）"
            }
        })
        .and_then(|r| r);

        if let Err(error) = result {
            tracing::info!(
                "[screen={} cast={}] create failed: {error:#}",
                screen.configuration().screen_id,
                screen.inner.channel.id()
            );
            let _ = screen.close().await;
            return Err(error);
        }
        tracing::info!(
            "[screen={} cast={}] create ready: port={} size={}x{}",
            screen.configuration().screen_id,
            screen.inner.channel.id(),
            screen.configuration().port,
            screen.configuration().width,
            screen.configuration().height,
        );
        Ok(screen)
    }

    pub fn local_ip(&self) -> Ipv4Addr {
        self.inner.channel.local_ip()
    }

    pub fn peer_ip(&self) -> Ipv4Addr {
        self.inner.channel.peer_ip()
    }

    pub fn configuration(&self) -> ScreenConfiguration {
        self.inner.configuration.borrow().clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ScreenEvent> {
        self.inner.events.subscribe()
    }

    /// Set phone media volume (`0..=10000` basis points).
    pub async fn set_volume(&self, basis_points: u32) -> Result<()> {
        let clamped = basis_points.min(10_000);
        self.inner.channel.send(&volume_set(clamped)).await
    }

    /// Send a mirror simple control event (`TYPE_SIMPLE_EVENT`).
    pub async fn send_simple_event(&self, event: u32, int_value: i32) -> Result<()> {
        let cfg = self.configuration();
        self.inner
            .channel
            .send(&simple_event(cfg.session_id, event, int_value))
            .await
    }

    /// Close this screen cleanly and release its CAST lease.
    pub async fn close(&self) -> Result<()> {
        if self.inner.stopped.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let mut configuration = self.inner.configuration.clone();
        let cfg = configuration.borrow().clone();
        let assigned = cfg.port != 0 && (self.inner.package.is_none() || cfg.screen_id != 0);
        let send = if !assigned || cfg.configuration == 3 {
            Ok(())
        } else {
            let cmd = if cfg.screen_id != 0 {
                ScreenCommand::Destroy {
                    session_id: cfg.session_id,
                    screen_id: cfg.screen_id,
                }
            } else {
                ScreenCommand::Close {
                    session_id: cfg.session_id,
                    screen_id: cfg.screen_id,
                }
            };
            self.inner.channel.send(&cmd.encode()).await
        };

        let hidden = if send.is_ok() && assigned && cfg.configuration != 3 {
            let _ = tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    if configuration.borrow().configuration == 3 {
                        return Ok::<(), anyhow::Error>(());
                    }
                    configuration
                        .changed()
                        .await
                        .context("configuration channel closed while waiting for ON_HIDE")?;
                }
            })
            .await;
            Ok(())
        } else {
            Ok(())
        };

        self.inner.stop.notify_one();
        let close = self.inner.channel.close().await;
        self.inner.registration.release();
        let _ = self
            .inner
            .events
            .send(ScreenEvent::Closed("screen closed".into()));
        send.and(hidden).and(close)
    }
}

impl Session {
    pub async fn open_desktop(&self) -> Result<Screen> {
        Screen::open_desktop(self).await
    }

    pub async fn attach_screen(&self) -> Result<Screen> {
        Screen::attach(self).await
    }

    pub async fn open_app(&self, package: &str, options: AppOptions) -> Result<Screen> {
        Screen::open_app(self, package, options).await
    }
}

struct ScreenReaderCtx {
    channel: Channel,
    incoming: broadcast::Receiver<ChannelEvent>,
    stop: Arc<Notify>,
    attach: bool,
    requested_package: Option<String>,
    audio_registry: Arc<ScreenRegistry>,
    audio_focus: Arc<Mutex<Option<audio::AudioFocus>>>,
    config_tx: watch::Sender<ScreenConfiguration>,
    events: broadcast::Sender<ScreenEvent>,
}

async fn run_screen_reader(mut ctx: ScreenReaderCtx) {
    let mut decoder = FrameDecoder::default();
    let mut assigned = (!ctx.attach && ctx.requested_package.is_none()).then_some(0);
    loop {
        let bytes = tokio::select! {
            _ = ctx.stop.notified() => break,
            message = ctx.incoming.recv() => match message {
                Ok(ChannelEvent::Data(bytes)) => bytes,
                Ok(ChannelEvent::Closed(reason)) => {
                    tracing::info!("[screen={assigned:?} cast={}] CAST channel closed", ctx.channel.id());
                    let _ = ctx.events.send(ScreenEvent::Closed(reason));
                    break;
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(
                        "[screen={assigned:?} cast={}] CAST channel lagged by {skipped} events; continuing",
                        ctx.channel.id()
                    );
                    continue;
                }
                Err(broadcast::error::RecvError::Closed) => {
                    let _ = ctx.events.send(ScreenEvent::Error("channel closed".into()));
                    break;
                }
            },
        };
        let frames = match decoder.feed(&bytes) {
            Ok(frames) => frames,
            Err(error) => {
                let _ = ctx
                    .events
                    .send(ScreenEvent::Error(format!("screen frame error: {error:#}")));
                break;
            }
        };
        for frame in frames {
            if frame.message_type != TYPE_SCREEN {
                if let Ok(Some(event)) = audio::receive(
                    frame.message_type,
                    &frame.payload,
                    assigned,
                    ctx.requested_package.as_deref(),
                    &ctx.audio_registry,
                    &ctx.audio_focus,
                ) {
                    let _ = ctx.events.send(event);
                }
                continue;
            }
            handle_screen_update(&ctx, &mut assigned, &frame.payload).await;
        }
    }
}

async fn handle_screen_update(ctx: &ScreenReaderCtx, assigned: &mut Option<u32>, payload: &[u8]) {
    let update = match ScreenUpdate::decode(payload) {
        Ok(update) => update,
        Err(error) => {
            let _ = ctx.events.send(ScreenEvent::Error(format!(
                "screen configuration error: {error:#}"
            )));
            return;
        }
    };
    if update.update_flag() != 0 {
        return;
    }
    let screen_id = update.screen_id();
    let kind = update.configuration();
    let update_port = update.port() as u16;
    let update_package = update.package();
    if let Some(id) = *assigned {
        if id != screen_id {
            return;
        }
    } else if ctx.attach {
        if kind == 0 && screen_id != 0 && update_port != 0 {
            *assigned = Some(screen_id);
        } else {
            return;
        }
    } else {
        let package_matches = ctx.requested_package.as_deref() == Some(update_package);
        if kind == 0 && screen_id != 0 && update_port != 0 && package_matches {
            *assigned = Some(screen_id);
        } else if !(kind == 7 && (update_package.is_empty() || package_matches)
            || kind == 3 && package_matches)
        {
            return;
        }
    }

    let mut config = ctx.config_tx.borrow().clone();
    if let Some(id) = *assigned {
        config.screen_id = id;
    }
    config.configuration = kind;
    config.support_max = update.support_max();
    if kind == 0 || update.supports_volume.is_some() {
        config.supports_volume = update.supports_volume();
    }
    if update.volume.is_some() {
        config.volume_value = update.volume();
    }
    if update.session_id() != 0 {
        config.session_id = update.session_id();
    }
    if update_port != 0 {
        config.port = update_port;
    }
    if update.width() != 0 {
        config.width = update.width();
    }
    if update.height() != 0 {
        config.height = update.height();
    }
    if update.real_width() != 0 {
        config.real_width = update.real_width();
    }
    if update.real_height() != 0 {
        config.real_height = update.real_height();
    }
    config.landscape = update.landscape();
    if let Some(name) = update.app_name.filter(|s| !s.is_empty()) {
        config.app_name = name;
    }

    if config.configuration == 1 {
        let ack = screen_ack(config.session_id, screen_id);
        if let Err(error) = ctx.channel.send(&ack).await {
            let _ = ctx.events.send(ScreenEvent::Error(format!(
                "screen size ACK failed: {error:#}"
            )));
        }
    }
    ctx.config_tx.send_replace(config.clone());
    if config.configuration == 3 {
        let _ = ctx
            .events
            .send(ScreenEvent::Closed("手机端已结束投屏".into()));
    } else {
        let _ = ctx.events.send(ScreenEvent::ConfigurationChanged(config));
    }
}

#[cfg(test)]
mod tests {
    use super::{ScreenKey, ScreenRegistration, ScreenRegistry};
    use std::sync::{Arc, atomic::Ordering};

    #[test]
    fn screen_registry_allows_desktop_plus_app_and_rejects_duplicates() {
        let registry = Arc::new(ScreenRegistry::default());

        let desktop = ScreenRegistration::acquire(registry.clone(), ScreenKey::Desktop).unwrap();
        assert!(ScreenRegistration::acquire(registry.clone(), ScreenKey::Desktop).is_err());

        let app =
            ScreenRegistration::acquire(registry.clone(), ScreenKey::App("com.demo".into()))
                .unwrap();
        assert!(
            ScreenRegistration::acquire(registry.clone(), ScreenKey::App("com.demo".into()))
                .is_err()
        );

        let attach = ScreenRegistration::acquire(
            registry.clone(),
            ScreenKey::Attach(registry.next_attach.fetch_add(1, Ordering::Relaxed)),
        )
        .unwrap();

        drop((desktop, app, attach));
        assert!(registry.active.lock().unwrap().is_empty());
    }
}
