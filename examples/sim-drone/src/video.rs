// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! From RGBA to H.264: the caption, the colours, and an encoder that makes a
//! keyframe when Seyd asks for one and follows the bitrate Seyd asks for.

use crate::render::{H, W};
use openh264::encoder::{
    BitRate, Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod, Profile,
    RateControlMode, UsageType, VuiConfig,
};
use openh264::formats::YUVSource;
use openh264::OpenH264API;
use openh264_sys2::{
    SBitrateInfo, ENCODER_OPTION_BITRATE, ENCODER_OPTION_MAX_BITRATE, SPATIAL_LAYER_ALL,
};

const WU: usize = W as usize;
const HU: usize = H as usize;
pub const FPS: u32 = 30;
/// What the picture is worth; Seyd never asks for more (ADR 0011).
pub const MAX_KBPS: u32 = 3500;

pub struct Picture {
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

impl YUVSource for Picture {
    fn dimensions(&self) -> (usize, usize) {
        (WU, HU)
    }
    fn strides(&self) -> (usize, usize, usize) {
        (WU, WU / 2, WU / 2)
    }
    fn y(&self) -> &[u8] {
        &self.y
    }
    fn u(&self) -> &[u8] {
        &self.u
    }
    fn v(&self) -> &[u8] {
        &self.v
    }
}

impl Picture {
    pub fn new() -> Self {
        Picture {
            y: vec![16; WU * HU],
            u: vec![128; WU * HU / 4],
            v: vec![128; WU * HU / 4],
        }
    }

    /// BT.709, the range of television, which is what the stream declares.
    pub fn fill(&mut self, rgba: &[u8]) {
        for (y, p) in self.y.iter_mut().zip(rgba.chunks_exact(4)) {
            let (r, g, b) = (p[0] as i32, p[1] as i32, p[2] as i32);
            *y = (16 + ((47 * r + 157 * g + 16 * b + 128) >> 8)) as u8;
        }
        for j in 0..HU / 2 {
            let top = &rgba[j * 2 * WU * 4..][..WU * 4];
            let low = &rgba[(j * 2 + 1) * WU * 4..][..WU * 4];
            let u = &mut self.u[j * WU / 2..][..WU / 2];
            let v = &mut self.v[j * WU / 2..][..WU / 2];
            for (i, (a, b)) in top.chunks_exact(8).zip(low.chunks_exact(8)).enumerate() {
                let sum = |c: usize| a[c] as i32 + a[c + 4] as i32 + b[c] as i32 + b[c + 4] as i32;
                let (r, g, b) = (sum(0), sum(1), sum(2));
                u[i] = (128 + ((-26 * r - 87 * g + 112 * b + 512) >> 10)) as u8;
                v[i] = (128 + ((112 * r - 102 * g - 10 * b + 512) >> 10)) as u8;
            }
        }
    }
}

pub struct H264 {
    enc: Encoder,
    kbps: u32,
}

impl H264 {
    pub fn new(kbps: u32) -> anyhow::Result<Self> {
        let config = EncoderConfig::new()
            .usage_type(UsageType::CameraVideoRealTime)
            .profile(Profile::Baseline)
            .rate_control_mode(RateControlMode::Bitrate)
            .bitrate(BitRate::from_bps(kbps * 1000))
            .max_frame_rate(FrameRate::from_hz(FPS as f32))
            .intra_frame_period(IntraFramePeriod::from_num_frames(FPS * 10))
            .skip_frames(false)
            .scene_change_detect(false)
            .background_detection(false)
            .vui(VuiConfig::bt709())
            .num_threads(2);
        let enc = Encoder::with_api_config(OpenH264API::from_source(), config)?;
        Ok(H264 { enc, kbps })
    }

