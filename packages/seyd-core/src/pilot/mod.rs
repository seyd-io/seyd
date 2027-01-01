// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! The operator's side of Seyd as a library (ADR 0019): a program that receives
//! a robot's video and sensor data, and sends it commands, without a browser.
//!
//! [`Pilot::start`] keeps a session with one robot up for as long as it lives:
//! it asks the cloud for a place, connects straight to the robot, falls back on
//! the relay only when that fails, and comes back after a lost connection. The
//! host gets [`PilotEvent`]s and calls [`Pilot::send`]. It decodes nothing:
//! pictures come out as they were encoded at the robot.

mod reassembler;
mod session;
mod signal;

use crate::channels::{ChannelKind, ChannelSpec};
use crate::Role;
use bytes::Bytes;
use futures_util::stream::{FuturesUnordered, StreamExt};
use serde_json::json;
use session::{End, Hello};
use seyd_transport::{Dialer, Session, TransportConfig};
use signal::{Candidate, Offer, Signal};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Notify};

/// What the operator's side asks to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scope {
    /// Drive, if nobody else does.
    #[default]
    Drive,
    /// Watch only, and never take the driver's place.
    Observe,
}

impl Scope {
    fn as_str(self) -> &'static str {
        match self {
            Scope::Drive => "drive",
            Scope::Observe => "observe",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PilotConfig {
    /// The signal server, the same as the robot's: `wss://…/ws`.
    pub signal_url: String,
    pub robot_id: String,
    /// An API key of the robot's organisation with the `session.create` scope.
    /// Not needed for a robot that is open to the public.
    pub api_key: Option<String>,
    /// A session token got elsewhere. It lives for minutes, so a session that
    /// has to reconnect later needs `api_key` instead.
    pub token: Option<String>,
    pub scope: Scope,
    /// Accept the cloud relay when no direct path connects (ADR 0010).
    pub relay: bool,
    /// How this program is named to the robot.
    pub client_name: String,
}

impl Default for PilotConfig {
    fn default() -> Self {
        Self {
            signal_url: String::new(),
            robot_id: String::new(),
            api_key: None,
            token: None,
            scope: Scope::Drive,
            relay: true,
            client_name: "seyd-core".into(),
        }
    }
}

/// One encoded picture from the robot.
#[derive(Debug, Clone)]
pub struct PilotFrame {
    /// As the robot's encoder made it: Annex B for H.264 and H.265.
    pub data: Bytes,
    pub keyframe: bool,
    /// The robot's capture clock, microseconds. Only differences mean anything.
    pub capture_ts_us: u64,
    /// Pictures just before this one are missing. What a decoder makes of it may
    /// be damaged until the robot has repaired the stream, which it has been asked to.
    pub after_gap: bool,
}

#[derive(Debug, Clone)]
pub enum PilotEvent {
    /// The robot let us in.
    Connected {
        role: Role,
        /// Which address won, or `relay`.
        path_label: String,
        /// Set when the cloud carries the session, with the reason why no direct
        /// path worked. Show it: a relayed session is slower.
        relayed: Option<String>,
        channels: Vec<ChannelSpec>,
    },
    /// Not connected, and why. Another attempt follows by itself.
    Disconnected {
        reason: String,
    },
    /// The robot's program ended the session (ADR 0015), and there is no further
    /// attempt. The last event.
    Ended {
        reason: String,
    },
    Frame {
        channel: u8,
        frame: PilotFrame,
    },
    /// A message on a sensor channel.
    Message {
        channel: u8,
        payload: Bytes,
    },
    /// Messages that will not come: `skipped`, sensor messages this side was too
    /// slow for; `not-sent`, commands that had not left when the link died;
    /// `too-old`, commands the robot dropped.
    MessageGap {
        channel: u8,
        missed: u32,
        reason: &'static str,
    },
    /// A sensor channel passed its deadline, or is back (ADR 0018).
    Silence {
        channel: u8,
        silent: bool,
    },
}

/// Why a command was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CommandError {
    #[error("not connected")]
    NotConnected,
    #[error("somebody else is driving, or this side may only watch")]
    NotDriving,
    #[error("no command channel {0}")]
    UnknownChannel(u8),
    #[error("a command of {len} bytes is too large for channel {channel}")]
    TooLarge { channel: u8, len: usize },
    #[error("too many commands are waiting")]
    Full,
}

struct Command {
    channel: u8,
    payload: Bytes,
}

/// What the host's handle and the running side both see.
#[derive(Default)]
struct State {
    /// Set while connected.
    role: Mutex<Option<(Role, HashMap<u8, ChannelSpec>)>>,
    stop: Notify,
}

struct Shared {
    /// Only the running side has it, so the host's receiver ends when that does.
    events: mpsc::Sender<PilotEvent>,
    state: Arc<State>,
    epoch: Instant,
}

/// The operator's side, running. Dropping it does the same as [`Pilot::stop`].
pub struct Pilot {
    state: Arc<State>,
    commands: mpsc::Sender<Command>,
}

impl Pilot {
    /// Start connecting. Returns at once; what happens comes as events.
    pub fn start(cfg: PilotConfig) -> (Pilot, mpsc::Receiver<PilotEvent>) {
        let (events, rx) = mpsc::channel(256);
        let (commands, commands_rx) = mpsc::channel(256);
        let state = Arc::new(State::default());
        let shared = Shared {
            events,
            state: state.clone(),
            epoch: Instant::now(),
        };
        tokio::spawn(run(cfg, shared, commands_rx));
        (Pilot { state, commands }, rx)
    }

