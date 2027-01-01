//! Pure-Rust WFD mirror audio decoding (ADTS AAC-LC via `symphonia` + WFD LPCM) and
//! shared-mode Windows WASAPI 48 kHz stereo playback with smooth perceptual gain ramping.
//! Zero external FFmpeg DLLs.
use crate::ts_demux::{AudioAccessUnit, AudioCodec};
use anyhow::{Context, Result};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
};
use symphonia::{
    core::{
        audio::{AudioBufferRef, Signal},
        codecs::{CODEC_TYPE_AAC, CodecParameters, Decoder, DecoderOptions},
        formats::Packet,
    },
    default::codecs::AacDecoder,
};

pub const MEDIA_AUDIO_RATE: u32 = 48_000;
/// Default local PC mirror playback gain (80% -> ~-4 dB on quadratic loudness curve).
pub const DEFAULT_MIRROR_VOLUME_BP: u32 = 8_000;
const GAIN_RAMP_FRAMES: usize = 64;
const ADTS_SAMPLE_RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

/// Resolve whether a phone `ScreenConfiguration` update carries an authoritative non-zero volume.
///
/// Full-screen desktop mirroring on HyperOS leaves `supports_volume = false, volume_value = 0`;
/// treating that default `0` as a PC playback gain would silence all mirror audio.
pub fn resolved_config_volume(supports_volume: bool, volume_value: i32) -> Option<u32> {
    if supports_volume && volume_value > 0 {
        Some((volume_value as u32).min(10_000))
    } else {
        None
    }
}

/// Map HyperOS mirror volume basis points (`0..=10_000`) + mute state to a perceptual amplitude
/// multiplier (`0.0..=1.0`) using a quadratic taper (matches Android/HyperClix loudness curve).
pub fn gain_basis_to_scale(volume_bp: u32, muted: bool) -> f64 {
    if muted || volume_bp == 0 {
        return 0.0;
    }
    let norm = f64::from(volume_bp.min(10_000)) / 10_000.0;
    norm * norm
}

/// Apply a click-free linear gain ramp across interleaved stereo S16 samples.
pub fn apply_gain_ramp(samples: &mut [i16], current_scale: &mut f64, target_scale: f64) {
    let start_scale = *current_scale;
    let delta = target_scale - start_scale;
    if delta.abs() < 1e-6 {
        *current_scale = target_scale;
        if target_scale <= 0.0 {
            samples.fill(0);
        } else if target_scale < 1.0 {
            for sample in samples {
                *sample = (f64::from(*sample) * target_scale)
                    .round()
                    .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
            }
        }
        return;
    }
    let total_frames = samples.len() / 2;
    let ramp_frames = total_frames.min(GAIN_RAMP_FRAMES).max(1);
    for frame in 0..total_frames {
        let scale = if frame < ramp_frames {
            start_scale + delta * ((frame + 1) as f64 / ramp_frames as f64)
        } else {
            target_scale
        };
        let idx = frame * 2;
        samples[idx] = (f64::from(samples[idx]) * scale)
            .round()
            .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
        samples[idx + 1] = (f64::from(samples[idx + 1]) * scale)
            .round()
            .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
    }
    *current_scale = target_scale;
}

type SharedRing = Arc<Mutex<PlaybackRing>>;

/// Bounded stereo S16LE playback ring buffer: prebuffers 40 ms and drops oldest samples above 160 ms
/// so mirror audio never accumulates lag after transient CPU/Wi-Fi stalls.
struct PlaybackRing {
    samples: VecDeque<i16>,
    channels: usize,
    prebuffer_samples: usize,
    max_samples: usize,
    primed: bool,
}

impl PlaybackRing {
    fn new(channels: usize, prebuffer_samples: usize, max_samples: usize) -> Self {
        Self {
            samples: VecDeque::with_capacity(max_samples),
            channels,
            prebuffer_samples,
            max_samples,
            primed: false,
        }
    }

