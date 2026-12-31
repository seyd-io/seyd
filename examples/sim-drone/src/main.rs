// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! sim-drone: a simulated drone over a simulated coast, as a Seyd robot.
//!
//! It stands in for a machine with a camera: it draws what the drone would see,
//! encodes it as H.264, and flies by the `flight` commands of the pilot page
//! (`web/demo`). Everything a visitor sees is computed here; the program opens no
//! camera, no file and no other connection. `run.sh` keeps it running.
//!
//! Not part of Seyd: a customer-style program under examples/, hosting
//! `seyd_core::Agent` directly.

#![allow(clippy::chunks_exact_to_as_chunks)] // newer than the Rust we ask for

mod flight;
mod render;
mod video;
mod world;

use bytes::Bytes;
use clap::Parser;
use flight::{Command, Drone, Freshness, Mode, RESET};
use render::{Camera, Renderer};
use seyd_core::{Agent, AgentConfig, AgentEvent, ChannelKind, ChannelSpec, Role, VideoFrame};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use world::World;

const VIDEO: u8 = 1;
const TELEMETRY: u8 = 2;
const FLIGHT: u8 = 3;

#[derive(Parser)]
struct Args {
    #[arg(
        long,
        env = "SIGNAL_URL",
        default_value = "wss://seyd-signal-flj7s44j4a-ew.a.run.app/ws"
    )]
    signal_url: String,
    #[arg(long, env = "ROBOT_ID", default_value = "seyd-sim-drone")]
    robot_id: String,
    #[arg(long, default_value = "examples/sim-drone/.robot.key")]
    credential: PathBuf,
    /// Not Seyd's usual 4433, so that another robot can run on this machine.
    #[arg(long, default_value_t = 4471)]
    quic_port: u16,
    /// Visitors at once, one of whom flies.
    #[arg(long, default_value_t = 5)]
    max_sessions: u32,
    /// How long one visit lasts, in minutes. Whoever connects again starts afresh.
    #[arg(long, default_value_t = 10.0)]
    max_minutes: f64,
    /// Draw one picture into this file (PPM) and stop: `--picture x.ppm --at 40,30,190,20`.
    #[arg(long)]
    picture: Option<PathBuf>,
    /// Where from: x, height, z and heading in degrees.
    #[arg(long, value_delimiter = ',', allow_hyphen_values = true)]
    at: Vec<f32>,
}

/// What the network side tells the drone's thread.
enum Note {
    Command(Command),
    /// Until when.
    DriverJoined(Instant),
    DriverLeft,
    Watching(usize),
    Keyframe,
    Bitrate(u32),
}