    pub fn set_kbps(&mut self, kbps: u32) {
        let kbps = kbps.clamp(300, MAX_KBPS);
        if kbps == self.kbps {
            return;
        }
        let mut set = |option| {
            let mut b = SBitrateInfo {
                iLayer: SPATIAL_LAYER_ALL,
                iBitrate: (kbps * 1000) as i32,
            };
            // SAFETY: the option takes this struct, and it outlives the call.
            unsafe {
                self.enc
                    .raw_api()
                    .set_option(option, std::ptr::addr_of_mut!(b).cast())
            }
        };
        // The maximum may never be below the target, whichever way it moves.
        let order = if kbps > self.kbps {
            [ENCODER_OPTION_MAX_BITRATE, ENCODER_OPTION_BITRATE]
        } else {
            [ENCODER_OPTION_BITRATE, ENCODER_OPTION_MAX_BITRATE]
        };
        // Before its first picture the encoder refuses; the next one asks again.
        if order.map(&mut set) == [0, 0] {
            self.kbps = kbps;
        }
    }

    /// One picture as an access unit, and whether it is a keyframe.
    pub fn encode(&mut self, p: &Picture, key: bool) -> anyhow::Result<(Vec<u8>, bool)> {
        if key {
            self.enc.force_intra_frame();
        }
        let bits = self.enc.encode(p)?;
        let key = matches!(bits.frame_type(), FrameType::IDR);
        Ok((bits.to_vec(), key))
    }
}

/// Letters of 5 x 7 dots, one row per byte. Only what the captions use.
fn glyph(c: char) -> [u8; 7] {
    match c {
        'A' => [14, 17, 17, 31, 17, 17, 17],
        'B' => [30, 17, 17, 30, 17, 17, 30],
        'C' => [14, 17, 16, 16, 16, 17, 14],
        'D' => [30, 17, 17, 17, 17, 17, 30],
        'E' => [31, 16, 16, 30, 16, 16, 31],
        'F' => [31, 16, 16, 30, 16, 16, 16],
        'G' => [14, 17, 16, 23, 17, 17, 15],
        'H' => [17, 17, 17, 31, 17, 17, 17],
        'I' => [14, 4, 4, 4, 4, 4, 14],
        'J' => [7, 2, 2, 2, 2, 18, 12],
        'K' => [17, 18, 20, 24, 20, 18, 17],
        'L' => [16, 16, 16, 16, 16, 16, 31],
        'M' => [17, 27, 21, 21, 17, 17, 17],
        'N' => [17, 25, 21, 19, 17, 17, 17],
        'O' => [14, 17, 17, 17, 17, 17, 14],
        'P' => [30, 17, 17, 30, 16, 16, 16],
        'Q' => [14, 17, 17, 17, 21, 18, 13],
        'R' => [30, 17, 17, 30, 20, 18, 17],
        'S' => [15, 16, 16, 14, 1, 1, 30],
        'T' => [31, 4, 4, 4, 4, 4, 4],
        'U' => [17, 17, 17, 17, 17, 17, 14],
        'V' => [17, 17, 17, 17, 17, 10, 4],
        'W' => [17, 17, 17, 21, 21, 27, 17],
        'X' => [17, 17, 10, 4, 10, 17, 17],
        'Y' => [17, 17, 10, 4, 4, 4, 4],
        'Z' => [31, 1, 2, 4, 8, 16, 31],
        '0' => [14, 17, 19, 21, 25, 17, 14],
        '1' => [4, 12, 4, 4, 4, 4, 14],
        '2' => [14, 17, 1, 6, 8, 16, 31],
        '3' => [30, 1, 1, 14, 1, 1, 30],
        '4' => [2, 6, 10, 18, 31, 2, 2],
        '5' => [31, 16, 30, 1, 1, 17, 14],
        '6' => [6, 8, 16, 30, 17, 17, 14],
        '7' => [31, 1, 2, 4, 8, 8, 8],
        '8' => [14, 17, 17, 14, 17, 17, 14],
        '9' => [14, 17, 17, 15, 1, 2, 12],
        '/' => [1, 1, 2, 4, 8, 16, 16],
        '.' => [0, 0, 0, 0, 0, 12, 12],
        ',' => [0, 0, 0, 0, 4, 4, 8],
        ':' => [0, 12, 12, 0, 12, 12, 0],
        '<' => [2, 6, 14, 30, 14, 6, 2],
        '>' => [8, 12, 14, 15, 14, 12, 8],
        '^' => [0, 4, 14, 31, 0, 0, 0],
        _ => [0; 7],
    }
}

/// White capitals on a dark strip, `x` being the strip's middle.
pub fn caption(rgba: &mut [u8], x: usize, y: usize, dot: usize, text: &str) {
    let wide = text.chars().count() * 6 * dot;
    let pad = 4 * dot;
    let left = x.saturating_sub(wide / 2).max(pad).min(WU - wide.min(WU));
    for row in rgba
        .chunks_exact_mut(WU * 4)
        .skip(y - pad)
        .take(7 * dot + 2 * pad)
    {
        for p in row[(left - pad) * 4..((left + wide + pad - dot).min(WU)) * 4].chunks_exact_mut(4)
        {
            for (c, dark) in p.iter_mut().zip([12u16, 18, 26]) {
                *c = ((*c as u16 * 3 + dark * 7) / 10) as u8;
            }
        }
    }
    for (i, c) in text.chars().enumerate() {
        for (j, bits) in glyph(c).into_iter().enumerate() {
            for k in (0..5).filter(|k| bits >> (4 - k) & 1 == 1) {
                let (px, py) = (left + (i * 6 + k) * dot, y + j * dot);
                for q in 0..dot * dot {
                    let at = ((py + q / dot) * WU + px + q % dot) * 4;
                    if let Some(p) = rgba.get_mut(at..at + 3) {
                        p.copy_from_slice(&[238, 243, 246]);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyframes_come_when_asked_and_the_bitrate_follows() {
        let mut rgba = vec![90u8; WU * HU * 4];
        let mut p = Picture::new();
        let mut enc = H264::new(3000).unwrap();
        let mut run = |enc: &mut H264, n: usize, key_at: usize| {
            let (mut keys, mut bytes) = (Vec::new(), 0);
            for i in 0..n {
                // Noise that is new in every picture, so that there is something to spend on.
                let mut s = 12345u32.wrapping_add(i as u32 * 7919);
                for c in rgba.iter_mut() {
                    s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                    *c = 100 + (s >> 27) as u8;
                }
                p.fill(&rgba);
                let (data, key) = enc.encode(&p, i == key_at).unwrap();
                bytes += data.len();
                if key {
                    keys.push(i);
                }
            }
            (keys, bytes * 8 * FPS as usize / n / 1000)
        };
        let (keys, _) = run(&mut enc, 30, 12);
        assert_eq!(keys, [0, 12]);
        let (_, high) = run(&mut enc, 45, usize::MAX);
        enc.set_kbps(600);
        run(&mut enc, 45, usize::MAX);
        let (_, low) = run(&mut enc, 45, usize::MAX);
        assert!(low * 2 < high, "{high} kbps, then {low}");
    }

    #[test]
    fn colours_match_the_standard() {
        let mut p = Picture::new();
        let pixel = |c: [u8; 3]| [c[0], c[1], c[2], 255].repeat(WU * HU);
        for (rgb, yuv) in [
            ([255, 255, 255], [235, 128, 128]),
            ([0, 0, 0], [16, 128, 128]),
            ([255, 0, 0], [63, 102, 240]),
            ([0, 0, 255], [32, 240, 118]),
        ] {
            p.fill(&pixel(rgb));
            for (got, want) in [p.y[0], p.u[0], p.v[0]].into_iter().zip(yuv) {
                assert!(got.abs_diff(want) <= 2, "{rgb:?}: {got} is not {want}");
            }
        }
    }

    #[test]
    fn a_caption_never_leaves_the_picture() {
        let mut rgba = vec![0u8; WU * HU * 4];
        for x in [0, 640, 1279] {
            caption(&mut rgba, x, 690, 3, "RING 10/10  1234 M  <<");
        }
        assert!(rgba.iter().any(|&c| c > 200));
    }
}
