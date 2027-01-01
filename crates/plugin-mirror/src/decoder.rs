//! Real-time OpenH264 Annex-B video decoder converting YUV420 directly into GPUI BGRA `RenderImage`.
//!
//! Performance & reliability design:
//! - Runs OpenH264 with `Flush::NoFlush` and feeds complete Annex-B Access Units directly to
//!   `DecodeFrameNoDelay` so multi-slice Snapdragon/Dimensity hardware frames decode cleanly
//!   without premature flushes.
//! - Drains bursts of queued Access Units through OpenH264 (preserving the P-frame reference chain)
//!   while converting YUV -> BGRA only for the newest picture in the batch.
//! - Uses AVX2 integer SIMD (16 BGRA pixels/iter) with clean scalar tail for arbitrary widths
//!   (e.g. `1220x2656`), plus zero-copy `Vec<u8>` handoff and adaptive 2x2 anti-aliased box
//!   downsampling when the phone stream is >2x larger than the physical viewport.
use crate::ts_demux::{AudioAccessUnit, TsVideoDemuxer};
use anyhow::{Context, Result};
use gpui_kit::RenderImage;
use image::{Frame, RgbaImage};
use openh264::{
    OpenH264API,
    decoder::{Decoder, DecoderConfig, Flush},
    formats::YUVSource,
};
use smallvec::smallvec;
use std::sync::Arc;

pub struct DecodedFrame {
    pub image: Arc<RenderImage>,
    /// True phone display width in pixels (used for input coordinate mapping & status badge).
    pub width: u32,
    /// True phone display height in pixels (used for input coordinate mapping & status badge).
    pub height: u32,
}

pub struct BatchDecodeResult {
    pub frame: Option<DecodedFrame>,
    pub decoded_count: u32,
    pub need_keyframe: bool,
}

pub struct VideoPipeline {
    demuxer: TsVideoDemuxer,
    decoder: Decoder,
}

impl VideoPipeline {
    pub fn new() -> Result<Self> {
        let config = DecoderConfig::new().flush_after_decode(Flush::NoFlush);
        let decoder = Decoder::with_api_config(OpenH264API::from_source(), config)
            .context("初始化 OpenH264 解码器失败")?;
        Ok(Self {
            demuxer: TsVideoDemuxer::default(),
            decoder,
        })
    }

    /// Feed raw MPEG-TS bytes into the demuxer, appending completed video Access Units to
    /// `out_aus` and audio Access Units to `out_audio`.
    /// Returns `true` if a video TS Continuity Counter or TEI discontinuity was detected.
    pub fn push_ts_chunk(
        &mut self,
        ts_bytes: &[u8],
        discontinuity: bool,
        out_aus: &mut Vec<Vec<u8>>,
        out_audio: &mut Vec<AudioAccessUnit>,
    ) -> bool {
        if discontinuity {
            self.demuxer.reset_pes();
        }
        let res = self.demuxer.push(ts_bytes);
        if !res.access_units.is_empty() {
            out_aus.extend(res.access_units);
        }
        if !res.audio_units.is_empty() {
            out_audio.extend(res.audio_units);
        }
        discontinuity || res.discontinuity
    }

    pub fn has_pending_pes(&self) -> bool {
        self.demuxer.has_pending_pes()
    }

    /// Flush the currently buffered PES access unit (used on VFR idle timeout so the final
    /// settled frame of any swipe/tap is never held hostage waiting for the next frame).
    pub fn flush_pending(&mut self, target_max_dim: u32) -> BatchDecodeResult {
        let Some(au) = self.demuxer.flush() else {
            return BatchDecodeResult {
                frame: None,
                decoded_count: 0,
                need_keyframe: false,
            };
        };
        self.decode_access_units(&[au], target_max_dim)
    }

