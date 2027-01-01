//! Authenticated loopback IPC client bridging `hyperdrop-mirror` with the HyperDrop daemon host
//! and driving the WFD RTSP/RTP + OpenH264 decoding pipeline in background tasks.
use crate::{
    audio::{DEFAULT_MIRROR_VOLUME_BP, MirrorAudioPipeline, resolved_config_volume},
    decoder::{DecodedFrame, VideoPipeline},
    ts_demux::AudioAccessUnit,
    wfd::{TsChunk, WfdControl, run_wfd_stream},
};
use anyhow::{Context, Result, anyhow, bail};
use hyperdrop_plugin_ipc::{
    MAX_PLUGIN_IPC_LINE_BYTES, MIRROR_PLUGIN_ID, MirrorScreenInfo, PLUGIN_PROTOCOL_VERSION,
    PLUGIN_TOKEN_ENV, PluginClientMsg, PluginDeviceInfo, PluginHostMsg, PluginPhoneApp,
    compute_auth_response,
};
use std::{
    net::Ipv4Addr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    sync::mpsc as tmpsc,
};

const TS_CHANNEL_CAPACITY: usize = 4096;
const VFR_IDLE_FLUSH_TIMEOUT: Duration = Duration::from_millis(20);
const MAX_DRAIN_CHUNKS_PER_BATCH: usize = 256;

pub enum UiEvent {
    Connected {
        devices: Vec<PluginDeviceInfo>,
        is_dark: bool,
        accent_rgb: u32,
    },
    DevicesUpdated(Vec<PluginDeviceInfo>),
    MirrorReady {
        peer_name: String,
        config: MirrorScreenInfo,
    },
    MirrorConfigChanged {
        config: MirrorScreenInfo,
    },
    MirrorClosed {
        reason: String,
    },
    MirrorError(String),
    RecentApps(Vec<PluginPhoneApp>),
    HostShutdown,
}

pub enum MirrorAction {
    StartMirror {
        peer_ip: Ipv4Addr,
        peer_port: u16,
        package: Option<String>,
    },
    #[allow(dead_code)]
    StopMirror,
    ListRecentApps {
        peer_ip: Ipv4Addr,
        peer_port: u16,
    },
    Mouse {
        action: u32,
        x: i32,
        y: i32,
        state: u32,
        scroll_delta: i32,
    },
    Key {
        code: u32,
        down: bool,
        meta: u32,
    },
    CommitText(String),
    SetVolume(u32),
    RequestKeyframe,
    Shutdown,
}

pub struct MirrorRuntimeHandle {
    pub action_tx: tmpsc::Sender<MirrorAction>,
    pub event_rx: mpsc::Receiver<UiEvent>,
    latest_frame: Arc<Mutex<Option<(DecodedFrame, u32)>>>,
    target_max_dim: Arc<AtomicU32>,
    audio_volume_bp: Arc<AtomicU32>,
    audio_muted: Arc<AtomicBool>,
    audio_frames_decoded: Arc<AtomicU64>,
    audio_error: Arc<Mutex<Option<String>>>,
}

impl MirrorRuntimeHandle {
    pub fn take_latest_frame(&self) -> Option<(DecodedFrame, u32)> {
        self.latest_frame
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
    }

    pub fn set_target_max_dim(&self, max_dim_px: u32) {
        self.target_max_dim
            .store(max_dim_px.clamp(640, 4096), Ordering::Relaxed);
    }

    pub fn set_audio_volume_bp(&self, volume_bp: u32) {
        self.audio_volume_bp
            .store(volume_bp.min(10_000), Ordering::Relaxed);
    }

    pub fn set_audio_muted(&self, muted: bool) {
        self.audio_muted.store(muted, Ordering::Relaxed);
    }

    pub fn audio_active(&self) -> bool {
        self.audio_frames_decoded.load(Ordering::Relaxed) > 0
    }

