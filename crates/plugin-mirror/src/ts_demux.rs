//! Zero-dependency MPEG-2 Transport Stream (188-byte packet) demuxer for WFD RTSP/RTP streams.
//! Automatically discovers the H.264 video PID from PAT/PMT (with standard WFD PID `0x1011` fallback)
//! and reassembles Annex-B Access Units from PES packets.

const TS_PACKET_LEN: usize = 188;
const TS_SYNC_BYTE: u8 = 0x47;
const PAT_PID: u16 = 0x0000;
const WFD_DEFAULT_VIDEO_PID: u16 = 0x1011;
const STREAM_TYPE_H264: u8 = 0x1B;
const MAX_PES_BUFFER_BYTES: usize = 4 * 1024 * 1024;

pub struct TsVideoDemuxer {
    pmt_pid: Option<u16>,
    video_pid: Option<u16>,
    pes_buf: Vec<u8>,
    in_pes: bool,
    remainder: Vec<u8>,
}

impl Default for TsVideoDemuxer {
    fn default() -> Self {
        Self {
            pmt_pid: None,
            video_pid: None,
            pes_buf: Vec::with_capacity(64 * 1024),
            in_pes: false,
            remainder: Vec::with_capacity(TS_PACKET_LEN),
        }
    }
}

impl TsVideoDemuxer {
    /// Feed raw MPEG-TS bytes (typically 1..N 188-byte packets from an RTP payload) and return
    /// zero or more complete H.264 Annex-B access unit byte buffers ready for decoding.
    pub fn push(&mut self, data: &[u8]) -> Vec<Vec<u8>> {
        let mut units = Vec::new();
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
            self.handle_packet(pkt, &mut units);
            offset += TS_PACKET_LEN;
        }

        if offset < combined.len() {
            self.remainder.extend_from_slice(&combined[offset..]);
            if self.remainder.len() > TS_PACKET_LEN * 4 {
                self.remainder.clear();
            }
        }
        units
    }

    /// Flush any currently buffered access unit (e.g., on stream end).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn flush(&mut self) -> Option<Vec<u8>> {
        if !self.in_pes || self.pes_buf.is_empty() {
            return None;
        }
        self.in_pes = false;
        let raw = std::mem::take(&mut self.pes_buf);
        strip_pes_header(&raw)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn video_pid(&self) -> Option<u16> {
        self.video_pid
    }

    fn handle_packet(&mut self, pkt: &[u8], out: &mut Vec<Vec<u8>>) {
        let tei = (pkt[1] & 0x80) != 0;
        if tei {
            return;
        }
        let pusi = (pkt[1] & 0x40) != 0;
        let pid = (((pkt[1] & 0x1F) as u16) << 8) | (pkt[2] as u16);
        let afc = (pkt[3] >> 4) & 0x03;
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

        // Accept either the PMT-discovered video PID or the standard WFD video PID (`0x1011`)
        // before the first PAT/PMT arrives.
        let is_video = match self.video_pid {
            Some(vpid) => pid == vpid,
            None => pid == WFD_DEFAULT_VIDEO_PID,
        };
        if !is_video {
            return;
        }

        if pusi {
            if self.in_pes
                && !self.pes_buf.is_empty()
                && let Some(es) = strip_pes_header(&self.pes_buf)
            {
                out.push(es);
            }
            self.pes_buf.clear();
            self.in_pes = true;
        }

        if self.in_pes {
            if self.pes_buf.len() + payload.len() > MAX_PES_BUFFER_BYTES {
                self.pes_buf.clear();
                self.in_pes = false;
                return;
            }
            self.pes_buf.extend_from_slice(payload);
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
        while i + 5 <= body_end && i + 5 <= sec.len() {
            let stream_type = sec[i];
            let es_pid = (((sec[i + 1] & 0x1F) as u16) << 8) | (sec[i + 2] as u16);
            let es_info_len = (((sec[i + 3] & 0x0F) as usize) << 8) | (sec[i + 4] as usize);
            if stream_type == STREAM_TYPE_H264 {
                self.video_pid = Some(es_pid);
                break;
            }
            i += 5 + es_info_len;
        }
    }
}

fn strip_pes_header(pes: &[u8]) -> Option<Vec<u8>> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn make_ts_packet(pid: u16, pusi: bool, payload: &[u8]) -> [u8; TS_PACKET_LEN] {
        let mut pkt = [0xFFu8; TS_PACKET_LEN];
        pkt[0] = TS_SYNC_BYTE;
        pkt[1] = (if pusi { 0x40 } else { 0x00 }) | ((pid >> 8) as u8 & 0x1F);
        pkt[2] = (pid & 0xFF) as u8;
        let avail = TS_PACKET_LEN - 4;
        if payload.len() >= avail {
            pkt[3] = 0x10; // payload only
            pkt[4..].copy_from_slice(&payload[..avail]);
        } else {
            let pad_total = avail - payload.len();
            if pad_total == 1 {
                pkt[3] = 0x30;
                pkt[4] = 0; // 0 stuffing bytes, 1 byte adaptation_field_length
                pkt[5..5 + payload.len()].copy_from_slice(payload);
            } else {
                pkt[3] = 0x30;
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
        // PAT mapping program 1 -> PMT PID 0x0100
        let pat_sec = [
            0x00, // pointer field
            0x00, 0xB0, 0x0D, // table_id=0, section_length=13
            0x00, 0x01, 0xC1, 0x00, 0x00, // ts_id, ver, sec, last_sec
            0x00, 0x01, 0xE1, 0x00, // program 1 -> PID 0x0100
            0x00, 0x00, 0x00, 0x00, // dummy CRC
        ];
        // PMT mapping H.264 (0x1B) -> ES PID 0x0123
        let pmt_sec = [
            0x00, // pointer field
            0x02, 0xB0, 0x12, // table_id=2, section_length=18
            0x00, 0x01, 0xC1, 0x00, 0x00, // prog_num=1
            0xE1, 0x23, // PCR PID
            0xF0, 0x00, // program_info_len = 0
            0x1B, 0xE1, 0x23, 0xF0, 0x00, // stream_type=0x1B, PID=0x0123
            0x00, 0x00, 0x00, 0x00, // dummy CRC
        ];

        let mut pes1 = vec![0x00, 0x00, 0x01, 0xE0, 0x00, 0x00, 0x80, 0x00, 0x00];
        let nalu1 = [0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1F];
        pes1.extend_from_slice(&nalu1);

        let mut pes2 = vec![0x00, 0x00, 0x01, 0xE0, 0x00, 0x00, 0x80, 0x00, 0x00];
        let nalu2 = [0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84];
        pes2.extend_from_slice(&nalu2);

        let mut stream = Vec::new();
        stream.extend_from_slice(&make_ts_packet(0x0000, true, &pat_sec));
        stream.extend_from_slice(&make_ts_packet(0x0100, true, &pmt_sec));
        stream.extend_from_slice(&make_ts_packet(0x0123, true, &pes1));
        stream.extend_from_slice(&make_ts_packet(0x0123, true, &pes2));

        let mut demux = TsVideoDemuxer::default();
        let mut units = demux.push(&stream);
        if let Some(last) = demux.flush() {
            units.push(last);
        }
        assert_eq!(demux.video_pid(), Some(0x0123));
        assert_eq!(units.len(), 2);
        assert_eq!(units[0], nalu1);
        assert_eq!(units[1], nalu2);
    }
}