    fn push(&mut self, incoming: &[i16]) -> bool {
        let aligned = (incoming.len() / self.channels) * self.channels;
        if aligned == 0 {
            return false;
        }
        let keep = aligned.min(self.max_samples);
        let drop_count = (self.samples.len() + keep).saturating_sub(self.max_samples);
        if drop_count > 0 {
            self.samples.drain(..drop_count);
        }
        self.samples
            .extend(incoming[aligned - keep..aligned].iter().copied());
        self.primed |= self.samples.len() >= self.prebuffer_samples;
        drop_count != 0 || keep < aligned
    }

    #[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
    fn drain_into_bytes(&mut self, dst: &mut [u8], max_samples: usize) -> usize {
        let count = ((dst.len() / 2).min(max_samples) / self.channels) * self.channels;
        let avail = if self.primed {
            self.samples.len().min(count)
        } else {
            0
        };
        for (pair, sample) in dst
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(self.samples.drain(..avail))
        {
            *pair = sample.to_le_bytes();
        }
        if avail < count {
            dst[avail * 2..count * 2].fill(0);
            self.primed = false;
        }
        count * 2
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AdtsHeader {
    sample_rate: u32,
    channels: u8,
    header_len: usize,
    frame_len: usize,
}

fn parse_adts_header(buf: &[u8]) -> Option<AdtsHeader> {
    if buf.len() < 7 {
        return None;
    }
    // 12-bit syncword 0xFFF + 2-bit layer MUST be 00 (ID bit 3 and protection_absent bit 0 may vary).
    if buf[0] != 0xFF || (buf[1] & 0xF6) != 0xF0 {
        return None;
    }
    let protection_absent = (buf[1] & 0x01) != 0;
    let header_len = if protection_absent { 7 } else { 9 };
    let sr_idx = ((buf[2] >> 2) & 0x0F) as usize;
    let sample_rate = *ADTS_SAMPLE_RATES.get(sr_idx)?;
    let channels = ((buf[2] & 0x01) << 2) | ((buf[3] >> 6) & 0x03);
    if channels == 0 || channels > 2 {
        return None;
    }
    let frame_len = (((buf[3] & 0x03) as usize) << 11)
        | ((buf[4] as usize) << 3)
        | (((buf[5] >> 5) as usize) & 0x07);
    if frame_len <= header_len {
        return None;
    }
    Some(AdtsHeader {
        sample_rate,
        channels,
        header_len,
        frame_len,
    })
}

/// Extract all complete ADTS frames from `carry + incoming`, keeping any incomplete trailing bytes
/// in `carry` for the next audio PES packet.
fn extract_adts_frames(carry: &mut Vec<u8>, incoming: &[u8]) -> Vec<(AdtsHeader, Vec<u8>)> {
    let mut frames = Vec::new();
    carry.extend_from_slice(incoming);
    if carry.len() > 128 * 1024 {
        carry.clear();
        return frames;
    }

    let mut offset = 0usize;
    while offset + 7 <= carry.len() {
        if carry[offset] != 0xFF || (carry[offset + 1] & 0xF6) != 0xF0 {
            offset += 1;
            continue;
        }
        let Some(hdr) = parse_adts_header(&carry[offset..]) else {
            offset += 1;
            continue;
        };
        if offset + hdr.frame_len > carry.len() {
            // Incomplete frame at end of buffer — wait for next PES packet.
            break;
        }
        frames.push((
            hdr,
            carry[offset + hdr.header_len..offset + hdr.frame_len].to_vec(),
        ));
        offset += hdr.frame_len;
    }

    if offset > 0 {
        carry.drain(..offset);
    }
    frames
}

/// Decode Wi-Fi Display LPCM (4-byte subheader starting with 0xA0 + big-endian S16 stereo PCM).
fn decode_wfd_lpcm(payload: &[u8], out: &mut Vec<i16>) {
    let pcm_bytes = if payload.len() >= 4 && payload[0] == 0xA0 {
        &payload[4..]
    } else {
        payload
    };
    let pairs = pcm_bytes.len() / 2;
    out.clear();
    out.reserve(pairs);
    for chunk in pcm_bytes.chunks_exact(2) {
        out.push(i16::from_be_bytes([chunk[0], chunk[1]]));
    }
}

/// Simple stateful linear resampler from arbitrary input rate (e.g. 44.1 kHz) to 48 kHz stereo.
struct LinearResampler {
    in_rate: u32,
    phase: f64,
    prev_l: f32,
    prev_r: f32,
}

impl LinearResampler {
    fn new(in_rate: u32) -> Self {
        Self {
            in_rate: in_rate.max(1),
            phase: 0.0,
            prev_l: 0.0,
            prev_r: 0.0,
        }
    }

    fn resample_stereo(&mut self, input: &[i16], out: &mut Vec<i16>) {
        out.clear();
        let in_frames = input.len() / 2;
        if in_frames == 0 {
            return;
        }
        if self.in_rate == MEDIA_AUDIO_RATE {
            out.extend_from_slice(&input[..in_frames * 2]);
            return;
        }
        let step = f64::from(self.in_rate) / f64::from(MEDIA_AUDIO_RATE);
        let est = ((in_frames as f64) / step).ceil() as usize + 4;
        out.reserve(est * 2);

        while self.phase < in_frames as f64 {
            let idx = self.phase.floor() as isize;
            let frac = (self.phase - idx as f64) as f32;
            let (l0, r0) = if idx < 0 {
                (self.prev_l, self.prev_r)
            } else {
                let i = idx as usize;
                (f32::from(input[i * 2]), f32::from(input[i * 2 + 1]))
            };
            let next_i = (idx + 1).clamp(0, (in_frames - 1) as isize) as usize;
            let (l1, r1) = (
                f32::from(input[next_i * 2]),
                f32::from(input[next_i * 2 + 1]),
            );
            let l = (l0 + (l1 - l0) * frac)
                .round()
                .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
            let r = (r0 + (r1 - r0) * frac)
                .round()
                .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
            out.push(l);
            out.push(r);
            self.phase += step;
        }
        self.phase -= in_frames as f64;
        self.prev_l = f32::from(input[(in_frames - 1) * 2]);
        self.prev_r = f32::from(input[(in_frames - 1) * 2 + 1]);
    }
}

pub struct MirrorAudioPipeline {
    decoder: Option<((u32, u8), AacDecoder)>,
    resampler: Option<LinearResampler>,
    adts_carry: Vec<u8>,
    pcm_scratch: Vec<i16>,
    resampled_scratch: Vec<i16>,
    ring: SharedRing,
    _output: Option<device::DeviceStream>,
    output_init_attempted: bool,
    volume_bp: Arc<AtomicU32>,
    muted: Arc<AtomicBool>,
    frames_decoded: Arc<AtomicU64>,
    last_error: Arc<Mutex<Option<String>>>,
    decode_errors: u64,
    consecutive_decode_errors: u32,
    skipped_config_logged: bool,
    current_scale: f64,
    first_frame_logged: bool,
}

impl MirrorAudioPipeline {
    pub fn new(
        volume_bp: Arc<AtomicU32>,
        muted: Arc<AtomicBool>,
        frames_decoded: Arc<AtomicU64>,
        last_error: Arc<Mutex<Option<String>>>,
    ) -> Self {
        let samples_20ms = (MEDIA_AUDIO_RATE / 50).max(1) as usize * 2;
        // Prebuffer 40 ms (2 * 20ms), cap at 160 ms (8 * 20ms).
        let ring = Arc::new(Mutex::new(PlaybackRing::new(
            2,
            samples_20ms * 2,
            samples_20ms * 8,
        )));
        let current_scale = gain_basis_to_scale(
            volume_bp.load(Ordering::Relaxed),
            muted.load(Ordering::Relaxed),
        );
        Self {
            decoder: None,
            resampler: None,
            adts_carry: Vec::with_capacity(4096),
            pcm_scratch: Vec::with_capacity(2048),
            resampled_scratch: Vec::with_capacity(2560),
            ring,
            _output: None,
            output_init_attempted: false,
            volume_bp,
            muted,
            frames_decoded,
            last_error,
            decode_errors: 0,
            consecutive_decode_errors: 0,
            skipped_config_logged: false,
            current_scale,
            first_frame_logged: false,
        }
    }

    /// Clear incomplete ADTS framing bytes on a transient RTP discontinuity without flushing
    /// already-decoded audio frames queued in the WASAPI ring buffer.
    pub fn reset_stream_sync(&mut self) {
        self.adts_carry.clear();
    }

    /// Decode an incoming WFD audio access unit (ADTS AAC or LPCM) and push into the OS audio ring.
    /// Returns the number of stereo frames queued to output.
    pub fn push_unit(&mut self, unit: &AudioAccessUnit) -> usize {
        if !self.output_init_attempted {
            self.output_init_attempted = true;
            match device::DeviceStream::start(MEDIA_AUDIO_RATE, self.ring.clone()) {
                Ok(stream) => {
                    tracing::info!(
                        "[audio] mirror WASAPI 48kHz stereo output started (vol_bp={} muted={})",
                        self.volume_bp.load(Ordering::Relaxed),
                        self.muted.load(Ordering::Relaxed)
                    );
                    *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    self._output = Some(stream);
                }
                Err(err) => {
                    let msg = format!("{err:#}");
                    tracing::warn!("[audio] failed to start mirror audio output: {msg}");
                    *self.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
                }
            }
        }

        let produced = match unit.codec {
            AudioCodec::WfdLpcm => {
                decode_wfd_lpcm(&unit.data, &mut self.pcm_scratch);
                if self.pcm_scratch.is_empty() {
                    0
                } else {
                    if !self.first_frame_logged {
                        self.first_frame_logged = true;
                        tracing::info!(
                            "[audio] first mirror WFD LPCM frame decoded: samples={}",
                            self.pcm_scratch.len() / 2
                        );
                    }
                    self.finish_and_enqueue(MEDIA_AUDIO_RATE)
                }
            }
            AudioCodec::AacAdts => {
                let frames = extract_adts_frames(&mut self.adts_carry, &unit.data);
                let mut total_frames = 0usize;
                for (hdr, raw_au) in frames {
                    // Android MediaCodec (Xiaomi WFD) wraps its initial 2-byte CSD-0
                    // AudioSpecificConfig (e.g. `0x11 0x90` for 48kHz stereo AAC-LC) in an
                    // ADTS header. Feeding that 2-byte config packet into symphonia's
                    // `AacDecoder` parses `000` as `ID_SCE`, permanently poisoning
                    // `pairs[0].is_pair = false` so every subsequent real stereo CPE frame
                    // fails at `symphonia_codec_aac::aac::set_pair`.
                    if raw_au.len() <= 2 {
                        if !self.skipped_config_logged {
                            self.skipped_config_logged = true;
                            tracing::info!(
                                "[audio] skipping {}-byte ADTS codec-config packet (rate={}Hz ch={})",
                                raw_au.len(),
                                hdr.sample_rate,
                                hdr.channels
                            );
                        }
                        continue;
                    }
                    match self.decode_aac_frame(hdr, &raw_au) {
                        Ok(n) => {
                            self.consecutive_decode_errors = 0;
                            total_frames += n;
                        }
                        Err(err) => {
                            self.decode_errors += 1;
                            self.consecutive_decode_errors =
                                self.consecutive_decode_errors.saturating_add(1);
                            // Recreate symphonia's AacDecoder if a malformed/config packet
                            // failed before the stream locked (or after repeated failures)
                            // so `AacDecoder.pairs` can never stay permanently poisoned.
                            if !self.first_frame_logged || self.consecutive_decode_errors >= 2 {
                                self.decoder = None;
                            }
                            if self.decode_errors <= 5 || self.decode_errors.is_multiple_of(100) {
                                tracing::warn!(
                                    "[audio] AAC decode error #{}: rate={}Hz ch={} len={} err={err:#}",
                                    self.decode_errors,
                                    hdr.sample_rate,
                                    hdr.channels,
                                    raw_au.len()
                                );
                            }
                        }
                    }
                }
                total_frames
            }
        };
        if produced > 0 {
            self.frames_decoded
                .fetch_add(produced as u64, Ordering::Relaxed);
        }
        produced
    }

    fn decode_aac_frame(&mut self, hdr: AdtsHeader, raw_au: &[u8]) -> Result<usize> {
        let key = (hdr.sample_rate, hdr.channels);
        let needs_open = self.decoder.as_ref().is_none_or(|(k, _)| *k != key);
        if needs_open {
            let mut params = CodecParameters::new();
            params.for_codec(CODEC_TYPE_AAC);
            params.with_sample_rate(hdr.sample_rate);
            let channels = if hdr.channels == 1 {
                symphonia::core::audio::Channels::FRONT_LEFT
            } else {
                symphonia::core::audio::Channels::FRONT_LEFT
                    | symphonia::core::audio::Channels::FRONT_RIGHT
            };
            params.with_channels(channels);
            let dec = AacDecoder::try_new(&params, &DecoderOptions::default())
                .context("initialize symphonia AAC-LC decoder")?;
            self.decoder = Some((key, dec));
            self.resampler = Some(LinearResampler::new(hdr.sample_rate));
        }

        let (_, dec) = self.decoder.as_mut().unwrap();
        let pkt = Packet::new_from_slice(0, 0, 0, raw_au);
        let decoded = dec.decode(&pkt)?;

        self.pcm_scratch.clear();
        match decoded {
            AudioBufferRef::F32(buf) => {
                let frames = buf.frames();
                let ch_count = buf.spec().channels.count();
                if frames == 0 || ch_count == 0 {
                    return Ok(0);
                }
                let left = buf.chan(0);
                let right = if ch_count >= 2 { buf.chan(1) } else { left };
                self.pcm_scratch.reserve(frames * 2);
                for i in 0..frames {
                    let l = (left[i].clamp(-1.0, 1.0) * 32767.0).round() as i16;
                    let r = (right[i].clamp(-1.0, 1.0) * 32767.0).round() as i16;
                    self.pcm_scratch.push(l);
                    self.pcm_scratch.push(r);
                }
            }
            AudioBufferRef::S16(buf) => {
                let frames = buf.frames();
                let ch_count = buf.spec().channels.count();
                if frames == 0 || ch_count == 0 {
                    return Ok(0);
                }
                let left = buf.chan(0);
                let right = if ch_count >= 2 { buf.chan(1) } else { left };
                self.pcm_scratch.reserve(frames * 2);
                for i in 0..frames {
                    self.pcm_scratch.push(left[i]);
                    self.pcm_scratch.push(right[i]);
                }
            }
            _ => return Ok(0),
        }

        if !self.first_frame_logged {
            self.first_frame_logged = true;
            tracing::info!(
                "[audio] first mirror AAC frame decoded: rate={}Hz channels={} samples={} vol_bp={}",
                hdr.sample_rate,
                hdr.channels,
                self.pcm_scratch.len() / 2,
                self.volume_bp.load(Ordering::Relaxed)
            );
        }
        Ok(self.finish_and_enqueue(hdr.sample_rate))
    }

    fn finish_and_enqueue(&mut self, in_rate: u32) -> usize {
        let target_scale = gain_basis_to_scale(
            self.volume_bp.load(Ordering::Relaxed),
            self.muted.load(Ordering::Relaxed),
        );
        let samples = if in_rate == MEDIA_AUDIO_RATE {
            apply_gain_ramp(&mut self.pcm_scratch, &mut self.current_scale, target_scale);
            &self.pcm_scratch[..]
        } else {
            let rs = self
                .resampler
                .get_or_insert_with(|| LinearResampler::new(in_rate));
            rs.resample_stereo(&self.pcm_scratch, &mut self.resampled_scratch);
            apply_gain_ramp(
                &mut self.resampled_scratch,
                &mut self.current_scale,
                target_scale,
            );
            &self.resampled_scratch[..]
        };

        self.ring
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(samples);
        samples.len() / 2
    }
}

#[cfg(target_os = "windows")]
mod device {
    use super::SharedRing;
    use anyhow::{Context, Result, bail};
    use std::{
        marker::PhantomData,
        sync::{Arc, mpsc},
        thread,
    };
    use windows::{
        Win32::{
            Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
            Media::Audio::{
                AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioClient, IAudioRenderClient,
                IMMDeviceEnumerator, MMDeviceEnumerator, WAVE_FORMAT_PCM, WAVEFORMATEX,
                eMultimedia, eRender,
            },
            System::{
                Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize},
                Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects},
            },
        },
        core::PCWSTR,
    };