fn channel(id: u8, kind: ChannelKind, name: &str, codec: &str) -> ChannelSpec {
    let video = kind == ChannelKind::Video;
    ChannelSpec {
        id,
        kind,
        name: name.into(),
        codec: codec.into(),
        fps: if video { video::FPS } else { 0 },
        layers: Vec::new(),
        max_bitrate_kbps: if video { video::MAX_KBPS } else { 0 },
        delivery: Default::default(),
        max_message_bytes: 0,
        retain: false,
        max_age_ms: None,
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or("info".into()),
        )
        .with_ansi(false)
        .init();
    let args = Args::parse();
    let world = World::new();
    let camera = Renderer::new(&world)?;
    if let Some(path) = &args.picture {
        return picture(&world, &camera, path, &args.at);
    }

    let (agent, mut events) = Agent::start(AgentConfig {
        robot_id: args.robot_id.clone(),
        signal_url: args.signal_url.clone(),
        credential_path: args.credential.clone(),
        quic_port: args.quic_port,
        max_sessions: args.max_sessions,
        prefer_webrtc: true, // visitors come with their phones
        channels: vec![
            channel(VIDEO, ChannelKind::Video, "main", "avc1.42c01f"),
            channel(TELEMETRY, ChannelKind::Sensor, "telemetry", "json"),
            channel(FLIGHT, ChannelKind::Command, "flight", "json"),
        ],
        agent_version: concat!("sim-drone/", env!("CARGO_PKG_VERSION")).into(),
        ..AgentConfig::default()
    })
    .await?;
    tracing::info!(robot = args.robot_id, signal = args.signal_url, "agent up");

    let (tx, rx) = mpsc::channel();
    {
        let agent = agent.clone();
        std::thread::spawn(move || {
            // A drone that cannot draw is no use: stop, and let run.sh start anew.
            let end = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                fly(&agent, &world, &camera, &rx)
            }));
            tracing::error!(?end, "the drone stopped");
            std::process::exit(1);
        });
    }

    let mut fresh = Freshness::default();
    let mut driver = String::new();
    let visit = Duration::from_secs_f64(args.max_minutes * 60.0);
    let mut until: HashMap<String, Instant> = HashMap::new();
    let mut second = tokio::time::interval(Duration::from_secs(1));
    let mut terminate = terminated();
    loop {
        let ev = tokio::select! {
            ev = events.recv() => ev,
            _ = &mut terminate => None,
            _ = second.tick() => {
                for id in until.extract_if(|_, t| *t <= Instant::now()).map(|(id, _)| id) {
                    agent.end_session(&id, "time-limit");
                }
                continue;
            }
        };
        let Some(ev) = ev else { break };
        let note = match ev {
            AgentEvent::Command {
                channel: FLIGHT,
                payload,
            } => {
                let Some((command, sent)) = flight::parse(&payload) else {
                    continue;
                };
                let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64() * 1000.0;
                if sent.is_some_and(|t| !fresh.accept(t, now)) {
                    continue;
                }
                Note::Command(command)
            }
            AgentEvent::SessionStarted {
                signal_id,
                role,
                path_label,
            } => {
                tracing::info!(
                    ?role,
                    path_label,
                    watching = agent.session_count(),
                    "joined"
                );
                let _ = tx.send(Note::Watching(agent.session_count()));
                let end = Instant::now() + visit;
                until.insert(signal_id.clone(), end);
                if role != Role::Driver {
                    continue;
                }
                driver = signal_id;
                fresh = Freshness::default();
                Note::DriverJoined(end)
            }
            AgentEvent::SessionEnded { signal_id, reason } => {
                tracing::info!(reason, watching = agent.session_count(), "left");
                let _ = tx.send(Note::Watching(agent.session_count()));
                until.remove(&signal_id);
                if signal_id != driver {
                    continue;
                }
                driver.clear();
                Note::DriverLeft
            }
            AgentEvent::RecoveryRequest { .. } => Note::Keyframe,
            AgentEvent::RequestedConfig(c) => match c["maxBitrateKbps"].as_f64() {
                Some(k) if k > 0.0 => Note::Bitrate(k as u32),
                _ => continue,
            },
            AgentEvent::SignalDenied { reason } => {
                tracing::error!(reason, "the cloud refused this robot; is it enrolled?");
                continue;
            }
            _ => continue,
        };
        if tx.send(note).is_err() {
            break;
        }
    }
    agent.stop();
    tokio::time::sleep(Duration::from_millis(200)).await;
    Ok(())
}

/// Ctrl-C, or the signal `run.sh stop` sends.
fn terminated() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
    Box::pin(async {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            if let Ok(mut term) = signal(SignalKind::terminate()) {
                tokio::select! { _ = term.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
                return;
            }
        }
        let _ = tokio::signal::ctrl_c().await;
    })
}

/// The drone's own loop: 30 times a second while someone watches, and asleep
/// when nobody does.
fn fly(
    agent: &Agent,
    world: &World,
    camera: &Renderer,
    notes: &Receiver<Note>,
) -> anyhow::Result<()> {
    let start = Instant::now();
    let frame = Duration::from_secs(1) / video::FPS;
    let mut drone = Drone::new(world);
    let mut encoder = video::H264::new(2500)?;
    let mut picture = video::Picture::new();
    let mut rgba = Vec::new();
    let (mut watching, mut alone_since) = (0, start);
    let mut key = true;
    let mut due = start;
    let mut until = None;
    for n in 0u64.. {
        let mut next = notes.try_recv().ok();
        if watching == 0 && next.is_none() && alone_since.elapsed().as_secs_f64() > RESET {
            drone.reset(world);
            next = Some(notes.recv()?);
            due = Instant::now();
        }
        let now = start.elapsed().as_secs_f64();
        while let Some(note) = next {
            match note {
                Note::Command(c) => drone.command(c, now),
                Note::DriverJoined(end) => {
                    until = Some(end);
                    drone.driver_joined(now, world)
                }
                Note::DriverLeft => {
                    until = None;
                    drone.driver_left(now)
                }
                Note::Keyframe => key = true,
                Note::Bitrate(k) => encoder.set_kbps(k),
                Note::Watching(n) => {
                    if n == 0 && watching > 0 {
                        alone_since = Instant::now();
                    }
                    // A decoder starts from a keyframe.
                    key |= n > watching;
                    watching = n;
                }
            }
            next = notes.try_recv().ok();
        }
        drone.step(frame.as_secs_f32(), now, world);

        if watching > 0 {
            let seen = start.elapsed();
            let t = now as f32;
            camera.draw(&eye(&drone, t), t, &world.moving(t, drone.ring), &mut rgba)?;
            captions(&mut rgba, &drone, world);
            let left = until.map(|t| t.saturating_duration_since(Instant::now()).as_secs());
            if let Some(s) = left.filter(|s| *s < 60) {
                let x = render::W as usize - 104;
                video::caption(&mut rgba, x, 92, 2, &format!("{s} S LEFT"));
            }
            picture.fill(&rgba);
            let (data, keyframe) = encoder.encode(&picture, std::mem::take(&mut key))?;
            agent.push_video(
                VIDEO,
                VideoFrame {
                    data: Bytes::from(data),
                    keyframe,
                    capture_ts_us: seen.as_micros() as u64,
                },
            );
            if n % 6 == 0 {
                let _ = agent.push_message(TELEMETRY, &telemetry(&drone, world));
            }
        }
        due += frame;
        match due.checked_duration_since(Instant::now()) {
            Some(wait) => std::thread::sleep(wait),
            None => due = Instant::now(), // behind: do not rush to catch up
        }
    }
    Ok(())
}