    /// Decode a batch of complete Annex-B Access Units, keeping the H.264 reference chain intact
    /// while performing BGRA conversion and GPU `RenderImage` construction only for the newest
    /// picture in the batch.
    pub fn decode_access_units(
        &mut self,
        units: &[Vec<u8>],
        target_max_dim: u32,
    ) -> BatchDecodeResult {
        let mut latest_frame = None;
        let mut decoded_count = 0u32;
        let mut need_keyframe = false;

        // Precompute which AU index is the last one carrying an actual H.264 VCL slice (NAL 1..=5)
        // so we can skip YUV -> BGRA conversion on superseded intermediate frames safely.
        let last_vcl_idx = units
            .iter()
            .rposition(|au| annex_b_contains_vcl_slice(au))
            .unwrap_or_else(|| units.len().saturating_sub(1));

        for (idx, au) in units.iter().enumerate() {
            if au.is_empty() {
                continue;
            }
            let should_render = idx >= last_vcl_idx;
            match self.decoder.decode(au) {
                Ok(Some(yuv)) => {
                    decoded_count += 1;
                    if should_render {
                        let (w, h) = yuv.dimensions();
                        if w > 0 && h > 0 {
                            latest_frame = render_yuv_to_frame(
                                yuv.y(),
                                yuv.u(),
                                yuv.v(),
                                yuv.strides(),
                                w,
                                h,
                                target_max_dim,
                            );
                        }
                    }
                }
                Ok(None) => {
                    // Header-only unit (SPS/PPS/SEI) or decoder awaiting more slices.
                }
                Err(err) => {
                    tracing::debug!("[h264] decode error (requesting IDR): {err:?}");
                    need_keyframe = true;
                }
            }
        }

        BatchDecodeResult {
            frame: latest_frame,
            decoded_count,
            need_keyframe,
        }
    }
}

/// Returns true iff an Annex-B buffer contains at least one H.264 VCL slice NAL unit (types 1..=5).
fn annex_b_contains_vcl_slice(buf: &[u8]) -> bool {
    let mut i = 0usize;
    let len = buf.len();
    while i + 3 < len {
        if buf[i] == 0x00 && buf[i + 1] == 0x00 {
            let nal_pos = if buf[i + 2] == 0x01 {
                Some(i + 3)
            } else if i + 4 < len && buf[i + 2] == 0x00 && buf[i + 3] == 0x01 {
                Some(i + 4)
            } else {
                None
            };
            if let Some(pos) = nal_pos
                && pos < len
            {
                let nal_type = buf[pos] & 0x1F;
                if (1..=5).contains(&nal_type) {
                    return true;
                }
                i = pos + 1;
                continue;
            }
        }
        i += 1;
    }
    false
}

fn should_use_half_res(width: usize, height: usize, target_max_dim: u32) -> bool {
    let max_phone_dim = width.max(height);
    let target = target_max_dim as usize;
    width >= 640
        && height >= 640
        && width.is_multiple_of(2)
        && height.is_multiple_of(2)
        && target > 0
        && max_phone_dim > 1500
        && (max_phone_dim / 2) >= target
}

/// Choose between full-resolution AVX2 conversion and 2x2 anti-aliased box downsampling when
/// half the phone resolution still meets or exceeds the physical window stage size (slashes GPU
/// texture upload 4x without ever dropping below 1:1 physical pixel sharpness).
fn render_yuv_to_frame(
    y_plane: &[u8],
    u_plane: &[u8],
    v_plane: &[u8],
    strides: (usize, usize, usize),
    width: usize,
    height: usize,
    target_max_dim: u32,
) -> Option<DecodedFrame> {
    let use_half = should_use_half_res(width, height, target_max_dim);

    let (tex_w, tex_h, bgra) = if use_half {
        let hw = width / 2;
        let hh = height / 2;
        let mut out = vec![0u8; hw * hh * 4];
        yuv420_to_bgra_half(y_plane, u_plane, v_plane, strides, width, height, &mut out);
        (hw, hh, out)
    } else {
        let mut out = vec![0u8; width * height * 4];
        yuv420_to_bgra(y_plane, u_plane, v_plane, strides, width, height, &mut out);
        (width, height, out)
    };

    let buf = RgbaImage::from_raw(tex_w as u32, tex_h as u32, bgra)?;
    let image = Arc::new(RenderImage::new(smallvec![Frame::new(buf)]));
    Some(DecodedFrame {
        image,
        width: width as u32,
        height: height as u32,
    })
}

