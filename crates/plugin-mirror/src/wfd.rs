//! Pure-Rust Wi-Fi Display (WFD) RTSP/RTP client for Xiaomi Mirror video streams.
//! Handles M1-M7 RTSP negotiation, batched non-blocking UDP draining, RTP sequence gap
//! IDR recovery, RTCP RR keepalive, and graceful TEARDOWN on stop.
use anyhow::{Context, Result, ensure};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{SyncSender, TrySendError},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpStream, UdpSocket},
    sync::Notify,
};

const MAX_RTSP_HEADER_BYTES: usize = 64 * 1024;
const MAX_RTSP_BODY_BYTES: usize = 1024 * 1024;
const AUTO_IDR_COOLDOWN: Duration = Duration::from_millis(350);
const RTP_RECV_BUF_BYTES: usize = 8 * 1024 * 1024;
const MAX_UDP_BATCH_PACKETS: usize = 64;
const MAX_COALESCED_TS_BYTES: usize = 32 * 1024;

pub struct TsChunk {
    pub data: Vec<u8>,
    pub discontinuity: bool,
}

pub struct WfdControl {
    stopped: AtomicBool,
    stop_notify: Notify,
    keyframe_requested: AtomicBool,
    keyframe_notify: Notify,
    last_auto_idr: Mutex<Option<Instant>>,
}

impl WfdControl {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            stopped: AtomicBool::new(false),
            stop_notify: Notify::new(),
            keyframe_requested: AtomicBool::new(false),
            keyframe_notify: Notify::new(),
            last_auto_idr: Mutex::new(None),
        })
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        self.stop_notify.notify_waiters();
    }

    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// Manual keyframe request (e.g. user clicked "刷新") — always sends immediately.
    pub fn request_keyframe(&self) {
        *self.last_auto_idr.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        self.keyframe_requested.store(true, Ordering::Release);
        self.keyframe_notify.notify_one();
    }

    /// Automatic recovery keyframe request on RTP gap, TS discontinuity, or decoder error
    /// (cooldown-throttled to avoid spamming RTSP SET_PARAMETER).
    pub fn request_keyframe_auto(&self) {
        let mut last = self.last_auto_idr.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|t| t.elapsed() < AUTO_IDR_COOLDOWN) {
            return;
        }
        *last = Some(Instant::now());
        drop(last);
        self.keyframe_requested.store(true, Ordering::Release);
        self.keyframe_notify.notify_one();
    }

    async fn wait_stopped(&self) {
        if self.is_stopped() {
            return;
        }
        self.stop_notify.notified().await;
    }
}

struct RtspMessage {
    start: String,
    headers: BTreeMap<String, String>,
    body: String,
}

fn parse_rtsp(buffer: &mut Vec<u8>) -> Result<Option<RtspMessage>> {
    let Some(head) = buffer.windows(4).position(|b| b == b"\r\n\r\n") else {
        ensure!(
            buffer.len() <= MAX_RTSP_HEADER_BYTES,
            "RTSP header exceeds 64 KiB limit"
        );
        return Ok(None);
    };
    ensure!(head <= MAX_RTSP_HEADER_BYTES, "RTSP header too large");
    let text = std::str::from_utf8(&buffer[..head])?;
    let mut lines = text.split("\r\n");
    let start = lines.next().unwrap_or("").to_string();
    let headers: BTreeMap<_, _> = lines
        .filter_map(|line| {
            line.split_once(':')
                .map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_owned()))
        })
        .collect();
    let length = headers
        .get("content-length")
        .map(|v| v.parse::<usize>())
        .transpose()?
        .unwrap_or(0);
    ensure!(length <= MAX_RTSP_BODY_BYTES, "RTSP body too large");
    let end = head.saturating_add(4).saturating_add(length);
    if buffer.len() < end {
        return Ok(None);
    }
    let body = String::from_utf8_lossy(&buffer[head + 4..end]).into_owned();
    buffer.drain(..end);
    Ok(Some(RtspMessage {
        start,
        headers,
        body,
    }))
}