    struct ComGuard(PhantomData<*mut ()>);

    impl ComGuard {
        fn enter_mta() -> windows::core::Result<Self> {
            unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
            Ok(Self(PhantomData))
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    struct OwnedHandle(isize);

    impl OwnedHandle {
        fn new(handle: HANDLE) -> Self {
            Self(handle.0 as isize)
        }

        fn raw(&self) -> HANDLE {
            HANDLE(self.0 as *mut _)
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if self.0 != 0 {
                unsafe {
                    let _ = CloseHandle(self.raw());
                }
                self.0 = 0;
            }
        }
    }

    pub(super) struct DeviceStream(Arc<OwnedHandle>);

    impl Drop for DeviceStream {
        fn drop(&mut self) {
            unsafe {
                let _ = SetEvent(self.0.raw());
            }
        }
    }

    impl DeviceStream {
        pub(super) fn start(rate: u32, ring: SharedRing) -> Result<Self> {
            let (tx, rx) = mpsc::sync_channel::<Result<Self>>(1);
            thread::Builder::new()
                .name("hyperdrop-mirror-audio".into())
                .spawn(move || {
                    let mut ready = Some(tx);
                    if let Err(err) = run_wasapi(rate, ring, &mut ready) {
                        if let Some(tx) = ready {
                            let _ = tx.send(Err(err));
                        } else {
                            tracing::warn!("[audio] WASAPI playback thread stopped: {err:#}");
                        }
                    }
                })
                .context("spawn WASAPI audio worker")?;
            rx.recv().context("WASAPI audio worker exited before ready")?
        }
    }

    fn run_wasapi(
        rate: u32,
        ring: SharedRing,
        ready: &mut Option<mpsc::SyncSender<Result<DeviceStream>>>,
    ) -> Result<()> {
        let _com = ComGuard::enter_mta().context("initialize COM MTA for WASAPI")?;
        let channels: u16 = 2;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: channels,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * u32::from(channels) * 2,
            nBlockAlign: channels * 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let stop = Arc::new(OwnedHandle::new(unsafe {
            CreateEventW(None, true, false, PCWSTR::null())?
        }));
        let event = OwnedHandle::new(unsafe { CreateEventW(None, false, false, PCWSTR::null())? });
        let devices: IMMDeviceEnumerator =
            unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
        let device = unsafe { devices.GetDefaultAudioEndpoint(eRender, eMultimedia) }
            .context("get default WASAPI multimedia render endpoint")?;
        let client: IAudioClient = unsafe { device.Activate(CLSCTX_ALL, None)? };
        unsafe {
            client
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                    0,
                    0,
                    &format,
                    None,
                )
                .context("initialize shared WASAPI PCM stream")?;
            client.SetEventHandle(event.raw())?;
        }
        let capacity = unsafe { client.GetBufferSize()? };
        let render: IAudioRenderClient = unsafe { client.GetService()? };

        // Pre-fill initial buffer with silence before Start() so every Windows audio driver
        // (including USB DACs, Bluetooth headsets, and virtual endpoints) reliably fires the
        // first event callback.
        if capacity > 0 {
            let _buf = unsafe { render.GetBuffer(capacity)? };
            unsafe { render.ReleaseBuffer(capacity, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)? };
        }

        let handles = [stop.raw(), event.raw()];
        unsafe { client.Start() }.context("start WASAPI audio client")?;
        if let Some(tx) = ready.take() {
            let _ = tx.send(Ok(DeviceStream(stop.clone())));
        }

        loop {
            let result = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
            if result == WAIT_OBJECT_0 {
                break;
            }
            if result.0 != WAIT_OBJECT_0.0 + 1 {
                bail!(
                    "WASAPI event wait failed: {}",
                    windows::core::Error::from_thread()
                );
            }
            let free = capacity.saturating_sub(unsafe { client.GetCurrentPadding()? });
            if free > 0 {
                let samples = free as usize * usize::from(channels);
                let buf = unsafe { render.GetBuffer(free)? };
                // SAFETY: GetBuffer grants exclusive write access to `free` stereo S16 frames.
                let dst = unsafe { std::slice::from_raw_parts_mut(buf, samples * 2) };
                ring.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .drain_into_bytes(dst, samples);
                unsafe { render.ReleaseBuffer(free, 0)? };
            }
        }
        unsafe { client.Stop()? };
        Ok(())
    }
}

#[cfg(not(target_os = "windows"))]
mod device {
    use super::SharedRing;
    use anyhow::Result;

