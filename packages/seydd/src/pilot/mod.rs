// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! `seydd pilot`: a robot's channels on the operator's own network (ADR 0019).
//!
//! A host of [`seyd_core::Pilot`], as the rest of this program is one of
//! [`seyd_core::Agent`]: sessions and delivery are decided there, and here only
//! which local socket belongs to which channel.

mod config;
mod rtp;

use crate::config::Endpoint;
use crate::input::{self, Codec};
use crate::output::Output;
use crate::publisher_control::PublisherControl;
use bytes::Bytes;
use config::{Local, LocalChannel, PilotFile};
use rtp::Packetizer;
use serde_json::json;
use seyd_core::channels::{ChannelKind, ChannelSpec, LARGEST_MAX_MESSAGE_BYTES};
use seyd_core::pilot::{CommandError, Scope};
use seyd_core::{Pilot, PilotConfig, PilotEvent, Role};
use std::collections::HashMap;
use std::net::UdpSocket;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

/// The robot states the limit of each channel, and it is not known yet when the
/// sockets open.
const LARGEST: usize = LARGEST_MAX_MESSAGE_BYTES as usize;

pub async fn run(path: &Path) -> anyhow::Result<()> {
    let file = PilotFile::load(path)?;
    let op = &file.operator;
    tracing::info!(robot_id = %op.robot_id, channels = file.channels.len(), version = env!("CARGO_PKG_VERSION"), "seydd pilot starting");
    let mut sides = Sides::open(&file)?;
    let (pilot, mut events) = Pilot::start(PilotConfig {
        signal_url: op.signal_url.clone(),
        robot_id: op.robot_id.clone(),
        api_key: op.api_key()?,
        token: None,
        scope: if op.drive {
            Scope::Drive
        } else {
            Scope::Observe
        },
        relay: op.relay,
        client_name: "seydd".into(),
    });
    let mut stopping = false;
    let interrupted = interrupted();
    tokio::pin!(interrupted);
    loop {
        tokio::select! {
            e = events.recv() => match e {
                Some(e) => sides.event(e),
                None => return Ok(()),
            },
            Some((i, command)) = sides.commands.recv() => sides.command(&pilot, i, command),
            Some((i, n)) = sides.lost.recv() => {
                sides.gap(&file.channels[i].name, n, "undelivered");
            }
            _ = &mut interrupted, if !stopping => {
                // Says goodbye, so that the robot knows at once. Then the events end.
                stopping = true;
                tracing::info!("shutting down");
                pilot.stop();
            }
            _ = tokio::time::sleep(Duration::from_secs(3)), if stopping => return Ok(()),
        }
    }
}

async fn interrupted() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

/// The local sockets, and which channel of the robot each belongs to now.
struct Sides {
    robot_id: String,
    local: Vec<(LocalChannel, Local)>,
    /// By place in the file.
    outputs: HashMap<usize, Output>,
    sock: Arc<UdpSocket>,
    /// The robot's channel id, by place in the file; empty while not connected.
    ids: HashMap<usize, u8>,
    names: HashMap<u8, String>,
    video: HashMap<u8, (String, Packetizer)>,
    status: PublisherControl,
    commands: mpsc::Receiver<(usize, Bytes)>,
    lost: mpsc::UnboundedReceiver<(usize, u32)>,
    /// Said once, until it changes.
    refused: Option<CommandError>,
}

impl Sides {
    fn open(file: &PilotFile) -> anyhow::Result<Self> {
        let sock = UdpSocket::bind("0.0.0.0:0")?;
        sock.set_nonblocking(true)?;
        let sock = Arc::new(sock);
        let (commands_tx, commands) = mpsc::channel(64);
        let (lost_tx, lost) = mpsc::unbounded_channel();
        let mut outputs = HashMap::new();
        let mut local = Vec::new();
        for (i, c) in file.channels.iter().enumerate() {
            let side = c.local()?;
            match &side {
                Local::Video(_) => {}
                Local::Out(Endpoint::Udp(addr)) => {
                    let (sock, addr) = (sock.clone(), addr.clone());
                    outputs.insert(i, Output::Udp { sock, addr });
                }
                Local::Out(Endpoint::Tcp(addr)) => {
                    let lost = lost_tx.clone();
                    let out = Output::tcp(addr.clone(), LARGEST, move |n| {
                        let _ = lost.send((i, n));
                    });
                    outputs.insert(i, out);
                }
                Local::In(from) => {
                    let (tx, mut rx) = mpsc::channel::<Bytes>(64);
                    match from.clone() {
                        Endpoint::Udp(a) => tokio::spawn(input::udp::run(a, tx)),
                        Endpoint::Tcp(a) => tokio::spawn(input::tcp::run(a, LARGEST, tx)),
                    };
                    let all = commands_tx.clone();
                    tokio::spawn(async move {
                        while let Some(m) = rx.recv().await {
                            if all.send((i, m)).await.is_err() {
                                return;
                            }
                        }
                    });
                }
            }
            local.push((c.clone(), side));
        }
        Ok(Self {
            robot_id: file.operator.robot_id.clone(),
            local,
            outputs,
            sock,
            ids: HashMap::new(),
            names: HashMap::new(),
            video: HashMap::new(),
            status: PublisherControl::new(file.status.as_ref().map(|s| s.udp.as_str())),
            commands,
            lost,
            refused: None,
        })
    }