async fn rtsp_send(
    socket: &mut TcpStream,
    start: &str,
    headers: &[(&str, String)],
    body: &str,
) -> Result<()> {
    let mut msg = format!("{start}\r\n");
    for (k, v) in headers {
        msg.push_str(&format!("{k}: {v}\r\n"));
    }
    if !body.is_empty() {
        msg.push_str("Content-Type: text/parameters\r\n");
    }
    msg.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
    socket.write_all(msg.as_bytes()).await?;
    Ok(())
}

async fn rtsp_ok(
    socket: &mut TcpStream,
    cseq: String,
    extra: &[(&str, String)],
    body: &str,
) -> Result<()> {
    let mut headers = Vec::with_capacity(extra.len() + 1);
    headers.push(("CSeq", cseq));
    headers.extend_from_slice(extra);
    rtsp_send(socket, "RTSP/1.0 200 OK", &headers, body).await
}

async fn rtsp_request(
    socket: &mut TcpStream,
    sequence: &mut u32,
    sent: &mut BTreeMap<u32, String>,
    method: &str,
    url: &str,
    extra: Vec<(&str, String)>,
) -> Result<()> {
    *sequence += 1;
    sent.insert(*sequence, method.into());
    let mut headers = vec![("CSeq", sequence.to_string())];
    headers.extend(extra);
    rtsp_send(socket, &format!("{method} {url} RTSP/1.0"), &headers, "").await
}

fn wfd_capabilities(rtp_port: u16) -> BTreeMap<&'static str, String> {
    BTreeMap::from([
        ("wfd_audio_codecs", "AAC 00000001 00".to_string()),
        ("wfd_audio_codecs_v2", "0 2 0 0".into()),
        (
            "wfd_video_formats",
            "28 00 03 1f 00000020 00000000 00000000 00 0000 0000 00 none none".into(),
        ),
        (
            "wfd_client_rtp_ports",
            format!("RTP/AVP/UDP;unicast {rtp_port} 0 mode=play"),
        ),
        ("wfd_content_protection", "none".into()),
        ("wfd_display_edid", "none".into()),
        ("wfd_coupled_sink", "00 none".into()),
        ("wfd_connector_type", "05".into()),
        ("wfd_uibc_capability", "none".into()),
        ("wfd_uibc_setting", "disable".into()),
        ("wfd_standby_resume_capability", "none".into()),
        ("wfd_3d_video_formats", "none".into()),
    ])
}