    pub(super) struct DeviceStream;

    impl DeviceStream {
        pub(super) fn start(_rate: u32, _ring: SharedRing) -> Result<Self> {
            Ok(Self)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_adts_frame(raw_aac: &[u8]) -> Vec<u8> {
        let frame_len = 7 + raw_aac.len();
        // MPEG-4 AAC-LC (profile=1), 48kHz (sr_idx=3), stereo (ch=2), protection_absent=1.
        let hdr = [
            0xFF,
            0xF1,
            (1 << 6) | (3 << 2) | (2 >> 2),
            ((2 & 0x03) << 6) | ((frame_len >> 11) as u8 & 0x03),
            ((frame_len >> 3) & 0xFF) as u8,
            (((frame_len & 0x07) as u8) << 5) | 0x1F,
            0xFC,
        ];
        let mut out = Vec::with_capacity(frame_len);
        out.extend_from_slice(&hdr);
        out.extend_from_slice(raw_aac);
        out
    }

    #[test]
    fn adts_parser_splits_concatenated_and_partial_frames() {
        let f1 = make_adts_frame(&[0x21, 0x10, 0x04, 0x60, 0x8C, 0x1C]);
        let f2 = make_adts_frame(&[0x21, 0x10, 0x04, 0x60, 0x8C, 0x1C]);
        let mut combined = vec![0x00, 0xAA]; // leading garbage before sync
        combined.extend_from_slice(&f1);
        combined.extend_from_slice(&f2[..5]);

        let mut carry = Vec::new();
        let first = extract_adts_frames(&mut carry, &combined);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].0.sample_rate, 48_000);
        assert_eq!(first[0].0.channels, 2);
        assert_eq!(first[0].1, &[0x21, 0x10, 0x04, 0x60, 0x8C, 0x1C]);