/// Fast BT.601 YUV420p -> BGRA8 conversion with runtime AVX2 SIMD (16 pixels/iter) and
/// clean scalar fallback for tail pixels / non-AVX2 CPUs.
pub fn yuv420_to_bgra(
    y_plane: &[u8],
    u_plane: &[u8],
    v_plane: &[u8],
    strides: (usize, usize, usize),
    width: usize,
    height: usize,
    out_bgra: &mut [u8],
) {
    assert!(out_bgra.len() >= width * height * 4);
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") && width >= 16 {
        // SAFETY: AVX2 support verified immediately above; bounds validated inside loop.
        unsafe {
            yuv420_to_bgra_avx2(y_plane, u_plane, v_plane, strides, width, height, out_bgra);
        }
        return;
    }
    yuv420_to_bgra_scalar(y_plane, u_plane, v_plane, strides, width, height, out_bgra);
}

#[inline]
fn yuv_pixel_to_bgra(y_raw: u8, u_raw: u8, v_raw: u8, dst: &mut [u8]) {
    let y = (y_raw as i32) - 16;
    let u = (u_raw as i32) - 128;
    let v = (v_raw as i32) - 128;
    let c = (75 * y).max(0);
    let r = ((c + 102 * v + 32) >> 6).clamp(0, 255) as u8;
    let g = ((c - 25 * u - 52 * v + 32) >> 6).clamp(0, 255) as u8;
    let b = ((c + 129 * u + 32) >> 6).clamp(0, 255) as u8;
    dst[0] = b;
    dst[1] = g;
    dst[2] = r;
    dst[3] = 255;
}

