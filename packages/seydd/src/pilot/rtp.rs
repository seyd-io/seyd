// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! Encoded pictures to RTP: RFC 6184 for H.264, RFC 7798 for H.265. The reverse
//! of [`crate::input::rtp`]. Nothing is decoded and nothing waits.

use crate::input::Codec;

/// What fits an Ethernet frame with room for a tunnel's own headers.
const MAX_PAYLOAD: usize = 1380;
const PAYLOAD_TYPE: u8 = 96;

pub struct Packetizer {
    codec: Codec,
    ssrc: u32,
    seq: u16,
}

impl Packetizer {
    pub fn new(codec: Codec, ssrc: u32) -> Self {
        Self {
            codec,
            ssrc,
            seq: ssrc as u16,
        }
    }

    /// The packets of one picture in Annex B form. `after_gap` leaves a hole in
    /// the numbering, which is how a receiver learns that a picture is missing.
    pub fn packets(&mut self, picture: &[u8], capture_ts_us: u64, after_gap: bool) -> Vec<Vec<u8>> {
        if after_gap {
            self.seq = self.seq.wrapping_add(1);
        }
        // 90 kHz.
        let ts = (u128::from(capture_ts_us) * 9 / 100) as u32;
        let mut out: Vec<Vec<u8>> = Vec::new();
        for nal in nals(picture) {
            if nal.len() <= MAX_PAYLOAD {
                let p = self.packet(ts, &[nal]);
                out.push(p);
                continue;
            }
            // How long the unit's own header is, its type, and what replaces it.
            let (head, kind, fu): (usize, u8, Vec<u8>) = match self.codec {
                Codec::H264 => (1, nal[0] & 0x1f, vec![nal[0] & 0xe0 | 28]),
                Codec::H265 => (2, nal[0] >> 1 & 0x3f, vec![nal[0] & 0x81 | 49 << 1, nal[1]]),
                // Has no units; refused before this.
                Codec::Mjpeg => return out,
            };
            let pieces = nal[head..].chunks(MAX_PAYLOAD - head - 1);
            let last = pieces.len() - 1;
            for (i, piece) in pieces.enumerate() {
                let mark = u8::from(i == 0) << 7 | u8::from(i == last) << 6;
                let p = self.packet(ts, &[&fu, &[mark | kind], piece]);
                out.push(p);
            }
        }
        if let Some(p) = out.last_mut() {
            p[1] |= 0x80; // the picture ends here
        }
        out
    }

    fn packet(&mut self, ts: u32, parts: &[&[u8]]) -> Vec<u8> {
        let mut p = vec![0x80, PAYLOAD_TYPE];
        p.extend(self.seq.to_be_bytes());
        p.extend(ts.to_be_bytes());
        p.extend(self.ssrc.to_be_bytes());
        parts.iter().for_each(|b| p.extend_from_slice(b));
        self.seq = self.seq.wrapping_add(1);
        p
    }
}

/// The NAL units between the start codes. Units too short to have a header are
/// left out.
fn nals(b: &[u8]) -> Vec<&[u8]> {
    let starts: Vec<usize> = (0..b.len().saturating_sub(2))
        .filter(|&i| b[i..i + 3] == [0, 0, 1])
        .collect();
    let ends = starts.iter().skip(1).copied().chain([b.len()]);
    starts
        .iter()
        .zip(ends)
        .map(|(&s, e)| {
            let nal = &b[s + 3..e];
            // A unit never ends in a zero byte: those belong to the next start code.
            let len = nal.iter().rposition(|&x| x != 0).map_or(0, |i| i + 1);
            &nal[..len]
        })
        .filter(|n| n.len() > 2)
        .collect()
}

/// What a player has to be told, since RTP does not say it.
pub fn sdp(codec: Codec, addr: &str, title: &str) -> String {
    let (host, port) = addr.rsplit_once(':').unwrap_or((addr, "0"));
    let host = host.trim_matches(['[', ']']);
    let family = if host.contains(':') { "IP6" } else { "IP4" };
    // A multicast group in IPv4 needs its reach stated.
    let multicast = host
        .parse::<std::net::Ipv4Addr>()
        .is_ok_and(|a| a.is_multicast());
    let reach = if multicast { "/1" } else { "" };
    let (name, fmtp) = match codec {
        Codec::H264 => ("H264", "a=fmtp:96 packetization-mode=1\r\n"),
        Codec::H265 => ("H265", ""),
        Codec::Mjpeg => ("JPEG", ""),
    };
    let title: String = title.chars().filter(|c| !c.is_control()).collect();
    format!(
        "v=0\r\no=- 0 0 IN {family} {host}\r\ns={title}\r\nc=IN {family} {host}{reach}\r\nt=0 0\r\n\
         m=video {port} RTP/AVP {PAYLOAD_TYPE}\r\na=rtpmap:{PAYLOAD_TYPE} {name}/90000\r\n{fmtp}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::rtp::Depacketizer;

    fn picture(codec: Codec, big: usize) -> Vec<u8> {
        let (sps, pps, idr): (&[u8], &[u8], &[u8]) = match codec {
            Codec::H264 => (&[0x67, 1, 2, 3], &[0x68, 4, 5], &[0x65]),
            Codec::H265 => (&[0x42, 1, 2, 3], &[0x44, 1, 5], &[0x26, 1]),
            Codec::Mjpeg => unreachable!(),
        };
        let mut idr = idr.to_vec();
        idr.extend((0..big).map(|i| (i % 250) as u8 + 1));
        let mut b = Vec::new();
        for n in [sps, pps, &idr] {
            b.extend([0, 0, 0, 1]);
            b.extend(n);
        }
        b
    }

    #[test]
    fn our_own_depacketizer_gets_the_picture_back() {
        for codec in [Codec::H264, Codec::H265] {
            let mut out = Packetizer::new(codec, 0xffff);
            let mut back = Depacketizer::new(codec);
            for (i, big) in [10, 1_377, 1_378, 1_379, 1_380, 1_381, 50_000]
                .into_iter()
                .enumerate()
            {
                let data = picture(codec, big);
                let packets = out.packets(&data, i as u64 * 33_333, false);
                assert!(packets.iter().all(|p| p.len() <= 12 + MAX_PAYLOAD));
                let marked = packets.iter().filter(|p| p[1] & 0x80 != 0).count();
                assert_eq!(marked, 1);
                let got: Vec<_> = packets.iter().filter_map(|p| back.push(p)).collect();
                assert_eq!(got.len(), 1, "{big}");
                assert!(got[0].data[..] == data[..], "{big}");
                assert!(got[0].keyframe && got[0].input_loss == 0);
            }
        }
    }

    #[test]
    fn a_missing_picture_leaves_a_hole_and_time_is_in_90_khz() {
        let mut p = Packetizer::new(Codec::H264, 5);
        let data = [0, 0, 1, 0x41, 9, 9, 9, 0, 0];
        let a = p.packets(&data, 1_000_000, false).remove(0);
        let b = p.packets(&data, 2_000_000, true).remove(0);
        let seq = |p: &[u8]| u16::from_be_bytes([p[2], p[3]]);
        let ts = |p: &[u8]| u32::from_be_bytes(p[4..8].try_into().unwrap());
        assert_eq!(seq(&b) - seq(&a), 2);
        assert_eq!(ts(&b) - ts(&a), 90_000);
        assert_eq!(a[12..], [0x41, 9, 9, 9]);
        assert!(p.packets(&[1, 2, 3], 0, false).is_empty());
    }
}