        let second = extract_adts_frames(&mut carry, &f2[5..]);
        assert_eq!(second.len(), 1);
        assert!(carry.is_empty());
    }

    #[test]
    fn wfd_lpcm_decodes_big_endian_stereo() {
        let payload = [0xA0, 0x01, 0x00, 0x00, 0x12, 0x34, 0xFF, 0xF0];
        let mut out = Vec::new();
        decode_wfd_lpcm(&payload, &mut out);
        assert_eq!(out, vec![0x1234i16, -16i16]);
    }

    #[test]
    fn gain_taper_and_ramp_smoothly_scale_audio() {
        assert_eq!(gain_basis_to_scale(0, false), 0.0);
        assert_eq!(gain_basis_to_scale(10_000, false), 1.0);
        assert_eq!(gain_basis_to_scale(10_000, true), 0.0);
        assert!((gain_basis_to_scale(5_000, false) - 0.25).abs() < 1e-9);

        let mut pcm = vec![10_000i16; 200];
        let mut cur = 1.0;
        apply_gain_ramp(&mut pcm, &mut cur, 0.25);
        assert!((cur - 0.25).abs() < 1e-9);
        assert!(pcm[0] > 9_000 && pcm[0] < 10_000);
        assert_eq!(pcm[198], 2_500);
        assert_eq!(pcm[199], 2_500);
    }