fn yuv420_to_bgra_scalar(
    y_plane: &[u8],
    u_plane: &[u8],
    v_plane: &[u8],
    strides: (usize, usize, usize),
    width: usize,
    height: usize,
    out_bgra: &mut [u8],
) {
    let (sy, su, sv) = strides;
    for row in 0..height {
        let y_row = &y_plane[row * sy..row * sy + width];
        let u_row = &u_plane[(row >> 1) * su..(row >> 1) * su + width.div_ceil(2)];
        let v_row = &v_plane[(row >> 1) * sv..(row >> 1) * sv + width.div_ceil(2)];
        let dst_row = &mut out_bgra[row * width * 4..(row + 1) * width * 4];
        for col in 0..width {
            let o = col * 4;
            yuv_pixel_to_bgra(
                y_row[col],
                u_row[col >> 1],
                v_row[col >> 1],
                &mut dst_row[o..o + 4],
            );
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn yuv420_to_bgra_avx2(
    y_plane: &[u8],
    u_plane: &[u8],
    v_plane: &[u8],
    strides: (usize, usize, usize),
    width: usize,
    height: usize,
    out_bgra: &mut [u8],
) {
    use std::arch::x86_64::*;

    let (sy, su, sv) = strides;
    let c_16 = _mm256_set1_epi16(16);
    let c_128 = _mm256_set1_epi16(128);
    let c_32 = _mm256_set1_epi16(32);
    let k_y = _mm256_set1_epi16(75);
    let k_rv = _mm256_set1_epi16(102);
    let k_gu = _mm256_set1_epi16(-25);
    let k_gv = _mm256_set1_epi16(-52);
    let k_bu = _mm256_set1_epi16(129);
    let zero = _mm256_setzero_si256();
    let alpha = _mm_set1_epi8(-1);

    for row in 0..height {
        let y_row = &y_plane[row * sy..row * sy + width];
        let u_row = &u_plane[(row >> 1) * su..(row >> 1) * su + width.div_ceil(2)];
        let v_row = &v_plane[(row >> 1) * sv..(row >> 1) * sv + width.div_ceil(2)];
        let dst_row = &mut out_bgra[row * width * 4..(row + 1) * width * 4];

        let mut x = 0usize;
        while x + 16 <= width {
            // SAFETY: x + 16 <= width guarantees 16 Y bytes, 8 U/V bytes, and 64 output BGRA bytes.
            unsafe {
                let y_raw = _mm_loadu_si128(y_row.as_ptr().add(x).cast());
                let u_raw = _mm_loadl_epi64(u_row.as_ptr().add(x >> 1).cast());
                let v_raw = _mm_loadl_epi64(v_row.as_ptr().add(x >> 1).cast());

                let y16 = _mm256_sub_epi16(_mm256_cvtepu8_epi16(y_raw), c_16);
                let u16 = _mm256_sub_epi16(
                    _mm256_cvtepu8_epi16(_mm_unpacklo_epi8(u_raw, u_raw)),
                    c_128,
                );
                let v16 = _mm256_sub_epi16(
                    _mm256_cvtepu8_epi16(_mm_unpacklo_epi8(v_raw, v_raw)),
                    c_128,
                );

                let c = _mm256_max_epi16(_mm256_mullo_epi16(y16, k_y), zero);
                // Use saturating i16 addition so extreme full-range YUV values never wrap around.
                let r16 = _mm256_srai_epi16::<6>(_mm256_adds_epi16(
                    _mm256_adds_epi16(c, _mm256_mullo_epi16(v16, k_rv)),
                    c_32,
                ));
                let g16 = _mm256_srai_epi16::<6>(_mm256_adds_epi16(
                    _mm256_adds_epi16(
                        _mm256_adds_epi16(c, _mm256_mullo_epi16(u16, k_gu)),
                        _mm256_mullo_epi16(v16, k_gv),
                    ),
                    c_32,
                ));
                let b16 = _mm256_srai_epi16::<6>(_mm256_adds_epi16(
                    _mm256_adds_epi16(c, _mm256_mullo_epi16(u16, k_bu)),
                    c_32,
                ));

                // Pack 16 i16 lanes -> 16 saturated u8 lanes in lane order.
                let r8 = _mm_packus_epi16(
                    _mm256_castsi256_si128(r16),
                    _mm256_extracti128_si256::<1>(r16),
                );
                let g8 = _mm_packus_epi16(
                    _mm256_castsi256_si128(g16),
                    _mm256_extracti128_si256::<1>(g16),
                );
                let b8 = _mm_packus_epi16(
                    _mm256_castsi256_si128(b16),
                    _mm256_extracti128_si256::<1>(b16),
                );

                // Interleave directly to BGRA ([B, G, R, 255]).
                let bg_lo = _mm_unpacklo_epi8(b8, g8);
                let bg_hi = _mm_unpackhi_epi8(b8, g8);
                let ra_lo = _mm_unpacklo_epi8(r8, alpha);
                let ra_hi = _mm_unpackhi_epi8(r8, alpha);

                let dst_ptr = dst_row.as_mut_ptr().add(x * 4);
                _mm_storeu_si128(dst_ptr.cast(), _mm_unpacklo_epi16(bg_lo, ra_lo));
                _mm_storeu_si128(dst_ptr.add(16).cast(), _mm_unpackhi_epi16(bg_lo, ra_lo));
                _mm_storeu_si128(dst_ptr.add(32).cast(), _mm_unpacklo_epi16(bg_hi, ra_hi));
                _mm_storeu_si128(dst_ptr.add(48).cast(), _mm_unpackhi_epi16(bg_hi, ra_hi));
            }
            x += 16;
        }

        // Handle remaining tail pixels (< 16) cleanly for non-16-aligned widths like 1220.
        while x < width {
            let o = x * 4;
            yuv_pixel_to_bgra(
                y_row[x],
                u_row[x >> 1],
                v_row[x >> 1],
                &mut dst_row[o..o + 4],
            );
            x += 1;
        }
    }
}

/// Fast 2x2 anti-aliased box-averaged YUV420p -> half-resolution BGRA8 conversion.
/// Because YUV420p chroma planes are already 2x2 subsampled, every output pixel directly averages
/// its 2x2 luma block with its exact 1:1 U/V sample, slashing CPU & GPU upload bandwidth by 4x.
pub fn yuv420_to_bgra_half(
    y_plane: &[u8],
    u_plane: &[u8],
    v_plane: &[u8],
    strides: (usize, usize, usize),
    width: usize,
    height: usize,
    out_bgra: &mut [u8],
) {
    let hw = width / 2;
    let hh = height / 2;
    assert!(out_bgra.len() >= hw * hh * 4);
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") && hw >= 16 {
        // SAFETY: AVX2 support verified immediately above; bounds validated inside loop.
        unsafe {
            yuv420_to_bgra_half_avx2(y_plane, u_plane, v_plane, strides, width, height, out_bgra);
        }
        return;
    }
    yuv420_to_bgra_half_scalar(y_plane, u_plane, v_plane, strides, width, height, out_bgra);
}

fn yuv420_to_bgra_half_scalar(
    y_plane: &[u8],
    u_plane: &[u8],
    v_plane: &[u8],
    strides: (usize, usize, usize),
    width: usize,
    height: usize,
    out_bgra: &mut [u8],
) {
    let hw = width / 2;
    let hh = height / 2;
    let (sy, su, sv) = strides;

    for oy in 0..hh {
        let y_row0 = &y_plane[(oy * 2) * sy..(oy * 2) * sy + hw * 2];
        let y_row1 = &y_plane[(oy * 2 + 1) * sy..(oy * 2 + 1) * sy + hw * 2];
        let u_row = &u_plane[oy * su..oy * su + hw];
        let v_row = &v_plane[oy * sv..oy * sv + hw];
        let dst_row = &mut out_bgra[oy * hw * 4..(oy + 1) * hw * 4];

        for ox in 0..hw {
            let x2 = ox * 2;
            let y_avg = ((y_row0[x2] as u16
                + y_row0[x2 + 1] as u16
                + y_row1[x2] as u16
                + y_row1[x2 + 1] as u16
                + 2)
                >> 2) as u8;
            let o = ox * 4;
            yuv_pixel_to_bgra(y_avg, u_row[ox], v_row[ox], &mut dst_row[o..o + 4]);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn yuv420_to_bgra_half_avx2(
    y_plane: &[u8],
    u_plane: &[u8],
    v_plane: &[u8],
    strides: (usize, usize, usize),
    width: usize,
    height: usize,
    out_bgra: &mut [u8],
) {
    use std::arch::x86_64::*;

    let hw = width / 2;
    let hh = height / 2;
    let (sy, su, sv) = strides;
    let ones_i8 = _mm256_set1_epi8(1);
    let c_2 = _mm256_set1_epi16(2);
    let c_16 = _mm256_set1_epi16(16);
    let c_128 = _mm256_set1_epi16(128);
    let c_32 = _mm256_set1_epi16(32);
    let k_y = _mm256_set1_epi16(75);
    let k_rv = _mm256_set1_epi16(102);
    let k_gu = _mm256_set1_epi16(-25);
    let k_gv = _mm256_set1_epi16(-52);
    let k_bu = _mm256_set1_epi16(129);
    let zero = _mm256_setzero_si256();
    let alpha = _mm_set1_epi8(-1);

    for oy in 0..hh {
        let y_row0 = &y_plane[(oy * 2) * sy..(oy * 2) * sy + hw * 2];
        let y_row1 = &y_plane[(oy * 2 + 1) * sy..(oy * 2 + 1) * sy + hw * 2];
        let u_row = &u_plane[oy * su..oy * su + hw];
        let v_row = &v_plane[oy * sv..oy * sv + hw];
        let dst_row = &mut out_bgra[oy * hw * 4..(oy + 1) * hw * 4];

        let mut ox = 0usize;
        while ox + 16 <= hw {
            let x2 = ox * 2;
            // SAFETY: ox + 16 <= hw guarantees 32 Y bytes per row, 16 U/V bytes, and 64 BGRA bytes.
            unsafe {
                let y0 = _mm256_loadu_si256(y_row0.as_ptr().add(x2).cast());
                let y1 = _mm256_loadu_si256(y_row1.as_ptr().add(x2).cast());
                let sum0 = _mm256_maddubs_epi16(y0, ones_i8);
                let sum1 = _mm256_maddubs_epi16(y1, ones_i8);
                let y_avg = _mm256_srli_epi16::<2>(_mm256_add_epi16(_mm256_add_epi16(sum0, sum1), c_2));

                let u_raw = _mm_loadu_si128(u_row.as_ptr().add(ox).cast());
                let v_raw = _mm_loadu_si128(v_row.as_ptr().add(ox).cast());

                let y16 = _mm256_sub_epi16(y_avg, c_16);
                let u16 = _mm256_sub_epi16(_mm256_cvtepu8_epi16(u_raw), c_128);
                let v16 = _mm256_sub_epi16(_mm256_cvtepu8_epi16(v_raw), c_128);

                let c = _mm256_max_epi16(_mm256_mullo_epi16(y16, k_y), zero);
                let r16 = _mm256_srai_epi16::<6>(_mm256_adds_epi16(
                    _mm256_adds_epi16(c, _mm256_mullo_epi16(v16, k_rv)),
                    c_32,
                ));
                let g16 = _mm256_srai_epi16::<6>(_mm256_adds_epi16(
                    _mm256_adds_epi16(
                        _mm256_adds_epi16(c, _mm256_mullo_epi16(u16, k_gu)),
                        _mm256_mullo_epi16(v16, k_gv),
                    ),
                    c_32,
                ));
                let b16 = _mm256_srai_epi16::<6>(_mm256_adds_epi16(
                    _mm256_adds_epi16(c, _mm256_mullo_epi16(u16, k_bu)),
                    c_32,
                ));

                let r8 = _mm_packus_epi16(
                    _mm256_castsi256_si128(r16),
                    _mm256_extracti128_si256::<1>(r16),
                );
                let g8 = _mm_packus_epi16(
                    _mm256_castsi256_si128(g16),
                    _mm256_extracti128_si256::<1>(g16),
                );
                let b8 = _mm_packus_epi16(
                    _mm256_castsi256_si128(b16),
                    _mm256_extracti128_si256::<1>(b16),
                );

                let bg_lo = _mm_unpacklo_epi8(b8, g8);
                let bg_hi = _mm_unpackhi_epi8(b8, g8);
                let ra_lo = _mm_unpacklo_epi8(r8, alpha);
                let ra_hi = _mm_unpackhi_epi8(r8, alpha);

                let dst_ptr = dst_row.as_mut_ptr().add(ox * 4);
                _mm_storeu_si128(dst_ptr.cast(), _mm_unpacklo_epi16(bg_lo, ra_lo));
                _mm_storeu_si128(dst_ptr.add(16).cast(), _mm_unpackhi_epi16(bg_lo, ra_lo));
                _mm_storeu_si128(dst_ptr.add(32).cast(), _mm_unpacklo_epi16(bg_hi, ra_hi));
                _mm_storeu_si128(dst_ptr.add(48).cast(), _mm_unpackhi_epi16(bg_hi, ra_hi));
            }
            ox += 16;
        }

        while ox < hw {
            let x2 = ox * 2;
            let y_avg = ((y_row0[x2] as u16
                + y_row0[x2 + 1] as u16
                + y_row1[x2] as u16
                + y_row1[x2 + 1] as u16
                + 2)
                >> 2) as u8;
            let o = ox * 4;
            yuv_pixel_to_bgra(y_avg, u_row[ox], v_row[ox], &mut dst_row[o..o + 4]);
            ox += 1;
        }
    }
}

/// Build a crisp synthetic BGRA preview frame for `--preview` offline layout verification.
pub fn build_preview_phone_frame(width: u32, height: u32) -> Arc<RenderImage> {
    let mut bgra = vec![0u8; (width * height * 4) as usize];
    for y in 0..height {
        let yf = y as f32 / height as f32;
        for x in 0..width {
            let xf = x as f32 / width as f32;
            let r = (18.0 + 28.0 * (1.0 - yf) + 14.0 * xf).clamp(0.0, 255.0) as u8;
            let g = (48.0 + 108.0 * (1.0 - yf) + 32.0 * (1.0 - xf)).clamp(0.0, 255.0) as u8;
            let b = (72.0 + 132.0 * (1.0 - yf * 0.6)).clamp(0.0, 255.0) as u8;
            let idx = ((y * width + x) * 4) as usize;
            bgra[idx] = b;
            bgra[idx + 1] = g;
            bgra[idx + 2] = r;
            bgra[idx + 3] = 255;
        }
    }
    let buf = RgbaImage::from_raw(width, height, bgra).expect("valid preview frame dimensions");
    Arc::new(RenderImage::new(smallvec![Frame::new(buf)]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use openh264::{encoder::Encoder, formats::YUVBuffer};

    #[test]
    fn yuv420_to_bgra_maps_white_and_black_cleanly() {
        let y_white = vec![235u8; 4];
        let uv_mid = vec![128u8; 1];
        let mut out = vec![0u8; 16];
        yuv420_to_bgra(&y_white, &uv_mid, &uv_mid, (2, 1, 1), 2, 2, &mut out);
        assert_eq!(&out[0..4], &[255, 255, 255, 255]);

        let y_black = vec![16u8; 4];
        yuv420_to_bgra(&y_black, &uv_mid, &uv_mid, (2, 1, 1), 2, 2, &mut out);
        assert_eq!(&out[0..4], &[0, 0, 0, 255]);
    }

    #[test]
    fn avx2_and_scalar_yuv420_to_bgra_match_for_non_16_aligned_width() {
        // 1220 is Xiaomi 17 Pro's exact stream width (1220 % 16 == 4).
        let w = 1220usize;
        let h = 8usize;
        let y: Vec<u8> = (0..w * h).map(|i| ((i * 7) % 220 + 16) as u8).collect();
        let u: Vec<u8> = (0..(w / 2) * (h / 2))
            .map(|i| ((i * 11) % 200 + 28) as u8)
            .collect();
        let v: Vec<u8> = (0..(w / 2) * (h / 2))
            .map(|i| ((i * 13) % 200 + 28) as u8)
            .collect();

        let mut fast = vec![0u8; w * h * 4];
        let mut scalar = vec![0u8; w * h * 4];
        yuv420_to_bgra(&y, &u, &v, (w, w / 2, w / 2), w, h, &mut fast);
        yuv420_to_bgra_scalar(&y, &u, &v, (w, w / 2, w / 2), w, h, &mut scalar);
        assert_eq!(fast, scalar, "AVX2 and scalar BGRA outputs must match bit-for-bit");

        // Verify extreme full-range values (0 and 255) never overflow signed i16 lanes in AVX2.
        let y_max = vec![255u8; 32 * 2];
        let uv_max = vec![255u8; 16];
        let mut out_max_fast = vec![0u8; 32 * 2 * 4];
        let mut out_max_scalar = vec![0u8; 32 * 2 * 4];
        yuv420_to_bgra(&y_max, &uv_max, &uv_max, (32, 16, 16), 32, 2, &mut out_max_fast);
        yuv420_to_bgra_scalar(&y_max, &uv_max, &uv_max, (32, 16, 16), 32, 2, &mut out_max_scalar);
        assert_eq!(out_max_fast, out_max_scalar);

        let mut half = vec![0u8; (w / 2) * (h / 2) * 4];
        let mut half_scalar = vec![0u8; (w / 2) * (h / 2) * 4];
        yuv420_to_bgra_half(&y, &u, &v, (w, w / 2, w / 2), w, h, &mut half);
        yuv420_to_bgra_half_scalar(&y, &u, &v, (w, w / 2, w / 2), w, h, &mut half_scalar);
        assert_eq!(half.len(), 610 * 4 * 4);
        assert_eq!(
            half, half_scalar,
            "AVX2 and scalar 2x2 half-res BGRA outputs must match bit-for-bit"
        );
        assert!(half.chunks_exact(4).all(|px| px[3] == 255));
    }

    #[test]
    fn openh264_roundtrip_multi_frame_without_premature_flush() {
        let mut encoder = Encoder::new().expect("encoder init");
        let w = 160usize;
        let h = 120usize;
        let mut encoded_aus = Vec::new();

        for step in 0..3u8 {
            let mut rgb = vec![0u8; w * h * 3];
            for px in rgb.chunks_exact_mut(3) {
                px[0] = 40 + step * 50;
                px[1] = 100;
                px[2] = 180;
            }
            let yuv = YUVBuffer::from_rgb_source(openh264::formats::RgbSliceU8::new(&rgb, (w, h)));
            let bs = encoder.encode(&yuv).expect("encode frame");
            encoded_aus.push(bs.to_vec());
        }

        let mut pipeline = VideoPipeline::new().expect("pipeline init");
        let res = pipeline.decode_access_units(&encoded_aus, 1200);
        assert!(!res.need_keyframe);
        assert_eq!(res.decoded_count, 3);
        let frame = res.frame.expect("newest decoded frame must be returned");
        assert_eq!((frame.width, frame.height), (w as u32, h as u32));
    }

    #[test]
    fn adaptive_half_res_respects_physical_viewport_sharpness() {
        // Xiaomi 17 Pro 1220x2656 -> half height is 1328px:
        // - 1080p maximized (~992px stage): uses 2x2 half-res (still 1.34x supersampled).
        assert!(should_use_half_res(1220, 2656, 992));
        // - 1440p / 4K maximized (1352px / 2000px stage): stays native full-res.
        assert!(!should_use_half_res(1220, 2656, 1352));
        assert!(!should_use_half_res(1220, 2656, 2000));
        // 1440x3200 -> half height is 1600px: half-res on 1440p, full-res on 4K.
        assert!(should_use_half_res(1440, 3200, 1352));
        assert!(!should_use_half_res(1440, 3200, 2000));
    }

    #[test]
    #[ignore = "manual release-mode micro-benchmark"]
    fn bench_1220x2656_yuv_to_bgra() {
        let (w, h) = (1220usize, 2656usize);
        let y = vec![180u8; w * h];
        let u = vec![110u8; (w / 2) * (h / 2)];
        let v = vec![145u8; (w / 2) * (h / 2)];
        let mut full = vec![0u8; w * h * 4];
        let mut half = vec![0u8; (w / 2) * (h / 2) * 4];
        let iters = 60u32;

        let t0 = std::time::Instant::now();
        for _ in 0..iters {
            yuv420_to_bgra_scalar(&y, &u, &v, (w, w / 2, w / 2), w, h, &mut full);
        }
        let scalar_ms = t0.elapsed().as_secs_f64() * 1000.0 / f64::from(iters);

        let t1 = std::time::Instant::now();
        for _ in 0..iters {
            yuv420_to_bgra(&y, &u, &v, (w, w / 2, w / 2), w, h, &mut full);
        }
        let avx2_full_ms = t1.elapsed().as_secs_f64() * 1000.0 / f64::from(iters);

        let t2 = std::time::Instant::now();
        for _ in 0..iters {
            yuv420_to_bgra_half(&y, &u, &v, (w, w / 2, w / 2), w, h, &mut half);
        }
        let avx2_half_ms = t2.elapsed().as_secs_f64() * 1000.0 / f64::from(iters);

        println!(
            "1220x2656 avg/frame ({iters} iters): scalar={scalar_ms:.2}ms, avx2_full={avx2_full_ms:.2}ms, avx2_half={avx2_half_ms:.2}ms"
        );
    }
}
