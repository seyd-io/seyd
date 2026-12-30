// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! A moving 720p picture at 30 fps, encoded live as H.264 Baseline.

use crate::Shared;
use openh264::encoder::{
    BitRate, Encoder, EncoderConfig, FrameRate, FrameType, Profile, RateControlMode, UsageType,
};
use openh264::formats::YUVSource;
use openh264::OpenH264API;
use openh264_sys2::{
    SBitrateInfo, ENCODER_OPTION_BITRATE, ENCODER_OPTION_MAX_BITRATE, SPATIAL_LAYER_ALL,
};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::broadcast;

const W: usize = 1280;
const H: usize = 720;
/// The number is drawn as 20 cells of 64 x 48 pixels, in four rows.
const CELL: usize = 64;
const ROWS: [usize; 4] = [48, 240, 432, 624];

pub struct Frame {
    pub key: bool,
    pub data: Vec<u8>,
    pub at_us: u64,
}

/// `[number, unix ms when the picture was ready to encode, bytes, keyframe]`
pub type Log = Shared<Vec<(u32, f64, usize, bool, u32)>>;

/// What the transport asks of the encoder.
pub struct Control {
    kbps: AtomicU32,
    key: AtomicBool,
}

impl Control {
    pub fn new(kbps: u32) -> Self {
        Self {
            kbps: AtomicU32::new(kbps),
            key: AtomicBool::new(false),
        }
    }
    pub fn set_kbps(&self, kbps: u32) {
        self.kbps.store(kbps.max(200), Ordering::Relaxed);
    }
    pub fn want_key(&self) {
        self.key.store(true, Ordering::Relaxed);
    }
}

struct Picture {
    y: Vec<u8>,
    uv: Vec<u8>,
}

impl YUVSource for Picture {
    fn dimensions(&self) -> (usize, usize) {
        (W, H)
    }
    fn strides(&self) -> (usize, usize, usize) {
        (W, W / 2, W / 2)
    }
    fn y(&self) -> &[u8] {
        &self.y
    }
    fn u(&self) -> &[u8] {
        &self.uv
    }
    fn v(&self) -> &[u8] {
        &self.uv
    }
}

/// A texture wider than the picture, to pan across: soft blobs with some grain.
fn texture() -> Vec<u8> {
    let mut seed = 1u32;
    let mut rnd = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 24) as i32
    };
    let (gw, gh) = (2 * W / 16 + 2, H / 16 + 2);
    let grid: Vec<i32> = (0..gw * gh).map(|_| rnd()).collect();
    let mut t = vec![0u8; 2 * W * H];
    for y in 0..H {
        for x in 0..2 * W {
            let (gx, gy, fx, fy) = (x / 16, y / 16, (x % 16) as i32, (y % 16) as i32);
            let g = |dx: usize, dy: usize| grid[(gy + dy) * gw + gx + dx];
            let top = g(0, 0) * (16 - fx) + g(1, 0) * fx;
            let bottom = g(0, 1) * (16 - fx) + g(1, 1) * fx;
            let v = (top * (16 - fy) + bottom * fy) / 256;
            t[y * 2 * W + x] = (64 + v / 2 + (rnd() >> 5)).clamp(16, 235) as u8;
        }
    }
    t
}

/// Grain that is new in every picture, as a camera's is: without it the encoder
/// follows the pan almost for free.
fn grain() -> Vec<i8> {
    let mut seed = 7u32;
    let n = W * H + 65536;
    (0..n)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            ((seed >> 8) % 23) as i8 - 11
        })
        .collect()
}

fn draw(p: &mut Picture, texture: &[u8], grain: &[i8], n: u32) {
    // Out and back, 6 pixels a frame.
    let step = (n as usize * 6) % (2 * W);
    let pan = if step < W { step } else { 2 * W - step };
    for y in 0..H {
        let at = (n.wrapping_mul(40503) & 0xffff) as usize + y * W;
        let line = texture[y * 2 * W + pan..][..W].iter().zip(&grain[at..]);
        for (out, (t, g)) in p.y[y * W..(y + 1) * W].iter_mut().zip(line) {
            *out = t.saturating_add_signed(*g);
        }
    }
    let n = n & 0xffff;
    let bits = n << 4 | ((n ^ n >> 4 ^ n >> 8 ^ n >> 12) & 15);
    for row in ROWS {
        for cell in 0..20 {
            let v = if bits >> (19 - cell) & 1 == 1 {
                235
            } else {
                16
            };
            for y in row..row + 48 {
                p.y[y * W + cell * CELL..][..CELL].fill(v);
            }
        }
    }
}

pub fn start(control: Arc<Control>, out: broadcast::Sender<Arc<Frame>>, log: Log) {
    std::thread::spawn(move || {
        let kbps = control.kbps.load(Ordering::Relaxed);
        let config = EncoderConfig::new()
            .usage_type(UsageType::CameraVideoRealTime)
            .profile(Profile::Baseline)
            .rate_control_mode(RateControlMode::Bitrate)
            .bitrate(BitRate::from_bps(kbps * 1000))
            .max_frame_rate(FrameRate::from_hz(30.0))
            .skip_frames(false)
            .scene_change_detect(false)
            .background_detection(false)
            .num_threads(4);
        let mut enc =
            Encoder::with_api_config(OpenH264API::from_source(), config).expect("encoder");
        let (texture, grain) = (texture(), grain());
        let mut p = Picture {
            y: vec![0; W * H],
            uv: vec![128; W * H / 4],
        };
        let (mut now_kbps, begin) = (kbps, Instant::now());
        for n in 0u32.. {
            let due = begin + Duration::from_micros(n as u64 * 1_000_000 / 30);
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            draw(&mut p, &texture, &grain, n);
            let at = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            let want = control.kbps.load(Ordering::Relaxed);
            if want != now_kbps && n > 0 {
                let mut set = |option, kbps: u32| {
                    let mut b = SBitrateInfo {
                        iLayer: SPATIAL_LAYER_ALL,
                        iBitrate: (kbps * 1000) as i32,
                    };
                    // SAFETY: the option takes this struct, and the encoder is initialised.
                    unsafe {
                        enc.raw_api()
                            .set_option(option, std::ptr::addr_of_mut!(b).cast())
                    }
                };
                // The maximum may never be below the target, whichever way it moves.
                let (first, second) = if want > now_kbps {
                    (ENCODER_OPTION_MAX_BITRATE, ENCODER_OPTION_BITRATE)
                } else {
                    (ENCODER_OPTION_BITRATE, ENCODER_OPTION_MAX_BITRATE)
                };
                if set(first, want) != 0 || set(second, want) != 0 {
                    eprintln!("encoder refused {want} kbps");
                }
                now_kbps = want;
            }
            if control.key.swap(false, Ordering::Relaxed) && n > 0 {
                enc.force_intra_frame();
            }
            let Ok(bits) = enc.encode(&p) else { continue };
            let key = matches!(bits.frame_type(), FrameType::IDR | FrameType::I);
            let data = bits.to_vec();
            log.lock().unwrap().push((
                n & 0xffff,
                at.as_secs_f64() * 1000.0,
                data.len(),
                key,
                now_kbps,
            ));
            let _ = out.send(Arc::new(Frame {
                key,
                data,
                at_us: at.as_micros() as u64,
            }));
        }
    });
}