    /// Send a command the way its channel delivers. Nothing is kept for later: an
    /// order given while the link was down is not for the robot that comes back.
    pub fn send(&self, channel: u8, payload: Bytes) -> Result<(), CommandError> {
        let role = self.state.role.lock().unwrap();
        let (role, channels) = role.as_ref().ok_or(CommandError::NotConnected)?;
        let c = channels
            .get(&channel)
            .filter(|c| c.kind == ChannelKind::Command)
            .ok_or(CommandError::UnknownChannel(channel))?;
        if *role != Role::Driver {
            return Err(CommandError::NotDriving);
        }
        let len = payload.len();
        if len > c.message_limit() {
            return Err(CommandError::TooLarge { channel, len });
        }
        let command = Command { channel, payload };
        self.commands
            .try_send(command)
            .map_err(|_| CommandError::Full)
    }

    /// Say goodbye to the robot, which then knows at once.
    pub fn stop(&self) {
        self.state.stop.notify_one();
    }
}

impl Drop for Pilot {
    fn drop(&mut self) {
        self.stop();
    }
}

const FIRST_WAIT: Duration = Duration::from_millis(500);
const LONGEST_WAIT: Duration = Duration::from_secs(15);
/// A session that lasted this long was a good one: come back at once.
const SETTLED: Duration = Duration::from_secs(5);

async fn run(cfg: PilotConfig, shared: Shared, mut commands: mpsc::Receiver<Command>) {
    let mut resume = None;
    let mut silent = session::Silent::new();
    let mut wait = FIRST_WAIT;
    loop {
        let began = Instant::now();
        let reason = match attempt(&cfg, &shared, &mut commands, &mut resume, &mut silent).await {
            Ok(End::Stopped) => return,
            Ok(End::Robot(reason)) => {
                let _ = shared.events.send(PilotEvent::Ended { reason }).await;
                return;
            }
            Ok(End::Refused(reason)) => format!("the robot refused: {reason}"),
            Ok(End::Dropped(reason)) => {
                if began.elapsed() > SETTLED {
                    wait = Duration::ZERO;
                }
                reason
            }
            Err(e) => format!("{e:#}"),
        };
        let event = PilotEvent::Disconnected { reason };
        if shared.events.send(event).await.is_err() {
            return;
        }
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = shared.state.stop.notified() => return,
        }
        wait = (wait * 2).clamp(FIRST_WAIT, LONGEST_WAIT);
    }
}