    pub fn audio_error(&self) -> Option<String> {
        self.audio_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn send(&self, action: MirrorAction) {
        let _ = self.action_tx.try_send(action);
    }
}

/// Coalesced async wake signal driving GPUI UI redraws at 0% idle CPU.
#[derive(Clone)]
pub struct WakeSignal {
    pending: Arc<AtomicBool>,
    notify: Arc<tokio::sync::Notify>,
}

impl WakeSignal {
    pub fn new() -> Self {
        Self {
            pending: Arc::new(AtomicBool::new(false)),
            notify: Arc::new(tokio::sync::Notify::new()),
        }
    }

    pub fn notify(&self) {
        self.pending.store(true, Ordering::Release);
        self.notify.notify_one();
    }

    pub async fn notified(&self) {
        loop {
            if self.pending.swap(false, Ordering::AcqRel) {
                return;
            }
            self.notify.notified().await;
        }
    }
}

pub fn spawn_mirror_runtime(
    ipc_port: u16,
    initial_peer: Option<(Ipv4Addr, u16, Option<String>)>,
    wake: WakeSignal,
) -> MirrorRuntimeHandle {
    let (action_tx, mut action_rx) = tmpsc::channel::<MirrorAction>(256);
    let (event_tx, event_rx) = mpsc::channel::<UiEvent>();
    let latest_frame: Arc<Mutex<Option<(DecodedFrame, u32)>>> = Arc::new(Mutex::new(None));
    let latest_frame_bg = latest_frame.clone();
    let target_max_dim = Arc::new(AtomicU32::new(1200));
    let target_max_dim_bg = target_max_dim.clone();
    let audio_volume_bp = Arc::new(AtomicU32::new(DEFAULT_MIRROR_VOLUME_BP));
    let audio_volume_bg = audio_volume_bp.clone();
    let audio_muted = Arc::new(AtomicBool::new(false));
    let audio_muted_bg = audio_muted.clone();
    let audio_frames_decoded = Arc::new(AtomicU64::new(0));
    let audio_frames_bg = audio_frames_decoded.clone();
    let audio_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let audio_error_bg = audio_error.clone();

    let emit = {
        let tx = event_tx.clone();
        let wake = wake.clone();
        move |ev: UiEvent| {
            let _ = tx.send(ev);
            wake.notify();
        }
    };

    std::thread::Builder::new()
        .name("hyperdrop-mirror-rt".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    emit(UiEvent::MirrorError(format!("初始化异步运行时失败：{e}")));
                    return;
                }
            };
            rt.block_on(async move {
                let token = match std::env::var(PLUGIN_TOKEN_ENV) {
                    Ok(t) if !t.trim().is_empty() => t.trim().to_string(),
                    _ => {
                        emit(UiEvent::MirrorError(
                            "缺少主程序鉴权令牌（请从 HyperDrop 扩展插件页或设备列表启动）".into(),
                        ));
                        return;
                    }
                };

                let stream = match connect_and_authenticate(ipc_port, &token).await {
                    Ok((stream, devices, is_dark, accent_rgb)) => {
                        emit(UiEvent::Connected {
                            devices,
                            is_dark,
                            accent_rgb,
                        });
                        stream
                    }
                    Err(e) => {
                        emit(UiEvent::MirrorError(format!("连接 HyperDrop 后台失败：{e:#}")));
                        return;
                    }
                };

                let (read_half, mut write_half) = stream.into_split();
                let mut reader = BufReader::new(read_half);
                let mut active_session: Option<u64> = None;
                let mut active_wfd: Option<Arc<WfdControl>> = None;

                if let Some((ip, port, pkg)) = initial_peer {
                    let msg = PluginClientMsg::StartMirror {
                        peer_ip: ip,
                        peer_port: port,
                        package: pkg,
                    };
                    let _ = send_json_line(&mut write_half, &msg).await;
                }

                let mut line_buf = Vec::<u8>::with_capacity(4096);
                loop {
                    line_buf.clear();
                    tokio::select! {
                        maybe_act = action_rx.recv() => {
                            let Some(act) = maybe_act else { break; };
                            match act {
                                MirrorAction::StartMirror { peer_ip, peer_port, package } => {
                                    if let Some(ctrl) = active_wfd.take() {
                                        ctrl.stop();
                                    }
                                    if let Some(prev) = active_session.take() {
                                        let _ = send_json_line(&mut write_half, &PluginClientMsg::StopMirror { session_handle: prev }).await;
                                    }
                                    let _ = send_json_line(&mut write_half, &PluginClientMsg::StartMirror { peer_ip, peer_port, package }).await;
                                }
                                MirrorAction::StopMirror => {
                                    if let Some(ctrl) = active_wfd.take() {
                                        ctrl.stop();
                                    }
                                    if let Some(sh) = active_session.take() {
                                        let _ = send_json_line(&mut write_half, &PluginClientMsg::StopMirror { session_handle: sh }).await;
                                    }
                                }
                                MirrorAction::ListRecentApps { peer_ip, peer_port } => {
                                    let _ = send_json_line(&mut write_half, &PluginClientMsg::ListRecentApps { peer_ip, peer_port }).await;
                                }
                                MirrorAction::Mouse { action, x, y, state, scroll_delta } => {
                                    if let Some(sh) = active_session {
                                        let _ = send_json_line(&mut write_half, &PluginClientMsg::Mouse {
                                            session_handle: sh,
                                            action,
                                            x,
                                            y,
                                            state,
                                            scroll_delta,
                                        }).await;
                                    }
                                }
                                MirrorAction::Key { code, down, meta } => {
                                    if let Some(sh) = active_session {
                                        let _ = send_json_line(&mut write_half, &PluginClientMsg::Key {
                                            session_handle: sh,
                                            code,
                                            down,
                                            meta,
                                        }).await;
                                    }
                                }
                                MirrorAction::CommitText(text) => {
                                    if let Some(sh) = active_session {
                                        let _ = send_json_line(&mut write_half, &PluginClientMsg::CommitText {
                                            session_handle: sh,
                                            text,
                                        }).await;
                                    }
                                }
                                MirrorAction::SetVolume(basis_points) => {
                                    audio_volume_bg
                                        .store(basis_points.min(10_000), Ordering::Relaxed);
                                    if let Some(sh) = active_session {
                                        let _ = send_json_line(&mut write_half, &PluginClientMsg::SetVolume {
                                            session_handle: sh,
                                            basis_points,
                                        }).await;
                                    }
                                }
                                MirrorAction::RequestKeyframe => {
                                    if let Some(ref ctrl) = active_wfd {
                                        ctrl.request_keyframe();
                                    }
                                }
                                MirrorAction::Shutdown => {
                                    if let Some(ctrl) = active_wfd.take() {
                                        ctrl.stop();
                                    }
                                    if let Some(sh) = active_session.take() {
                                        let _ = send_json_line(&mut write_half, &PluginClientMsg::StopMirror { session_handle: sh }).await;
                                    }
                                    break;
                                }
                            }
                        }
                        read_res = read_bounded_line(&mut reader, &mut line_buf) => {
                            let Ok(n) = read_res else {
                                emit(UiEvent::HostShutdown);
                                break;
                            };
                            if n == 0 {
                                emit(UiEvent::HostShutdown);
                                break;
                            }
                            let Ok(text) = std::str::from_utf8(&line_buf) else {
                                continue;
                            };
                            let Ok(msg) = serde_json::from_str::<PluginHostMsg>(text.trim()) else {
                                continue;
                            };
                            match msg {
                                PluginHostMsg::DevicesUpdated { devices } => {
                                    emit(UiEvent::DevicesUpdated(devices));
                                }
                                PluginHostMsg::MirrorReady {
                                    session_handle,
                                    peer_name,
                                    config,
                                    local_ip,
                                    peer_ip,
                                    rtsp_port,
                                } => {
                                    if let Some(vol) = resolved_config_volume(
                                        config.supports_volume,
                                        config.volume_value,
                                    ) {
                                        audio_volume_bg.store(vol, Ordering::Relaxed);
                                    }
                                    audio_frames_bg.store(0, Ordering::Relaxed);
                                    *audio_error_bg.lock().unwrap_or_else(|e| e.into_inner()) =
                                        None;
                                    if let Some(ctrl) = active_wfd.take() {
                                        ctrl.stop();
                                    }
                                    active_session = Some(session_handle);
                                    let ctrl = WfdControl::new();
                                    active_wfd = Some(ctrl.clone());
                                    spawn_wfd_and_decoder(
                                        local_ip,
                                        peer_ip,
                                        rtsp_port,
                                        ctrl,
                                        latest_frame_bg.clone(),
                                        target_max_dim_bg.clone(),
                                        audio_volume_bg.clone(),
                                        audio_muted_bg.clone(),
                                        audio_frames_bg.clone(),
                                        audio_error_bg.clone(),
                                        event_tx.clone(),
                                        wake.clone(),
                                    );
                                    emit(UiEvent::MirrorReady {
                                        peer_name,
                                        config,
                                    });
                                }
                                PluginHostMsg::MirrorConfigChanged { config, .. } => {
                                    if let Some(vol) = resolved_config_volume(
                                        config.supports_volume,
                                        config.volume_value,
                                    ) {
                                        audio_volume_bg.store(vol, Ordering::Relaxed);
                                    }
                                    emit(UiEvent::MirrorConfigChanged { config });
                                }
                                PluginHostMsg::MirrorClosed { session_handle, reason } => {
                                    if active_session == Some(session_handle) {
                                        active_session = None;
                                        if let Some(ctrl) = active_wfd.take() {
                                            ctrl.stop();
                                        }
                                    }
                                    emit(UiEvent::MirrorClosed { reason });
                                }
                                PluginHostMsg::MirrorError { message, .. } => {
                                    emit(UiEvent::MirrorError(message));
                                }
                                PluginHostMsg::RecentApps { apps, .. } => {
                                    emit(UiEvent::RecentApps(apps));
                                }
                                PluginHostMsg::HostShutdown => {
                                    if let Some(ctrl) = active_wfd.take() {
                                        ctrl.stop();
                                    }
                                    emit(UiEvent::HostShutdown);
                                    break;
                                }
                                PluginHostMsg::HelloChallenge { .. }
                                | PluginHostMsg::HelloOk { .. }
                                | PluginHostMsg::HelloRejected { .. } => {}
                            }
                        }
                    }
                }
                if let Some(ctrl) = active_wfd.take() {
                    ctrl.stop();
                }
            });
        })
        .expect("spawn mirror runtime thread");

    MirrorRuntimeHandle {
        action_tx,
        event_rx,
        latest_frame,
        target_max_dim,
        audio_volume_bp,
        audio_muted,
        audio_frames_decoded,
        audio_error,
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_wfd_and_decoder(
    local_ip: Ipv4Addr,
    peer_ip: Ipv4Addr,
    rtsp_port: u16,
    control: Arc<WfdControl>,
    latest_frame: Arc<Mutex<Option<(DecodedFrame, u32)>>>,
    target_max_dim: Arc<AtomicU32>,
    audio_volume_bp: Arc<AtomicU32>,
    audio_muted: Arc<AtomicBool>,
    audio_frames_decoded: Arc<AtomicU64>,
    audio_error: Arc<Mutex<Option<String>>>,
    event_tx: mpsc::Sender<UiEvent>,
    wake: WakeSignal,
) {
    let (ts_tx, ts_rx) = mpsc::sync_channel::<TsChunk>(TS_CHANNEL_CAPACITY);
    let ctrl_net = control.clone();
    let tx_err = event_tx.clone();
    let wake_err = wake.clone();
    tokio::spawn(async move {
        if let Err(err) = run_wfd_stream(local_ip, peer_ip, rtsp_port, ts_tx, ctrl_net.clone()).await
            && !ctrl_net.is_stopped()
        {
            tracing::warn!("[wfd] stream ended with error: {err:#}");
            let _ = tx_err.send(UiEvent::MirrorError(format!("投屏视频流中断：{err:#}")));
            wake_err.notify();
        }
    });

    // Dedicated OS thread for CPU-bound H.264 + AAC decoding with VFR 20ms idle flush and burst draining.
    let _ = std::thread::Builder::new()
        .name("hyperdrop-h264-dec".into())
        .spawn(move || {
            let mut pipeline = match VideoPipeline::new() {
                Ok(p) => p,
                Err(e) => {
                    let _ = event_tx.send(UiEvent::MirrorError(format!("{e:#}")));
                    wake.notify();
                    return;
                }
            };
            let mut audio_pipeline = MirrorAudioPipeline::new(
                audio_volume_bp,
                audio_muted,
                audio_frames_decoded,
                audio_error,
            );
            let mut fps_window_start = Instant::now();
            let mut fps_frames = 0u32;
            let mut current_fps = 0u32;
            let mut pending_aus: Vec<Vec<u8>> = Vec::with_capacity(16);
            let mut pending_audio: Vec<AudioAccessUnit> = Vec::with_capacity(16);

            let mut publish_frame = |frame: DecodedFrame, decoded_count: u32| {
                fps_frames += decoded_count.max(1);
                let elapsed = fps_window_start.elapsed();
                if elapsed >= Duration::from_millis(500) {
                    current_fps =
                        ((fps_frames as f64) / elapsed.as_secs_f64()).round() as u32;
                    fps_frames = 0;
                    fps_window_start = Instant::now();
                } else if current_fps == 0 {
                    current_fps = fps_frames;
                }
                *latest_frame.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some((frame, current_fps));
                wake.notify();
            };

            loop {
                if control.is_stopped() {
                    break;
                }

                let first_chunk = if pipeline.has_pending_pes() {
                    match ts_rx.recv_timeout(VFR_IDLE_FLUSH_TIMEOUT) {
                        Ok(c) => Some(c),
                        Err(RecvTimeoutError::Timeout) => {
                            // No new packet arrived for 20ms: flush the final VFR frame immediately!
                            let max_dim = target_max_dim.load(Ordering::Relaxed);
                            let res = pipeline.flush_pending(max_dim);
                            if res.need_keyframe {
                                control.request_keyframe_auto();
                            }
                            if let Some(frame) = res.frame {
                                publish_frame(frame, res.decoded_count);
                            }
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                } else {
                    match ts_rx.recv() {
                        Ok(c) => Some(c),
                        Err(_) => break,
                    }
                };

                let Some(chunk) = first_chunk else {
                    continue;
                };
                if control.is_stopped() {
                    break;
                }

                pending_aus.clear();
                pending_audio.clear();
                if chunk.discontinuity {
                    audio_pipeline.reset_stream_sync();
                }
                let mut had_discontinuity = pipeline.push_ts_chunk(
                    &chunk.data,
                    chunk.discontinuity,
                    &mut pending_aus,
                    &mut pending_audio,
                );

                // Drain all already-queued chunks so OpenH264 advances reference frames and
                // we only run BGRA conversion + GPU upload once for the latest picture.
                for _ in 0..MAX_DRAIN_CHUNKS_PER_BATCH {
                    match ts_rx.try_recv() {
                        Ok(next) => {
                            if next.discontinuity {
                                audio_pipeline.reset_stream_sync();
                            }
                            if pipeline.push_ts_chunk(
                                &next.data,
                                next.discontinuity,
                                &mut pending_aus,
                                &mut pending_audio,
                            ) {
                                had_discontinuity = true;
                            }
                        }
                        Err(_) => break,
                    }
                }

                for au in &pending_audio {
                    audio_pipeline.push_unit(au);
                }

                if had_discontinuity {
                    control.request_keyframe_auto();
                }

                if !pending_aus.is_empty() {
                    let max_dim = target_max_dim.load(Ordering::Relaxed);
                    let res = pipeline.decode_access_units(&pending_aus, max_dim);
                    if res.need_keyframe {
                        control.request_keyframe_auto();
                    }
                    if let Some(frame) = res.frame {
                        publish_frame(frame, res.decoded_count);
                    }
                }
            }
        });
}

async fn connect_and_authenticate(
    port: u16,
    token: &str,
) -> Result<(TcpStream, Vec<PluginDeviceInfo>, bool, u32)> {
    let mut stream = tokio::time::timeout(
        Duration::from_secs(4),
        TcpStream::connect((Ipv4Addr::LOCALHOST, port)),
    )
    .await
    .context("连接本地插件 IPC 超时")??;
    let _ = stream.set_nodelay(true);

    let init = PluginClientMsg::HelloInit {
        protocol_version: PLUGIN_PROTOCOL_VERSION,
        plugin_id: MIRROR_PLUGIN_ID.to_string(),
        plugin_version: env!("CARGO_PKG_VERSION").to_string(),
    };
    send_json_line(&mut stream, &init).await?;

    let mut reader = BufReader::new(stream);
    let mut line = Vec::with_capacity(512);
    let n = tokio::time::timeout(Duration::from_secs(4), read_bounded_line(&mut reader, &mut line))
        .await
        .context("等待主程序认证挑战超时")??;
    if n == 0 {
        bail!("主程序关闭了认证连接");
    }
    let challenge: PluginHostMsg = serde_json::from_slice(&line).context("解析认证挑战失败")?;
    let nonce = match challenge {
        PluginHostMsg::HelloChallenge {
            protocol_version,
            nonce,
            ..
        } => {
            if protocol_version != PLUGIN_PROTOCOL_VERSION {
                bail!(
                    "插件协议版本不匹配（主机 v{protocol_version}，插件 v{PLUGIN_PROTOCOL_VERSION}）"
                );
            }
            nonce
        }
        PluginHostMsg::HelloRejected { reason } => bail!("主程序拒绝连接：{reason}"),
        _ => bail!("收到意外的主程序握手响应"),
    };

    let mut stream = reader.into_inner();
    let response = compute_auth_response(token, &nonce);
    send_json_line(&mut stream, &PluginClientMsg::HelloAuth { response }).await?;

    let mut reader = BufReader::new(stream);
    line.clear();
    let n = tokio::time::timeout(Duration::from_secs(4), read_bounded_line(&mut reader, &mut line))
        .await
        .context("等待主程序鉴权结果超时")??;
    if n == 0 {
        bail!("主程序拒绝鉴权并关闭连接");
    }
    let ack: PluginHostMsg = serde_json::from_slice(&line).context("解析鉴权结果失败")?;
    match ack {
        PluginHostMsg::HelloOk {
            devices,
            is_dark,
            accent_rgb,
        } => Ok((reader.into_inner(), devices, is_dark, accent_rgb)),
        PluginHostMsg::HelloRejected { reason } => Err(anyhow!("插件鉴权被拒绝：{reason}")),
        _ => bail!("主程序返回了未知鉴权结果"),
    }
}

async fn send_json_line<W: AsyncWriteExt + Unpin, T: serde::Serialize>(
    w: &mut W,
    val: &T,
) -> Result<()> {
    let mut bytes = serde_json::to_vec(val)?;
    bytes.push(b'\n');
    w.write_all(&bytes).await?;
    w.flush().await?;
    Ok(())
}

async fn read_bounded_line<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
) -> Result<usize> {
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(total);
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if total + take > MAX_PLUGIN_IPC_LINE_BYTES {
                bail!("IPC line exceeded safety limit");
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(total + take);
        }
        let len = available.len();
        if total + len > MAX_PLUGIN_IPC_LINE_BYTES {
            bail!("IPC line exceeded safety limit");
        }
        buf.extend_from_slice(available);
        reader.consume(len);
        total += len;
    }
}
