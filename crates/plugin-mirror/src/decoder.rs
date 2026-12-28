//! Real-time OpenH264 Annex-B video decoder converting YUV420 directly into GPUI BGRA `RenderImage`.
use crate::ts_demux::TsVideoDemuxer;
use anyhow::{Context, Result};
use gpui_kit::RenderImage;
use image::{Frame, RgbaImage};
use openh264::{decoder::Decoder, formats::YUVSource};
use smallvec::smallvec;
use std::sync::Arc;

pub struct DecodedFrame {
    pub image: Arc<RenderImage>,
    pub width: u32,
    pub height: u32,
}

pub struct VideoPipeline {
    demuxer: TsVideoDemuxer,
    decoder: Decoder,
    bgra_scratch: Vec<u8>,
}

impl VideoPipeline {
    pub fn new() -> Result<Self> {
        let decoder = Decoder::new().context("初始化 OpenH264 解码器失败")?;
        Ok(Self {
            demuxer: TsVideoDemuxer::default(),
            decoder,
            bgra_scratch: Vec::new(),
        })
    }

    /// Feed raw MPEG-TS bytes from WFD RTP and return the newest decoded frame (if any).
    pub fn push_ts(&mut self, ts_bytes: &[u8]) -> Option<DecodedFrame> {
        let units = self.demuxer.push(ts_bytes);
        let mut latest = None;
        for au in units {
            if let Some(frame) = self.decode_annex_b(&au) {
                latest = Some(frame);
            }
        }
        latest
    }

    /// Decode an Annex-B H.264 access unit into a GPUI BGRA `RenderImage`.
    pub fn decode_annex_b(&mut self, annex_b: &[u8]) -> Option<DecodedFrame> {
        let mut latest = None;
        for packet in openh264::nal_units(annex_b) {
            if let Ok(Some(yuv)) = self.decoder.decode(packet) {
                let (w, h) = yuv.dimensions();
                if w == 0 || h == 0 {
                    continue;
                }
                let needed = w * h * 4;
                if self.bgra_scratch.len() != needed {
                    self.bgra_scratch.resize(needed, 255);
                }
                yuv420_to_bgra(
                    yuv.y(),
                    yuv.u(),
                    yuv.v(),
                    yuv.strides(),
                    w,
                    h,
                    &mut self.bgra_scratch,
                );
                if let Some(buf) = RgbaImage::from_raw(w as u32, h as u32, self.bgra_scratch.clone())
                {
                    let img = Arc::new(RenderImage::new(smallvec![Frame::new(buf)]));
                    latest = Some(DecodedFrame {
                        image: img,
                        width: w as u32,
                        height: h as u32,
                    });
                }
            }
        }
        latest
    }
}

/// Fast integer BT.601 YUV420p -> BGRA8 conversion matching GPUI's `RenderImage` pixel layout.
pub fn yuv420_to_bgra(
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
        let y_row = &y_plane[row * sy..];
        let u_row = &u_plane[(row >> 1) * su..];
        let v_row = &v_plane[(row >> 1) * sv..];
        let dst_row = &mut out_bgra[row * width * 4..(row + 1) * width * 4];
        for col in 0..width {
            let y = y_row[col] as i32 - 16;
            let u = u_row[col >> 1] as i32 - 128;
            let v = v_row[col >> 1] as i32 - 128;

            let c = (298 * y).max(0);
            let r = ((c + 409 * v + 128) >> 8).clamp(0, 255) as u8;
            let g = ((c - 100 * u - 208 * v + 128) >> 8).clamp(0, 255) as u8;
            let b = ((c + 516 * u + 128) >> 8).clamp(0, 255) as u8;

            let o = col * 4;
            dst_row[o] = b;
            dst_row[o + 1] = g;
            dst_row[o + 2] = r;
            dst_row[o + 3] = 255;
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
            // Subtle HyperOS-inspired teal/ocean gradient wallpaper.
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
    fn openh264_decoder_initializes_cleanly() {
        let _pipeline = VideoPipeline::new().expect("OpenH264 decoder must initialize");
    }
}