    #[test]
    fn playback_ring_prebuffers_and_drops_overflow() {
        let mut ring = PlaybackRing::new(2, 8, 16);
        // Not primed yet (4 < 8) -> outputs silence.
        ring.push(&[100, 200, 300, 400]);
        let mut bytes = [0xFFu8; 8];
        ring.drain_into_bytes(&mut bytes, 4);
        assert_eq!(bytes, [0u8; 8]);

        // Prime past 8 samples and push overflow past 16.
        ring.push(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18]);
        assert_eq!(ring.samples.len(), 16);
        // Oldest samples were dropped, newest retained.
        assert_eq!(ring.samples[0], 3);
        assert_eq!(*ring.samples.back().unwrap(), 18);
    }

    #[test]
    fn resolved_config_volume_ignores_default_zero_and_unsupported() {
        assert_eq!(resolved_config_volume(false, 0), None);
        assert_eq!(resolved_config_volume(false, 6_000), None);
        assert_eq!(resolved_config_volume(true, 0), None);
        assert_eq!(resolved_config_volume(true, -1), None);
        assert_eq!(resolved_config_volume(true, 7_500), Some(7_500));
        assert_eq!(resolved_config_volume(true, 15_000), Some(10_000));
    }

    #[test]
    fn symphonia_aac_pipeline_decodes_adts_frame() {
        // Minimal valid 48kHz stereo AAC-LC silent CPE access unit.
        let silent_cpe = [0x21, 0x10, 0x04, 0x60, 0x8C, 0x1C];
        let adts = make_adts_frame(&silent_cpe);
        let vol = Arc::new(AtomicU32::new(DEFAULT_MIRROR_VOLUME_BP));
        let muted = Arc::new(AtomicBool::new(false));
        let frames = Arc::new(AtomicU64::new(0));
        let last_err = Arc::new(Mutex::new(None));
        let mut pipe = MirrorAudioPipeline::new(vol, muted, frames.clone(), last_err);
        let decoded_frames = pipe.push_unit(&AudioAccessUnit {
            codec: AudioCodec::AacAdts,
            data: adts,
        });
        assert_eq!(decoded_frames, 1024);
        assert_eq!(frames.load(Ordering::Relaxed), 1024);
    }