    fn event(&mut self, e: PilotEvent) {
        match e {
            PilotEvent::Connected {
                role,
                path_label,
                relayed,
                channels,
            } => {
                match &relayed {
                    None => {
                        tracing::info!(role = role.as_str(), path = %path_label, "connected, directly")
                    }
                    Some(why) => {
                        tracing::warn!(role = role.as_str(), %why, "connected, but RELAYED through the cloud: expect more delay")
                    }
                }
                if role != Role::Driver && self.has_inputs() {
                    tracing::warn!("somebody else is driving, or this side may only watch: commands are not sent");
                }
                self.status.send(&json!({"type": "session", "state": "connected", "role": role.as_str(), "path": path_label, "relayed": relayed}));
                self.attach(&channels);
            }
            PilotEvent::Disconnected { reason } => {
                tracing::warn!(%reason, "not connected; trying again");
                self.ids.clear();
                self.status
                    .send(&json!({"type": "session", "state": "disconnected", "reason": reason}));
            }
            PilotEvent::Ended { reason } => {
                tracing::warn!(%reason, "the robot ended the session; not coming back by itself");
                self.status
                    .send(&json!({"type": "session", "state": "ended", "reason": reason}));
            }
            PilotEvent::Frame { channel, frame } => {
                if let Some((addr, p)) = self.video.get_mut(&channel) {
                    for packet in p.packets(&frame.data, frame.capture_ts_us, frame.after_gap) {
                        // Nobody listening, or a full buffer: a picture is not kept.
                        let _ = self.sock.send_to(&packet, addr.as_str());
                    }
                }
            }
            PilotEvent::Message { channel, payload } => {
                let at = self.ids.iter().find(|(_, id)| **id == channel);
                if let Some((&i, out)) = at.and_then(|(i, _)| Some((i, self.outputs.get(i)?))) {
                    if !out.send(payload) {
                        self.gap(&self.local[i].0.name.clone(), 1, "undelivered");
                    }
                }
            }
            PilotEvent::MessageGap {
                channel,
                missed,
                reason,
            } => self.gap(&self.name(channel), missed, reason),
            PilotEvent::Silence { channel, silent } => {
                let name = self.name(channel);
                match silent {
                    true => tracing::warn!(channel = %name, "silent"),
                    false => tracing::info!(channel = %name, "heard again"),
                }
                self.status
                    .send(&json!({"type": "silence", "channel": name, "silent": silent}));
            }
        }
    }

    fn command(&mut self, pilot: &Pilot, i: usize, command: Bytes) {
        let r = match self.ids.get(&i) {
            Some(&id) => pilot.send(id, command),
            None => Err(CommandError::NotConnected),
        };
        if r.err() != self.refused {
            self.refused = r.err();
            if let Err(e) = r {
                tracing::warn!(channel = %self.local[i].0.name, "commands are not sent: {e}");
            }
        }
    }

    /// Match the robot's channels with the file's, by name.
    fn attach(&mut self, channels: &[ChannelSpec]) {
        self.ids.clear();
        self.video.clear();
        self.names = channels.iter().map(|c| (c.id, c.name.clone())).collect();
        for c in channels {
            let used = self.local.iter().any(|(l, _)| l.name == c.name);
            tracing::info!(name = %c.name, kind = ?c.kind, used, "the robot has channel");
        }
        for (i, (l, side)) in self.local.iter().enumerate() {
            let Some(c) = channels.iter().find(|c| c.name == l.name) else {
                tracing::error!(name = %l.name, "the robot has no such channel");
                continue;
            };
            let wants = match c.kind {
                ChannelKind::Video => "a video channel: give it `output = \"rtp://…\"`",
                ChannelKind::Sensor => "a sensor channel: give it a udp:// or tcp:// `output`",
                ChannelKind::Command => "a command channel: give it an `input`",
            };
            match (c.kind, side) {
                (ChannelKind::Video, Local::Video(addr)) => {
                    let codec = match Codec::from_codec_string(&c.codec) {
                        Ok(Codec::Mjpeg) => {
                            tracing::error!(name = %l.name, "Motion JPEG is not sent on as RTP; only H.264 and H.265 are");
                            continue;
                        }
                        Ok(codec) => codec,
                        Err(e) => {
                            tracing::error!(name = %l.name, "{e}");
                            continue;
                        }
                    };
                    if let Some(file) = &l.sdp {
                        let text = rtp::sdp(codec, addr, &format!("{} {}", self.robot_id, l.name));
                        match std::fs::write(file, text) {
                            Ok(()) => tracing::info!(file = %file.display(), "wrote"),
                            Err(e) => tracing::error!(file = %file.display(), "{e}"),
                        }
                    }
                    // A new source to the player, so that it does not join the
                    // pictures of two sessions.
                    let p = Packetizer::new(codec, ssrc());
                    self.video.insert(c.id, (addr.clone(), p));
                }
                (ChannelKind::Sensor, Local::Out(_)) | (ChannelKind::Command, Local::In(_)) => {
                    self.ids.insert(i, c.id);
                }
                _ => tracing::error!(name = %l.name, "{wants}"),
            }
        }
    }

    fn gap(&self, channel: &str, missed: u32, reason: &str) {
        tracing::warn!(channel, missed, reason, "messages lost");
        self.status.send(
            &json!({"type": "message-gap", "channel": channel, "missed": missed, "reason": reason}),
        );
    }

    fn name(&self, channel: u8) -> String {
        self.names.get(&channel).cloned().unwrap_or_default()
    }

    fn has_inputs(&self) -> bool {
        self.local.iter().any(|(_, l)| matches!(l, Local::In(_)))
    }
}

fn ssrc() -> u32 {
    use std::hash::{BuildHasher, Hasher};
    let random = std::collections::hash_map::RandomState::new();
    random.build_hasher().finish() as u32
}
