// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! One robot, two ways to send its video: Seyd as it is, or WebRTC (ADR 0014,
//! step 1). `compare.py` runs it.
//!
//! Both get the same picture from the same encoder, which honours the bitrate
//! and the keyframes its transport asks for. Every picture carries its number in
//! four places, so the page can tell when it was shown and whether it was whole.

mod encoder;
mod webrtc;

use encoder::{Control, Frame};
use seyd_core::{Agent, AgentConfig, AgentEvent, ChannelKind, ChannelSpec, VideoFrame};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{broadcast, mpsc, oneshot};

/// A page's offer, and where the answer goes.
pub type Offer = (String, oneshot::Sender<String>);

fn arg(name: &str, default: &str) -> String {
    let args: Vec<String> = std::env::args().collect();
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
        .unwrap_or_else(|| default.into())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();
    let max_kbps: u32 = arg("--kbps", "3000").parse()?;
    let control = Arc::new(Control::new(max_kbps));
    let (frames, _) = broadcast::channel::<Arc<Frame>>(8);
    let log: encoder::Log = Arc::default();
    encoder::start(control.clone(), frames.clone(), log.clone());

    let (offers, offered) = mpsc::channel::<Offer>(1);
    let http = tokio::net::TcpListener::bind(("127.0.0.1", arg("--http", "4700").parse()?)).await?;
    tokio::spawn(serve(http, log, offers));

    match arg("--transport", "seyd").as_str() {
        "webrtc" => {
            webrtc::run(
                arg("--bind", "0.0.0.0:4533").parse()?,
                arg("--candidate", "127.0.0.1:4533").parse()?,
                max_kbps,
                arg("--eager", "0") == "1",
                control,
                frames,
                offered,
            )
            .await
        }
        _ => seyd(control, frames).await,
    }
}

async fn seyd(control: Arc<Control>, frames: broadcast::Sender<Arc<Frame>>) -> anyhow::Result<()> {
    let video = ChannelSpec {
        id: 1,
        kind: ChannelKind::Video,
        name: "main".into(),
        codec: "avc1.42001f".into(),
        fps: 30,
        layers: Vec::new(),
        max_bitrate_kbps: 0,
        delivery: Default::default(),
        max_message_bytes: 0,
        retain: false,
        max_age_ms: None,
        deadline_ms: 0,
    };
    let (agent, mut events) = Agent::start(AgentConfig {
        robot_id: arg("--robot", "seyd-sim"),
        signal_url: arg("--signal", ""),
        credential_path: arg("--key", "./robot.key").into(),
        qos_profile: arg("--profile", "balanced"),
        host_override: Some(arg("--host", "127.0.0.1")),
        channels: vec![video],
        ..AgentConfig::default()
    })
    .await?;
    let mut rx = frames.subscribe();
    loop {
        tokio::select! {
            f = rx.recv() => if let Ok(f) = f {
                let _ = agent.push_video(1, VideoFrame {
                    data: f.data.clone().into(),
                    keyframe: f.key,
                    capture_ts_us: f.at_us,
                });
            },
            ev = events.recv() => match ev {
                Some(AgentEvent::RequestedConfig(c)) => {
                    if let Some(k) = c["maxBitrateKbps"].as_u64() {
                        control.set_kbps(k as u32);
                    }
                }
                // This encoder has one way to recover, so it answers every
                // request with a keyframe, as most cameras do.
                Some(AgentEvent::RecoveryRequest { .. }) => control.want_key(),
                Some(AgentEvent::SignalConnected) => println!("ready"),
                None => return Ok(()),
                _ => {}
            }
        }
    }
}

/// `POST /offer` for WebRTC, `GET /frames` for when each picture was made.
async fn serve(listener: tokio::net::TcpListener, log: encoder::Log, offers: mpsc::Sender<Offer>) {
    while let Ok((mut s, _)) = listener.accept().await {
        let (log, offers) = (log.clone(), offers.clone());
        tokio::spawn(async move {
            let mut req = Vec::new();
            let mut buf = [0u8; 16384];
            let body = loop {
                let Ok(n) = s.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                req.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&req);
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let want = head
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse().unwrap_or(0))
                    })
                    .unwrap_or(0);
                if body.len() >= want {
                    break body.to_string();
                }
            };
            let reply = if req.starts_with(b"POST /offer") {
                let (tx, rx) = oneshot::channel();
                let _ = offers.send((body, tx)).await;
                rx.await.unwrap_or_default()
            } else {
                serde_json::to_string(&*log.lock().unwrap()).unwrap()
            };
            let head = format!(
                "HTTP/1.1 200 OK\r\naccess-control-allow-origin: *\r\nconnection: close\r\ncontent-length: {}\r\n\r\n",
                reply.len()
            );
            let _ = s.write_all(head.as_bytes()).await;
            let _ = s.write_all(reply.as_bytes()).await;
        });
    }
}

pub type Shared<T> = Arc<Mutex<T>>;