    #[test]
    fn aac_pipeline_recovers_after_leading_csd0_and_malformed_packets() {
        let silent_cpe = [0x21, 0x10, 0x04, 0x60, 0x8C, 0x1C];

        // Case 1: Leading 2-byte MediaCodec CSD-0 AudioSpecificConfig (`0x11 0x90` for 48kHz stereo
        // AAC-LC) wrapped in an ADTS header, followed by real stereo CPE frames.
        let mut stream = make_adts_frame(&[0x11, 0x90]);
        stream.extend_from_slice(&make_adts_frame(&silent_cpe));
        stream.extend_from_slice(&make_adts_frame(&silent_cpe));

        let frames = Arc::new(AtomicU64::new(0));
        let mut pipe = MirrorAudioPipeline::new(
            Arc::new(AtomicU32::new(DEFAULT_MIRROR_VOLUME_BP)),
            Arc::new(AtomicBool::new(false)),
            frames.clone(),
            Arc::new(Mutex::new(None)),
        );
        let decoded = pipe.push_unit(&AudioAccessUnit {
            codec: AudioCodec::AacAdts,
            data: stream,
        });
        assert_eq!(decoded, 2048);
        assert_eq!(pipe.decode_errors, 0);

        // Case 2: Malformed 3-byte packet starting with ID_SCE (`000`) before first valid frame
        // must drop the poisoned AacDecoder instead of rejecting all subsequent CPE frames.
        let mut bad_then_good = make_adts_frame(&[0x00, 0x12, 0x34]);
        bad_then_good.extend_from_slice(&make_adts_frame(&silent_cpe));
        let frames2 = Arc::new(AtomicU64::new(0));
        let mut pipe2 = MirrorAudioPipeline::new(
            Arc::new(AtomicU32::new(DEFAULT_MIRROR_VOLUME_BP)),
            Arc::new(AtomicBool::new(false)),
            frames2.clone(),
            Arc::new(Mutex::new(None)),
        );
        let decoded2 = pipe2.push_unit(&AudioAccessUnit {
            codec: AudioCodec::AacAdts,
            data: bad_then_good,
        });
        assert_eq!(decoded2, 1024);
        assert_eq!(frames2.load(Ordering::Relaxed), 1024);
    }
}