fn rtp_payload(packet: &[u8]) -> Result<&[u8]> {
    ensure!(
        packet.len() >= 12 && packet[0] >> 6 == 2,
        "invalid RTP header"
    );
    let mut offset = 12 + (packet[0] & 15) as usize * 4;
    if packet[0] & 16 != 0 {
        ensure!(packet.len() >= offset + 4, "truncated RTP extension");
        offset += 4 + u16::from_be_bytes([packet[offset + 2], packet[offset + 3]]) as usize * 4;
    }
    let padding = if packet[0] & 32 != 0 {
        *packet.last().unwrap() as usize
    } else {
        0
    };
    ensure!(offset + padding <= packet.len(), "invalid RTP payload");
    Ok(&packet[offset..packet.len() - padding])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RtpOrder {
    InOrder,
    Gap(u64),
    LateOrDuplicate,
}

#[derive(Default)]
struct RtpSequence {
    source: Option<(u32, u16)>,
}

impl RtpSequence {
    fn observe(&mut self, packet: &[u8]) -> RtpOrder {
        let ssrc = u32::from_be_bytes(packet[8..12].try_into().unwrap());
        let seq = u16::from_be_bytes([packet[2], packet[3]]);
        if let Some((prev_ssrc, next)) = self.source
            && prev_ssrc == ssrc
        {
            let gap = seq.wrapping_sub(next);
            if gap == 0 {
                self.source = Some((ssrc, seq.wrapping_add(1)));
                return RtpOrder::InOrder;
            }
            if gap >= 0x8000 {
                return RtpOrder::LateOrDuplicate;
            }
            self.source = Some((ssrc, seq.wrapping_add(1)));
            return RtpOrder::Gap(u64::from(gap));
        }
        self.source = Some((ssrc, seq.wrapping_add(1)));
        RtpOrder::InOrder
    }
}

async fn connect_tcp_bound(
    local_ip: Ipv4Addr,
    peer_ip: Ipv4Addr,
    port: u16,
    timeout: Duration,
) -> Result<TcpStream> {
    let connect_fut = async {
        let sock = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
        sock.set_nonblocking(true)?;
        if !local_ip.is_unspecified() && !peer_ip.is_loopback() {
            let _ = sock.bind(&SocketAddr::V4(SocketAddrV4::new(local_ip, 0)).into());
        }
        let target = SocketAddr::V4(SocketAddrV4::new(peer_ip, port));
        match sock.connect(&target.into()) {
            Ok(()) => {}
            Err(err)
                if err.kind() == std::io::ErrorKind::WouldBlock
                    || err.raw_os_error() == Some(115) // EINPROGRESS Linux
                    || err.raw_os_error() == Some(10035) // WSAEWOULDBLOCK Windows
                => {}
            Err(err) => return Err(anyhow::Error::from(err)),
        }
        let std_stream: std::net::TcpStream = sock.into();
        let stream = TcpStream::from_std(std_stream)?;
        stream.writable().await?;
        if let Some(err) = stream.take_error()? {
            return Err(anyhow::Error::from(err));
        }
        let _ = stream.set_nodelay(true);
        Ok::<TcpStream, anyhow::Error>(stream)
    };
    tokio::time::timeout(timeout, connect_fut)
        .await
        .context("连接手机 RTSP 媒体端口超时")?
}

async fn bind_rtp_rtcp_pair() -> Result<(UdpSocket, UdpSocket, u16)> {
    let mut last_err = None;
    for _ in 0..32 {
        let first = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
        let p = first.local_addr()?.port();
        let pair = if p.is_multiple_of(2) {
            let Some(odd) = p.checked_add(1) else {
                continue;
            };
            UdpSocket::bind((Ipv4Addr::UNSPECIFIED, odd))
                .await
                .map(|rtcp| (first, rtcp, p))
        } else if p > 1024 {
            let even = p - 1;
            UdpSocket::bind((Ipv4Addr::UNSPECIFIED, even))
                .await
                .map(|rtp| (rtp, first, even))
        } else {
            continue;
        };
        match pair {
            Ok((rtp, rtcp, rtp_port)) => {
                let _ = socket2::SockRef::from(&rtp).set_recv_buffer_size(RTP_RECV_BUF_BYTES);
                return Ok((rtp, rtcp, rtp_port));
            }
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err
        .map(anyhow::Error::from)
        .unwrap_or_else(|| anyhow::anyhow!("无法绑定相邻 RTP/RTCP UDP 端口对")))
}

fn push_chunk(
    ts_tx: &SyncSender<TsChunk>,
    control: &WfdControl,
    data: &mut Vec<u8>,
    discontinuity: &mut bool,
    pending_discontinuity: &mut bool,
) -> bool {
    if data.is_empty() && !*discontinuity {
        return true;
    }
    let chunk = TsChunk {
        data: std::mem::take(data),
        discontinuity: *discontinuity || *pending_discontinuity,
    };
    *discontinuity = false;
    *pending_discontinuity = false;
    match ts_tx.try_send(chunk) {
        Ok(()) => true,
        Err(TrySendError::Full(_)) => {
            *pending_discontinuity = true;
            control.request_keyframe_auto();
            true
        }
        Err(TrySendError::Disconnected(_)) => false,
    }
}

/// Connect to the phone's WFD RTSP server and pump coalesced MPEG-TS chunks into `ts_tx`.
pub async fn run_wfd_stream(
    local_ip: Ipv4Addr,
    peer_ip: Ipv4Addr,
    rtsp_port: u16,
    ts_tx: SyncSender<TsChunk>,
    control: Arc<WfdControl>,
) -> Result<()> {
    let mut socket =
        connect_tcp_bound(local_ip, peer_ip, rtsp_port, Duration::from_secs(6)).await?;
    let (rtp, rtcp, rtp_port) = bind_rtp_rtcp_pair().await?;
    let rtcp_port = rtcp.local_addr()?.port();
    tracing::info!("[wfd] connected RTSP={peer_ip}:{rtsp_port} local={local_ip} RTP={rtp_port}");

    let caps = wfd_capabilities(rtp_port);
    let mut url = format!("rtsp://{peer_ip}:{rtsp_port}/wfd1.0/streamid=0");
    let mut sequence = 0u32;
    let mut sent = BTreeMap::<u32, String>::new();
    let mut session: Option<String> = None;
    let mut options_sent = false;
    let mut setup_sent = false;
    let mut rtp_seq = RtpSequence::default();
    let mut pending_discontinuity = false;

    let mut buffer = Vec::new();
    let mut tcp_buf = vec![0u8; 65536];
    let mut udp_buf = vec![0u8; 65536];
    let mut rtcp_buf = vec![0u8; 2048];
    let mut batch_ts = Vec::<u8>::with_capacity(MAX_COALESCED_TS_BYTES);

    let result = async {
        loop {
            if control.is_stopped() {
                break;
            }
            if let Some(ref sess) = session
                && control.keyframe_requested.swap(false, Ordering::AcqRel)
            {
                sequence += 1;
                sent.insert(sequence, "SET_PARAMETER".to_string());
                rtsp_send(
                    &mut socket,
                    &format!("SET_PARAMETER {url} RTSP/1.0"),
                    &[("CSeq", sequence.to_string()), ("Session", sess.clone())],
                    "wfd_idr_request\r\n",
                )
                .await?;
            }

            tokio::select! {
                _ = control.wait_stopped() => break,
                _ = control.keyframe_notify.notified() => continue,
                n = socket.read(&mut tcp_buf) => {
                    let n = n?;
                    if n == 0 {
                        tracing::info!("[wfd] phone closed RTSP connection");
                        break;
                    }
                    buffer.extend_from_slice(&tcp_buf[..n]);
                }
                pkt = rtp.recv_from(&mut udp_buf) => {
                    let Ok((first_n, first_sender)) = pkt else { continue; };
                    batch_ts.clear();
                    let mut batch_disc = false;
                    let mut receiver_alive = true;

                    let mut process_packet = |len: usize, sender: SocketAddr, buf: &[u8], batch: &mut Vec<u8>, disc: &mut bool, pend: &mut bool| -> bool {
                        if sender.ip() != IpAddr::V4(peer_ip) {
                            return true;
                        }
                        let Ok(payload) = rtp_payload(&buf[..len]) else {
                            return true;
                        };
                        match rtp_seq.observe(&buf[..len]) {
                            RtpOrder::LateOrDuplicate => return true,
                            RtpOrder::Gap(_) => {
                                // Flush pre-gap data cleanly, then mark discontinuity and request IDR.
                                if !batch.is_empty() && !push_chunk(&ts_tx, &control, batch, disc, pend) {
                                    return false;
                                }
                                *disc = true;
                                control.request_keyframe_auto();
                            }
                            RtpOrder::InOrder => {}
                        }
                        if payload.first() == Some(&0x47) && payload.len().is_multiple_of(188) {
                            if batch.len() + payload.len() > MAX_COALESCED_TS_BYTES
                                && !push_chunk(&ts_tx, &control, batch, disc, pend)
                            {
                                return false;
                            }
                            batch.extend_from_slice(payload);
                        }
                        true
                    };

                    if !process_packet(first_n, first_sender, &udp_buf, &mut batch_ts, &mut batch_disc, &mut pending_discontinuity) {
                        break;
                    }

                    // Drain any additional datagrams already queued in the kernel UDP buffer
                    // so bursty high-resolution frames are delivered with minimal scheduler overhead.
                    for _ in 1..MAX_UDP_BATCH_PACKETS {
                        match rtp.try_recv_from(&mut udp_buf) {
                            Ok((n, sender)) => {
                                if !process_packet(n, sender, &udp_buf, &mut batch_ts, &mut batch_disc, &mut pending_discontinuity) {
                                    receiver_alive = false;
                                    break;
                                }
                            }
                            Err(_) => break,
                        }
                    }

                    if !receiver_alive
                        || !push_chunk(&ts_tx, &control, &mut batch_ts, &mut batch_disc, &mut pending_discontinuity)
                    {
                        break;
                    }
                }
                pkt = rtcp.recv_from(&mut rtcp_buf) => {
                    let Ok((_, sender)) = pkt else { continue; };
                    if sender.ip() == IpAddr::V4(peer_ip) {
                        let _ = rtcp.send_to(&[0x80, 201, 0, 1, 0x58, 0x43, 0x4c, 0x42], sender).await;
                    }
                }
            }

            while let Some(msg) = parse_rtsp(&mut buffer)? {
                if msg.start.starts_with("RTSP/") {
                    let status = msg.start.split_whitespace().nth(1).unwrap_or("");
                    let cseq = msg
                        .headers
                        .get("cseq")
                        .and_then(|v| v.parse::<u32>().ok())
                        .unwrap_or(0);
                    let method = sent.remove(&cseq);
                    if method.as_deref() == Some("SET_PARAMETER") {
                        continue;
                    }
                    ensure!(status == "200", "RTSP rejected: {}", msg.start);
                    match method.as_deref() {
                        Some("SETUP") => {
                            let sess = msg
                                .headers
                                .get("session")
                                .context("RTSP SETUP omitted Session")?
                                .split(';')
                                .next()
                                .unwrap_or("")
                                .to_string();
                            session = Some(sess.clone());
                            rtsp_request(
                                &mut socket,
                                &mut sequence,
                                &mut sent,
                                "PLAY",
                                &url,
                                vec![("Session", sess)],
                            )
                            .await?;
                        }
                        Some("PLAY") => {
                            tracing::info!("[wfd] RTSP PLAY active; requesting initial IDR");
                            control.request_keyframe();
                        }
                        _ => {}
                    }
                    continue;
                }

                let method = msg.start.split_whitespace().next().unwrap_or("");
                let cseq = msg
                    .headers
                    .get("cseq")
                    .cloned()
                    .unwrap_or_else(|| "0".into());
                match method {
                    "OPTIONS" => {
                        rtsp_ok(
                            &mut socket,
                            cseq,
                            &[(
                                "Public",
                                "org.wfa.wfd1.0, OPTIONS, GET_PARAMETER, SET_PARAMETER".into(),
                            )],
                            "",
                        )
                        .await?;
                        if !options_sent {
                            rtsp_request(
                                &mut socket,
                                &mut sequence,
                                &mut sent,
                                "OPTIONS",
                                "*",
                                vec![("Require", "org.wfa.wfd1.0".into())],
                            )
                            .await?;
                            options_sent = true;
                        }
                    }
                    "GET_PARAMETER" => {
                        let mut body = String::new();
                        for line in msg.body.lines() {
                            let name = line.split(':').next().unwrap_or("").trim();
                            if let Some(value) = caps.get(name) {
                                body.push_str(&format!("{name}: {value}\r\n"));
                            }
                        }
                        rtsp_ok(&mut socket, cseq, &[], &body).await?;
                    }
                    "SET_PARAMETER" => {
                        let values: BTreeMap<_, _> = msg
                            .body
                            .lines()
                            .filter_map(|l| l.split_once(':').map(|(k, v)| (k.trim(), v.trim())))
                            .collect();
                        if let Some(audio_fmt) = values
                            .get("wfd_audio_codecs")
                            .or_else(|| values.get("wfd_audio_codecs_v2"))
                        {
                            tracing::info!("[wfd] peer selected audio format: {audio_fmt}");
                        }
                        if let Some(video_fmt) = values.get("wfd_video_formats") {
                            tracing::info!("[wfd] peer selected video format: {video_fmt}");
                        }
                        if let Some(value) = values.get("wfd_presentation_URL")
                            && let Some(first) = value.split_whitespace().next()
                        {
                            url = first.to_string();
                        }
                        rtsp_ok(&mut socket, cseq, &[], "").await?;
                        if values.get("wfd_trigger_method") == Some(&"SETUP") && !setup_sent {
                            rtsp_request(
                                &mut socket,
                                &mut sequence,
                                &mut sent,
                                "SETUP",
                                &url,
                                vec![(
                                    "Transport",
                                    format!(
                                        "RTP/AVP/UDP;unicast;client_port={rtp_port}-{rtcp_port}"
                                    ),
                                )],
                            )
                            .await?;
                            setup_sent = true;
                        }
                    }
                    _ => {
                        rtsp_ok(&mut socket, cseq, &[], "").await?;
                    }
                }
            }
        }
        Ok::<(), anyhow::Error>(())
    }
    .await;

    if let Some(sess) = session {
        let _ = tokio::time::timeout(Duration::from_secs(1), async {
            if rtsp_request(
                &mut socket,
                &mut sequence,
                &mut sent,
                "TEARDOWN",
                &url,
                vec![("Session", sess)],
            )
            .await
            .is_ok()
            {
                let _ = socket.read(&mut tcp_buf).await;
            }
        })
        .await;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_rtsp_handles_partial_and_complete_messages() {
        let mut buf = b"RTSP/1.0 200 OK\r\nCSeq: 2\r\nContent-Length: 4\r\n\r\nab".to_vec();
        assert!(parse_rtsp(&mut buf).unwrap().is_none());
        buf.extend_from_slice(b"cd");
        let msg = parse_rtsp(&mut buf).unwrap().unwrap();
        assert_eq!(msg.start, "RTSP/1.0 200 OK");
        assert_eq!(msg.body, "abcd");
        assert!(buf.is_empty());
    }

    #[test]
    fn rtp_payload_strips_header_and_extension() {
        let mut pkt = vec![0x80, 33, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1];
        pkt.extend_from_slice(&[0x47, 0x40, 0x00, 0x10]);
        assert_eq!(rtp_payload(&pkt).unwrap(), &[0x47, 0x40, 0x00, 0x10]);
    }

    #[test]
    fn rtp_sequence_classifies_in_order_gap_and_late_packets() {
        let mk = |seq: u16| -> [u8; 12] {
            let mut p = [0u8; 12];
            p[0] = 0x80;
            p[2] = (seq >> 8) as u8;
            p[3] = (seq & 0xFF) as u8;
            p[11] = 7; // ssrc
            p
        };
        let mut tracker = RtpSequence::default();
        assert_eq!(tracker.observe(&mk(100)), RtpOrder::InOrder);
        assert_eq!(tracker.observe(&mk(101)), RtpOrder::InOrder);
        assert_eq!(tracker.observe(&mk(103)), RtpOrder::Gap(1));
        assert_eq!(tracker.observe(&mk(102)), RtpOrder::LateOrDuplicate);
        assert_eq!(tracker.observe(&mk(103)), RtpOrder::LateOrDuplicate);
        assert_eq!(tracker.observe(&mk(104)), RtpOrder::InOrder);
    }
}