/// The camera under the drone, which steadies most of the leaning away.
fn eye(d: &Drone, t: f32) -> Camera {
    let sway = if d.mode == Mode::Grounded { 0.0 } else { 0.10 };
    Camera {
        pos: d.pos + glam::Vec3::new(0.0, 0.6 + sway * (t * 1.3).sin(), 0.0),
        yaw: d.yaw,
        pitch: -0.13 - d.nose * 0.45,
        roll: d.bank * 0.45,
    }
}

fn captions(rgba: &mut [u8], d: &Drone, world: &World) {
    video::caption(rgba, render::W as usize - 104, 64, 2, "SIMULATED DRONE");
    let text = match d.mode {
        Mode::Grounded => "ON THE GROUND  T TAKES OFF".into(),
        Mode::Landing if world.level(d.pos.x, d.pos.z) => "LANDING".into(),
        Mode::Landing => "NO ROOM TO LAND HERE".into(),
        Mode::TakingOff => "TAKING OFF".into(),
        Mode::Flying => {
            let gap = world.rings[d.ring].pos - d.pos;
            let flat = gap.x.hypot(gap.z);
            let mut turn = (gap.x.atan2(-gap.z) - d.yaw).to_degrees();
            turn = (turn + 540.0).rem_euclid(360.0) - 180.0;
            let hint = match () {
                _ if turn < -14.0 => "<<",
                _ if turn > 14.0 => ">>",
                _ if gap.y > 5.0 && gap.y > flat * 0.12 => "UP",
                _ if gap.y < -5.0 && -gap.y > flat * 0.12 => "DOWN",
                _ => "^",
            };
            let (i, n) = (d.ring + 1, world.rings.len());
            format!("RING {i}/{n}  {:.0} M  {hint}", gap.length())
        }
    };
    // Low in the picture: the page puts its own messages at the top.
    let low = render::H as usize - 96;
    video::caption(rgba, render::W as usize / 2, low, 3, &text);
}

/// A sentence for the pilot page to print, and that none of this is real.
fn telemetry(d: &Drone, world: &World) -> Vec<u8> {
    let heading = d.yaw.to_degrees().round() as i32 % 360;
    let text = match d.mode {
        Mode::Grounded => "simulated drone on the ground".into(),
        _ => format!(
            "simulated drone · ALT {:.0} m · SPD {:.0} m/s · HDG {heading}° · rings {}/{} · rounds {}",
            d.height(world),
            d.speed(),
            d.ring,
            world.rings.len(),
            d.rounds,
        ),
    };
    serde_json::json!({ "simulated": true, "text": text })
        .to_string()
        .into_bytes()
}

fn picture(world: &World, camera: &Renderer, path: &PathBuf, at: &[f32]) -> anyhow::Result<()> {
    let mut d = Drone::new(world);
    if let [x, y, z, heading] = at[..] {
        d.pos = glam::Vec3::new(x, y, z);
        d.yaw = heading.to_radians();
        d.mode = Mode::Flying;
    }
    let mut rgba = Vec::new();
    camera.draw(&eye(&d, 12.0), 12.0, &world.moving(12.0, 0), &mut rgba)?;
    captions(&mut rgba, &d, world);
    let mut out = format!("P6 {} {} 255\n", render::W, render::H).into_bytes();
    out.extend(rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]));
    Ok(std::fs::write(path, out)?)
}