async fn attempt(
    cfg: &PilotConfig,
    shared: &Shared,
    commands: &mut mpsc::Receiver<Command>,
    resume: &mut Option<String>,
    silent: &mut session::Silent,
) -> anyhow::Result<End> {
    let getting_there = async {
        let token = signal::token(cfg).await?;
        let mut signal = Signal::open(&cfg.signal_url, token.as_deref()).await?;
        let offer = signal.offer(&cfg.robot_id, resume.as_deref()).await?;
        resume.clone_from(&offer.resume);
        let connected = connect(cfg, &offer).await;
        let id = &offer.session_id;
        match &connected {
            Ok((_, label, why)) => {
                let outcome = if why.is_some() { "relay" } else { "p2p" };
                signal.send(json!({"type": "report", "session_id": id, "outcome": outcome, "path_label": label})).await?;
            }
            // Gives the place back at once.
            Err((reason, _)) => {
                signal.send(json!({"type": "report", "session_id": id, "outcome": "failed", "failure_reason": reason})).await?;
            }
        }
        let (session, label, why) = connected.map_err(|(_, why)| anyhow::anyhow!(why))?;
        Ok::<_, anyhow::Error>((token, signal, offer, session, label, why))
    };
    let (token, mut signal, offer, session, path_label, relayed) = tokio::select! {
        r = getting_there => r?,
        _ = shared.state.stop.notified() => return Ok(End::Stopped),
    };
    let hello = Hello {
        session_id: &offer.session_id,
        token: token.as_deref(),
        name: &cfg.client_name,
    };
    let connected = |role, channels| PilotEvent::Connected {
        role,
        path_label,
        relayed,
        channels,
    };
    let session = session::run(session, hello, connected, shared, commands, silent);
    // The socket stays open beside the session. The cloud says nothing on it that
    // the session will not say itself, but closing it would end the session.
    let keep = async {
        let mut beat = tokio::time::interval(Duration::from_secs(20));
        loop {
            tokio::select! {
                m = signal.next() => if m.is_none() { break },
                _ = beat.tick() => signal.ping().await,
            }
        }
        std::future::pending::<()>().await
    };
    let end = tokio::select! {
        end = session => end,
        _ = keep => unreachable!("waits for ever"),
    };
    let goodbye = signal.send(json!({"type": "abort", "session_id": offer.session_id}));
    let _ = tokio::time::timeout(Duration::from_secs(1), goodbye).await;
    Ok(end)
}

type Connected = (Session, String, Option<String>);

/// Straight to the robot, or else through the relay. The error is a reason from
/// the closed set of `signal-v2.md`, and one for people.
async fn connect(cfg: &PilotConfig, offer: &Offer) -> Result<Connected, (&'static str, String)> {
    let transport = TransportConfig::default();
    let (reason, why) = match race(offer, &transport).await {
        Ok((session, label)) => return Ok((session, label, None)),
        Err(e) => e,
    };
    let Some(relay) = offer.relay.as_ref().filter(|_| cfg.relay) else {
        return Err((reason, why));
    };
    let buffer = transport.datagram_send_buffer;
    match Session::relay_to_robot(0, &relay.url, &offer.session_id, &relay.token, buffer).await {
        Ok(session) => Ok((session, "relay".into(), Some(why))),
        Err(e) => Err(("relay-unavailable", format!("{why}; relay: {e:#}"))),
    }
}

/// The robot opens its router for us when it hears of the session. Addresses
/// that depend on it get this much later a try.
const HOLD: Duration = Duration::from_millis(400);

/// Try every address at once; the first to answer wins and the rest are dropped.
async fn race(
    offer: &Offer,
    transport: &TransportConfig,
) -> Result<(Session, String), (&'static str, String)> {
    let patience = Duration::from_secs(match offer.p2p_hint.as_str() {
        "none" => 2,
        "lan-only" => 4,
        _ => 10,
    });
    if offer.candidates.is_empty() {
        return Err(("no-candidates", "the robot has no address to offer".into()));
    }
    let dialer = Dialer::new(&offer.cert_fingerprints, transport)
        .map_err(|e| ("pilot-udp-blocked", format!("{e:#}")))?;
    let mut candidates: Vec<&Candidate> = offer.candidates.iter().collect();
    candidates.sort_by_key(|c| std::cmp::Reverse(c.priority));
    let mut tries: FuturesUnordered<_> = candidates
        .into_iter()
        .map(|c| {
            let dialer = &dialer;
            async move {
                if c.needs_probe {
                    tokio::time::sleep(HOLD).await;
                }
                let session = match address(&c.url) {
                    Some(addr) => dialer.dial(0, addr).await,
                    None => Err(anyhow::anyhow!("not an address: {}", c.url)),
                };
                (c.label.clone(), session)
            }
        })
        .collect();
    let mut why = String::new();
    let first = async {
        while let Some((label, session)) = tries.next().await {
            match session {
                Ok(s) => return Some((s, label)),
                // It answered, and will say the same on every other address.
                Err(e) if seyd_transport::only_browsers(&e) => {
                    why = "the robot runs a version of Seyd that only browsers can connect to directly; update it".into();
                    return None;
                }
                Err(e) => why = format!("no address answered ({label}: {e:#})"),
            }
        }
        None
    };
    match tokio::time::timeout(patience, first).await {
        Ok(Some(won)) => Ok(won),
        Ok(None) => Err(("handshake-timeout", why)),
        Err(_) => Err((
            "all-candidates-timeout",
            format!("no address answered within {} s", patience.as_secs()),
        )),
    }
}

/// `https://host:port/seyd` with an address for host.
fn address(url: &str) -> Option<std::net::SocketAddr> {
    url.strip_prefix("https://")?
        .split('/')
        .next()?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests;
