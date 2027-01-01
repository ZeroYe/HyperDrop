//! Zero-dependency MPEG-2 Transport Stream (188-byte packet) demuxer for WFD RTSP/RTP streams.
//! Automatically discovers both the H.264 video PID (`0x1B`, fallback `0x1011`) and the AAC/LPCM
//! audio PID (`0x0F` / `0x83`, fallback `0x1100`) from PAT/PMT, tracks per-stream Continuity
//! Counters, and emits Annex-B video Access Units and audio PES payloads with minimal latency.

const TS_PACKET_LEN: usize = 188;
const TS_SYNC_BYTE: u8 = 0x47;
const PAT_PID: u16 = 0x0000;
const WFD_DEFAULT_VIDEO_PID: u16 = 0x1011;
const WFD_DEFAULT_AUDIO_PID: u16 = 0x1100;
const STREAM_TYPE_H264: u8 = 0x1B;
const STREAM_TYPE_AAC_ADTS: u8 = 0x0F;
const STREAM_TYPE_WFD_LPCM: u8 = 0x83;
const MAX_VIDEO_PES_BUFFER_BYTES: usize = 4 * 1024 * 1024;
const MAX_AUDIO_PES_BUFFER_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioCodec {
    AacAdts,
    WfdLpcm,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioAccessUnit {
    pub codec: AudioCodec,
    pub data: Vec<u8>,
}

#[derive(Default)]
pub struct DemuxOutput {
    pub access_units: Vec<Vec<u8>>,
    pub audio_units: Vec<AudioAccessUnit>,
    pub discontinuity: bool,
}

pub struct TsVideoDemuxer {
    pmt_pid: Option<u16>,
    video_pid: Option<u16>,
    audio_pid: Option<u16>,
    pes_buf: Vec<u8>,
    pes_expected_len: Option<usize>,
    in_pes: bool,
    pes_corrupted: bool,
    last_video_cc: Option<u8>,
    audio_pes_buf: Vec<u8>,
    audio_pes_expected_len: Option<usize>,
    in_audio_pes: bool,
    audio_pes_corrupted: bool,
    last_audio_cc: Option<u8>,
    remainder: Vec<u8>,
}

impl Default for TsVideoDemuxer {
    fn default() -> Self {
        Self {
            pmt_pid: None,
            video_pid: None,
            audio_pid: None,
            pes_buf: Vec::with_capacity(256 * 1024),
            pes_expected_len: None,
            in_pes: false,
            pes_corrupted: false,
            last_video_cc: None,
            audio_pes_buf: Vec::with_capacity(8 * 1024),
            audio_pes_expected_len: None,
            in_audio_pes: false,
            audio_pes_corrupted: false,
            last_audio_cc: None,
            remainder: Vec::with_capacity(TS_PACKET_LEN),
        }
    }
}

impl TsVideoDemuxer {
    /// Feed raw MPEG-TS bytes (1..N 188-byte packets from WFD RTP) and return any completed
    /// H.264 Annex-B video access units, audio access units, and whether a video CC discontinuity occurred.
    pub fn push(&mut self, data: &[u8]) -> DemuxOutput {
        let mut output = DemuxOutput::default();
        let combined: &[u8];
        let mut scratch;
        if self.remainder.is_empty() {
            combined = data;
        } else {
            scratch = std::mem::take(&mut self.remainder);
            scratch.extend_from_slice(data);
            combined = &scratch;
        }

        let mut offset = 0usize;
        while offset + TS_PACKET_LEN <= combined.len() {
            if combined[offset] != TS_SYNC_BYTE {
                if let Some(rel) = combined[offset..].iter().position(|&b| b == TS_SYNC_BYTE) {
                    offset += rel;
                    if offset + TS_PACKET_LEN > combined.len() {
                        break;
                    }
                } else {
                    offset = combined.len();
                    break;
                }
            }
            let pkt = &combined[offset..offset + TS_PACKET_LEN];
            self.handle_packet(pkt, &mut output);
            offset += TS_PACKET_LEN;
        }

        if offset < combined.len() {
            self.remainder.extend_from_slice(&combined[offset..]);
            if self.remainder.len() > TS_PACKET_LEN * 4 {
                self.remainder.clear();
            }
        }
        output
    }

    /// Returns true if an uncorrupted video PES packet is currently buffered and ready for
    /// idle-timeout flushing (critical for variable-frame-rate phone screen mirroring).
    pub fn has_pending_pes(&self) -> bool {
        self.in_pes && !self.pes_corrupted && !self.pes_buf.is_empty()
    }

    /// Flush any currently buffered video access unit immediately (e.g. on VFR idle timeout).
    pub fn flush(&mut self) -> Option<Vec<u8>> {
        if !self.in_pes || self.pes_corrupted || self.pes_buf.is_empty() {
            self.in_pes = false;
            self.pes_corrupted = false;
            self.pes_expected_len = None;
            self.pes_buf.clear();
            return None;
        }
        self.in_pes = false;
        self.pes_expected_len = None;
        let raw = std::mem::take(&mut self.pes_buf);
        strip_video_pes_header(&raw)
    }

    /// Reset partial PES state after an upstream RTP sequence gap or channel overflow.
    pub fn reset_pes(&mut self) {
        self.pes_buf.clear();
        self.pes_expected_len = None;
        self.in_pes = false;
        self.pes_corrupted = false;
        self.last_video_cc = None;
        self.audio_pes_buf.clear();
        self.audio_pes_expected_len = None;
        self.in_audio_pes = false;
        self.audio_pes_corrupted = false;
        self.last_audio_cc = None;
        self.remainder.clear();
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn video_pid(&self) -> Option<u16> {
        self.video_pid
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn audio_pid(&self) -> Option<u16> {
        self.audio_pid
    }

    fn handle_packet(&mut self, pkt: &[u8], out: &mut DemuxOutput) {
        let tei = (pkt[1] & 0x80) != 0;
        let pusi = (pkt[1] & 0x40) != 0;
        let pid = (((pkt[1] & 0x1F) as u16) << 8) | (pkt[2] as u16);
        let afc = (pkt[3] >> 4) & 0x03;
        let cc = pkt[3] & 0x0F;

        if tei {
            if self.is_video_pid(pid) {
                self.pes_corrupted = true;
                self.pes_buf.clear();
                self.pes_expected_len = None;
                out.discontinuity = true;
            } else if self.is_audio_pid(pid) {
                self.audio_pes_corrupted = true;
                self.audio_pes_buf.clear();
                self.audio_pes_expected_len = None;
            }
            return;
        }
        if afc == 0 || afc == 2 {
            return;
        }

        let mut payload_start = 4usize;
        if afc == 3 {
            let af_len = pkt[4] as usize;
            payload_start = 5 + af_len;
            if payload_start >= TS_PACKET_LEN {
                return;
            }
        }
        let payload = &pkt[payload_start..];
        if payload.is_empty() {
            return;
        }

        if pid == PAT_PID {
            self.parse_pat(payload, pusi);
            return;
        }
        if Some(pid) == self.pmt_pid {
            self.parse_pmt(payload, pusi);
            return;
        }
        if self.is_video_pid(pid) {
            self.handle_video_packet(pusi, cc, payload, out);
            return;
        }
        if self.is_audio_pid(pid) {
            self.handle_audio_packet(pusi, cc, payload, out);
        }
    }

    fn handle_video_packet(&mut self, pusi: bool, cc: u8, payload: &[u8], out: &mut DemuxOutput) {
        // Track MPEG-2 TS Continuity Counter for the video elementary stream.
        if let Some(prev_cc) = self.last_video_cc {
            if cc == prev_cc {
                // Spec allows identical CC for duplicate TS packet; skip without corrupting.
                return;
            }
            let expected = (prev_cc + 1) & 0x0F;
            if cc != expected {
                out.discontinuity = true;
                // Previous in-flight PES may have lost trailing packets; never emit it.
                self.pes_buf.clear();
                self.pes_expected_len = None;
                self.in_pes = false;
                if !pusi {
                    // Lost packets inside the current frame — discard and wait for next PUSI.
                    self.pes_corrupted = true;
                    self.last_video_cc = Some(cc);
                    return;
                }
            }
        }
        self.last_video_cc = Some(cc);

        if pusi {
            if self.in_pes
                && !self.pes_corrupted
                && !self.pes_buf.is_empty()
                && let Some(es) = strip_video_pes_header(&self.pes_buf)
            {
                out.access_units.push(es);
            }
            self.pes_buf.clear();
            self.pes_expected_len = None;
            self.in_pes = true;
            self.pes_corrupted = false;
        }

        if self.in_pes && !self.pes_corrupted {
            if self.pes_buf.len() + payload.len() > MAX_VIDEO_PES_BUFFER_BYTES {
                self.pes_buf.clear();
                self.pes_expected_len = None;
                self.in_pes = false;
                self.pes_corrupted = true;
                out.discontinuity = true;
                return;
            }
            self.pes_buf.extend_from_slice(payload);

            // If the PES header declares a non-zero packet_length, emit with 0ms latency as soon
            // as all declared bytes have arrived rather than waiting for the next PUSI.
            if self.pes_expected_len.is_none()
                && self.pes_buf.len() >= 6
                && self.pes_buf[0] == 0x00
                && self.pes_buf[1] == 0x00
                && self.pes_buf[2] == 0x01
            {
                let declared = u16::from_be_bytes([self.pes_buf[4], self.pes_buf[5]]) as usize;
                if declared > 0 {
                    self.pes_expected_len = Some(6 + declared);
                }
            }

            if let Some(expected) = self.pes_expected_len
                && self.pes_buf.len() >= expected
            {
                if let Some(es) = strip_video_pes_header(&self.pes_buf[..expected]) {
                    out.access_units.push(es);
                }
                self.pes_buf.clear();
                self.pes_expected_len = None;
                self.in_pes = false;
            }
        }
    }

    fn handle_audio_packet(&mut self, pusi: bool, cc: u8, payload: &[u8], out: &mut DemuxOutput) {
        // Track Continuity Counter independently for audio — never trigger video IDR recovery on
        // an audio-only packet drop.
        if let Some(prev_cc) = self.last_audio_cc {
            if cc == prev_cc {
                return;
            }
            let expected = (prev_cc + 1) & 0x0F;
            if cc != expected {
                self.audio_pes_buf.clear();
                self.audio_pes_expected_len = None;
                self.in_audio_pes = false;
                if !pusi {
                    self.audio_pes_corrupted = true;
                    self.last_audio_cc = Some(cc);
                    return;
                }
            }
        }
        self.last_audio_cc = Some(cc);

        if pusi {
            if self.in_audio_pes
                && !self.audio_pes_corrupted
                && !self.audio_pes_buf.is_empty()
                && let Some((codec, data)) = strip_audio_pes_header(&self.audio_pes_buf)
            {
                out.audio_units.push(AudioAccessUnit { codec, data });
            }
            self.audio_pes_buf.clear();
            self.audio_pes_expected_len = None;
            self.in_audio_pes = true;
            self.audio_pes_corrupted = false;
        }

        if self.in_audio_pes && !self.audio_pes_corrupted {
            if self.audio_pes_buf.len() + payload.len() > MAX_AUDIO_PES_BUFFER_BYTES {
                self.audio_pes_buf.clear();
                self.audio_pes_expected_len = None;
                self.in_audio_pes = false;
                self.audio_pes_corrupted = true;
                return;
            }
            self.audio_pes_buf.extend_from_slice(payload);

            if self.audio_pes_expected_len.is_none()
                && self.audio_pes_buf.len() >= 6
                && self.audio_pes_buf[0] == 0x00
                && self.audio_pes_buf[1] == 0x00
                && self.audio_pes_buf[2] == 0x01
            {
                let declared =
                    u16::from_be_bytes([self.audio_pes_buf[4], self.audio_pes_buf[5]]) as usize;
                if declared > 0 {
                    self.audio_pes_expected_len = Some(6 + declared);
                }
            }

            if let Some(expected) = self.audio_pes_expected_len
                && self.audio_pes_buf.len() >= expected
            {
                if let Some((codec, data)) = strip_audio_pes_header(&self.audio_pes_buf[..expected])
                {
                    out.audio_units.push(AudioAccessUnit { codec, data });
                }
                self.audio_pes_buf.clear();
                self.audio_pes_expected_len = None;
                self.in_audio_pes = false;
            }
        }
    }

    fn is_video_pid(&self, pid: u16) -> bool {
        match self.video_pid {
            Some(vpid) => pid == vpid,
            None => pid == WFD_DEFAULT_VIDEO_PID,
        }
    }

    fn is_audio_pid(&self, pid: u16) -> bool {
        match self.audio_pid {
            Some(apid) => pid == apid,
            None => pid == WFD_DEFAULT_AUDIO_PID && self.video_pid != Some(WFD_DEFAULT_AUDIO_PID),
        }
    }

    fn parse_pat(&mut self, payload: &[u8], pusi: bool) {
        if !pusi || payload.is_empty() {
            return;
        }
        let ptr = payload[0] as usize;
        let start = 1 + ptr;
        if start + 8 > payload.len() {
            return;
        }
        let sec = &payload[start..];
        if sec[0] != 0x00 {
            return;
        }
        let sec_len = ((((sec[1] & 0x0F) as usize) << 8) | (sec[2] as usize)).min(sec.len() - 3);
        let body_end = (3 + sec_len).saturating_sub(4); // exclude 4-byte CRC32
        let mut i = 8usize;
        while i + 4 <= body_end && i + 4 <= sec.len() {
            let program_num = u16::from_be_bytes([sec[i], sec[i + 1]]);
            let pid = (((sec[i + 2] & 0x1F) as u16) << 8) | (sec[i + 3] as u16);
            if program_num != 0 {
                self.pmt_pid = Some(pid);
                break;
            }
            i += 4;
        }
    }

    fn parse_pmt(&mut self, payload: &[u8], pusi: bool) {
        if !pusi || payload.is_empty() {
            return;
        }
        let ptr = payload[0] as usize;
        let start = 1 + ptr;
        if start + 12 > payload.len() {
            return;
        }
        let sec = &payload[start..];
        if sec[0] != 0x02 {
            return;
        }
        let sec_len = ((((sec[1] & 0x0F) as usize) << 8) | (sec[2] as usize)).min(sec.len() - 3);
        let body_end = (3 + sec_len).saturating_sub(4);
        let prog_info_len = (((sec[10] & 0x0F) as usize) << 8) | (sec[11] as usize);
        let mut i = 12 + prog_info_len;
        let prev_v = self.video_pid;
        let prev_a = self.audio_pid;
        let mut discovered = Vec::new();
        while i + 5 <= body_end && i + 5 <= sec.len() {
            let stream_type = sec[i];
            let es_pid = (((sec[i + 1] & 0x1F) as u16) << 8) | (sec[i + 2] as u16);
            let es_info_len = (((sec[i + 3] & 0x0F) as usize) << 8) | (sec[i + 4] as usize);
            discovered.push((stream_type, es_pid));
            match stream_type {
                STREAM_TYPE_H264 => {
                    self.video_pid = Some(es_pid);
                }
                STREAM_TYPE_AAC_ADTS | STREAM_TYPE_WFD_LPCM => {
                    self.audio_pid = Some(es_pid);
                }
                _ => {}
            }
            i += 5 + es_info_len;
        }
        if self.video_pid != prev_v || self.audio_pid != prev_a {
            tracing::info!(
                "[ts] PMT streams={discovered:02x?} selected video_pid={:04x?} audio_pid={:04x?}",
                self.video_pid,
                self.audio_pid
            );
        }
    }
}

fn strip_video_pes_header(pes: &[u8]) -> Option<Vec<u8>> {
    if pes.len() < 9 || pes[0] != 0x00 || pes[1] != 0x00 || pes[2] != 0x01 {
        return None;
    }
    let stream_id = pes[3];
    // Video streams are 0xE0..=0xEF.
    if !(0xE0..=0xEF).contains(&stream_id) {
        return None;
    }
    let hdr_data_len = pes[8] as usize;
    let payload_off = 9 + hdr_data_len;
    if payload_off >= pes.len() {
        return None;
    }
    Some(pes[payload_off..].to_vec())
}

fn strip_audio_pes_header(pes: &[u8]) -> Option<(AudioCodec, Vec<u8>)> {
    if pes.len() < 9 || pes[0] != 0x00 || pes[1] != 0x00 || pes[2] != 0x01 {
        return None;
    }
    let stream_id = pes[3];
    let codec = if (0xC0..=0xDF).contains(&stream_id) {
        AudioCodec::AacAdts
    } else if stream_id == 0xBD {
        AudioCodec::WfdLpcm
    } else {
        return None;
    };
    let hdr_data_len = pes[8] as usize;
    let payload_off = 9 + hdr_data_len;
    if payload_off >= pes.len() {
        return None;
    }
    Some((codec, pes[payload_off..].to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_ts_packet(pid: u16, pusi: bool, cc: u8, payload: &[u8]) -> [u8; TS_PACKET_LEN] {
        let mut pkt = [0xFFu8; TS_PACKET_LEN];
        pkt[0] = TS_SYNC_BYTE;
        pkt[1] = (if pusi { 0x40 } else { 0x00 }) | ((pid >> 8) as u8 & 0x1F);
        pkt[2] = (pid & 0xFF) as u8;
        let avail = TS_PACKET_LEN - 4;
        if payload.len() >= avail {
            pkt[3] = 0x10 | (cc & 0x0F); // payload only
            pkt[4..].copy_from_slice(&payload[..avail]);
        } else {
            let pad_total = avail - payload.len();
            if pad_total == 1 {
                pkt[3] = 0x30 | (cc & 0x0F);
                pkt[4] = 0; // 0 stuffing bytes, 1 byte adaptation_field_length
                pkt[5..5 + payload.len()].copy_from_slice(payload);
            } else {
                pkt[3] = 0x30 | (cc & 0x0F);
                pkt[4] = (pad_total - 1) as u8;
                pkt[5] = 0x00; // flags
                let start = 4 + pad_total;
                pkt[start..start + payload.len()].copy_from_slice(payload);
            }
        }
        pkt
    }

    #[test]
    fn demuxes_pat_pmt_and_reassembles_h264_access_units() {
        let pat_sec = [
            0x00, 0x00, 0xB0, 0x0D, 0x00, 0x01, 0xC1, 0x00, 0x00, 0x00, 0x01, 0xE1, 0x00, 0x00,
            0x00, 0x00, 0x00,
        ];
        let pmt_sec = [
            0x00, 0x02, 0xB0, 0x12, 0x00, 0x01, 0xC1, 0x00, 0x00, 0xE1, 0x23, 0xF0, 0x00, 0x1B,
            0xE1, 0x23, 0xF0, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];

        let mut pes1 = vec![0x00, 0x00, 0x01, 0xE0, 0x00, 0x00, 0x80, 0x00, 0x00];
        let nalu1 = [0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1F];
        pes1.extend_from_slice(&nalu1);

        let mut pes2 = vec![0x00, 0x00, 0x01, 0xE0, 0x00, 0x00, 0x80, 0x00, 0x00];
        let nalu2 = [0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84];
        pes2.extend_from_slice(&nalu2);

        let mut stream = Vec::new();
        stream.extend_from_slice(&make_ts_packet(0x0000, true, 0, &pat_sec));
        stream.extend_from_slice(&make_ts_packet(0x0100, true, 0, &pmt_sec));
        stream.extend_from_slice(&make_ts_packet(0x0123, true, 0, &pes1));
        stream.extend_from_slice(&make_ts_packet(0x0123, true, 1, &pes2));

        let mut demux = TsVideoDemuxer::default();
        let out = demux.push(&stream);
        assert!(!out.discontinuity);
        assert_eq!(demux.video_pid(), Some(0x0123));
        assert!(demux.has_pending_pes());
        let mut units = out.access_units;
        if let Some(last) = demux.flush() {
            units.push(last);
        }
        assert!(!demux.has_pending_pes());
        assert_eq!(units.len(), 2);
        assert_eq!(units[0], nalu1);
        assert_eq!(units[1], nalu2);
    }

    #[test]
    fn demuxes_video_and_aac_audio_pids_independently() {
        let pat_sec = [
            0x00, 0x00, 0xB0, 0x0D, 0x00, 0x01, 0xC1, 0x00, 0x00, 0x00, 0x01, 0xE1, 0x00, 0x00,
            0x00, 0x00, 0x00,
        ];
        // PMT with both H.264 video (0x1011) and ADTS AAC audio (0x1100).
        let pmt_sec = [
            0x00, 0x02, 0xB0, 0x17, 0x00, 0x01, 0xC1, 0x00, 0x00, 0xF0, 0x11, 0xF0, 0x00, //
            0x1B, 0xF0, 0x11, 0xF0, 0x00, // H.264 on 0x1011
            0x0F, 0xF1, 0x00, 0xF0, 0x00, // AAC ADTS on 0x1100
            0x00, 0x00, 0x00, 0x00,
        ];

        let adts_payload = [0xFF, 0xF1, 0x4C, 0x80, 0x01, 0xBF, 0xFC, 0x21, 0x10, 0x04, 0x60, 0x8C, 0x1C];
        let a_len = (3 + adts_payload.len()) as u16;
        let mut audio_pes = vec![
            0x00,
            0x00,
            0x01,
            0xC0,
            (a_len >> 8) as u8,
            (a_len & 0xFF) as u8,
            0x80,
            0x00,
            0x00,
        ];
        audio_pes.extend_from_slice(&adts_payload);

        let nalu = [0x00, 0x00, 0x00, 0x01, 0x65, 0xAA];
        let v_len = (3 + nalu.len()) as u16;
        let mut video_pes = vec![
            0x00,
            0x00,
            0x01,
            0xE0,
            (v_len >> 8) as u8,
            (v_len & 0xFF) as u8,
            0x80,
            0x00,
            0x00,
        ];
        video_pes.extend_from_slice(&nalu);

        let mut stream = Vec::new();
        stream.extend_from_slice(&make_ts_packet(0x0000, true, 0, &pat_sec));
        stream.extend_from_slice(&make_ts_packet(0x0100, true, 0, &pmt_sec));
        stream.extend_from_slice(&make_ts_packet(0x1011, true, 0, &video_pes));
        stream.extend_from_slice(&make_ts_packet(0x1100, true, 0, &audio_pes));
        // Audio CC jump (0 -> 3) must NOT flag video discontinuity!
        stream.extend_from_slice(&make_ts_packet(0x1100, true, 3, &audio_pes));

        let mut demux = TsVideoDemuxer::default();
        let out = demux.push(&stream);
        assert!(!out.discontinuity);
        assert_eq!(demux.video_pid(), Some(0x1011));
        assert_eq!(demux.audio_pid(), Some(0x1100));
        assert_eq!(out.access_units, vec![nalu.to_vec()]);
        assert_eq!(out.audio_units.len(), 2);
        assert_eq!(out.audio_units[0].codec, AudioCodec::AacAdts);
        assert_eq!(out.audio_units[0].data, adts_payload);
    }

    #[test]
    fn emits_immediately_when_pes_length_declared_and_flags_cc_gap() {
        let nalu = [0x00, 0x00, 0x00, 0x01, 0x65, 0x11, 0x22, 0x33];
        let declared_len = (3 + nalu.len()) as u16;
        let mut pes = vec![
            0x00,
            0x00,
            0x01,
            0xE0,
            (declared_len >> 8) as u8,
            (declared_len & 0xFF) as u8,
            0x80,
            0x00,
            0x00,
        ];
        pes.extend_from_slice(&nalu);

        let mut demux = TsVideoDemuxer::default();
        let out = demux.push(&make_ts_packet(WFD_DEFAULT_VIDEO_PID, true, 0, &pes));
        assert!(!out.discontinuity);
        // Must emit immediately without needing a second PUSI or flush()!
        assert_eq!(out.access_units.len(), 1);
        assert_eq!(out.access_units[0], nalu);
        assert!(!demux.has_pending_pes());

        // Now start a multi-packet PES (length=0) and inject a CC gap (1 -> 3).
        let pes_start = [0x00, 0x00, 0x01, 0xE0, 0x00, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x01, 0x41];
        let out1 = demux.push(&make_ts_packet(WFD_DEFAULT_VIDEO_PID, true, 1, &pes_start));
        assert!(!out1.discontinuity);
        assert!(demux.has_pending_pes());

        let out2 = demux.push(&make_ts_packet(WFD_DEFAULT_VIDEO_PID, false, 3, &[0xAA, 0xBB]));
        assert!(out2.discontinuity);
        assert!(!demux.has_pending_pes());
        assert!(demux.flush().is_none());

        // Start another PES (CC=4), then drop trailing packet (skip CC=5) and arrive on PUSI (CC=6):
        // the truncated previous PES must NOT be emitted, while the new PUSI PES starts cleanly.
        let out3 = demux.push(&make_ts_packet(WFD_DEFAULT_VIDEO_PID, true, 4, &pes_start));
        assert!(!out3.discontinuity);
        assert!(demux.has_pending_pes());
        let pes_next = [0x00, 0x00, 0x01, 0xE0, 0x00, 0x00, 0x80, 0x00, 0x00, 0x00, 0x00, 0x01, 0x65];
        let out4 = demux.push(&make_ts_packet(WFD_DEFAULT_VIDEO_PID, true, 6, &pes_next));
        assert!(out4.discontinuity);
        assert!(out4.access_units.is_empty());
        assert_eq!(demux.flush().as_deref(), Some(&[0x00, 0x00, 0x01, 0x65][..]));
    }
}
