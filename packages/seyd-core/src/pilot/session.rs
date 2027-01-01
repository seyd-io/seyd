// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! One session with a robot, from `hello` to its end.

use super::reassembler::{Counters, Out, Reassembler};
use super::{Command, PilotEvent, PilotFrame, Shared};
use crate::channels::{ChannelKind, ChannelSpec, Delivery};
use crate::control::encode_line;
use crate::messages::{self, Budget, Outbox, Slot, MAX_IN_DATAGRAM};
use crate::packer::pack_message;
use crate::Role;
use bytes::Bytes;
use serde::Deserialize;
use serde_json::{json, Value};
use seyd_transport::{control, Session};
use seyd_wire::v2::{ChunkHeader, HEADER_LEN};
use std::collections::HashMap;
use std::sync::atomic::AtomicU32;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// Nothing at all from the robot for this long, and the link is taken for dead.
/// It answers a ping every second.
const QUIET: Duration = Duration::from_millis(2_500);
const WELCOME: Duration = Duration::from_secs(8);

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
enum FromRobot {
    Welcome {
        role: String,
        channels: Vec<ChannelSpec>,
        #[serde(default)]
        qos: Value,
    },
    Denied {
        reason: String,
    },
    QosAck {
        #[serde(default)]
        qos: Value,
    },
    AgentStats(Value),
    MessageGap {
        ch: u8,
        missed: u32,
        #[serde(default)]
        reason: String,
    },
    Ended {
        #[serde(default)]
        reason: String,
    },
    #[serde(other)]
    Other,
}

/// How a session ended.
#[derive(Debug, PartialEq)]
pub(crate) enum End {
    /// The host stopped the pilot, or dropped its events.
    Stopped,
    /// The robot's program ended it (ADR 0015): do not come back by yourself.
    Robot(String),
    /// It was never let in.
    Refused(String),
    Dropped(String),
}

pub(crate) struct Hello<'a> {
    pub(crate) session_id: &'a str,
    pub(crate) token: Option<&'a str>,
    pub(crate) name: &'a str,
}

struct Sensor {
    last: Option<u32>,
    limit: Option<Duration>,
    due: Option<Instant>,
    silent: bool,
}

/// What outlives a connection: a channel that was silent when the last one ended
/// is still to be reported as back.
pub(crate) type Silent = std::collections::HashSet<u8>;

pub(crate) async fn run(
    session: Session,
    hello: Hello<'_>,
    connected: impl FnOnce(Role, Vec<ChannelSpec>) -> PilotEvent,
    shared: &Shared,
    commands: &mut mpsc::Receiver<Command>,
    silent: &mut Silent,
) -> End {
    let session = Arc::new(session);
    let end = serve(&session, hello, connected, shared, commands, silent).await;
    *shared.state.role.lock().unwrap() = None;
    session.close(0, "pilot-closed");
    end
}

async fn serve(
    session: &Arc<Session>,
    hello: Hello<'_>,
    connected: impl FnOnce(Role, Vec<ChannelSpec>) -> PilotEvent,
    shared: &Shared,
    commands: &mut mpsc::Receiver<Command>,
    silent: &mut Silent,
) -> End {
    let gone = || End::Dropped("the connection closed".into());
    let Some((mut reader, mut writer)) = session.control().await else {
        return gone();
    };
    let (Some(mut datagrams), Some(mut streams)) =
        (session.take_datagrams(), session.take_streams())
    else {
        return gone();
    };
    // A line may arrive in pieces, so reading is a task of its own: a select
    // that drops a read half way would lose the piece.
    let (line_tx, mut lines) = mpsc::channel::<String>(64);
    let reading = tokio::spawn(async move {
        while let Some(l) = control::read_line(&mut reader).await {
            if line_tx.send(l).await.is_err() {
                return;
            }
        }
    });
    let _reading = AbortOnDrop(reading);
    macro_rules! say {
        ($v:expr) => {
            if control::write_line(&mut writer, encode_line(&$v).trim_end())
                .await
                .is_err()
            {
                return gone();
            }
        };
    }
    say!(json!({
        "type": "hello", "proto": 2, "session_id": hello.session_id, "token": hello.token, "streams": 1,
        "client": {"kind": "native", "name": hello.name, "version": env!("CARGO_PKG_VERSION")},
    }));
    let epoch = shared.epoch;
    let now_us = || epoch.elapsed().as_micros() as u64;
    say!(json!({"type": "ping", "t1": now_us()}));

    // ── welcome ──────────────────────────────────────────────────────────
    let welcome = async {
        while let Some(l) = lines.recv().await {
            match serde_json::from_str(&l) {
                Ok(FromRobot::Welcome {
                    role,
                    channels,
                    qos,
                }) => return Ok((role, channels, qos)),
                Ok(FromRobot::Denied { reason }) => return Err(End::Refused(reason)),
                _ => {}
            }
        }
        Err(gone())
    };
    let (role, channels, qos) = match tokio::time::timeout(WELCOME, welcome).await {
        Ok(Ok(w)) => w,
        Ok(Err(e)) => return e,
        Err(_) => return End::Dropped("the robot did not answer".into()),
    };
    let role = match role.as_str() {
        "driver" => Role::Driver,
        _ => Role::Observer,
    };
    let kinds: HashMap<u8, ChannelSpec> = channels.iter().map(|c| (c.id, c.clone())).collect();
    let (delta, key) = deadlines(&qos);
    let mut video = HashMap::new();
    let mut sensors = HashMap::new();
    for c in &channels {
        match c.kind {
            ChannelKind::Video => {
                video.insert(c.id, Reassembler::new(delta, key));
            }
            ChannelKind::Sensor => {
                let ms = Some(u64::from(c.deadline_ms)).filter(|&ms| ms > 0);
                let limit = ms.map(Duration::from_millis);
                let silent = silent.contains(&c.id);
                let due = limit.filter(|_| !silent).map(|l| Instant::now() + l);
                sensors.insert(
                    c.id,
                    Sensor {
                        last: None,
                        limit,
                        due,
                        silent,
                    },
                );
            }
            ChannelKind::Command => {}
        }
    }
    *shared.state.role.lock().unwrap() = Some((role, kinds.clone()));
    // Commands from before this session were meant for another moment.
    while commands.try_recv().is_ok() {}
    macro_rules! tell {
        ($e:expr) => {
            if shared.events.send($e).await.is_err() {
                return End::Stopped;
            }
        };
    }
    tell!(connected(role, channels.clone()));
    for c in video.keys() {
        say!(json!({"type": "request-keyframe", "ch": c}));
    }

    // ── what goes to the robot ───────────────────────────────────────────
    // Nothing competes with commands in this direction.
    let budget = Arc::new(Budget::new(Arc::new(AtomicU32::new(1_000_000))));
    let mut every: HashMap<u8, Arc<Outbox>> = HashMap::new();
    let mut slots: HashMap<u8, Arc<Slot>> = HashMap::new();
    let mut seqs: HashMap<u8, u32> = HashMap::new();
    let mut tasks = tokio::task::JoinSet::new();
    for c in channels.iter().filter(|c| c.kind == ChannelKind::Command) {
        let (s, b) = (session.clone(), budget.clone());
        match c.delivery {
            Delivery::Every => {
                let o = Arc::new(Outbox::new(c.id, c.message_limit()));
                every.insert(c.id, o.clone());
                tasks.spawn(async move { o.run(&s, &b).await });
            }
            Delivery::Latest => {
                let o = Arc::new(Slot::new(c.id));
                slots.insert(c.id, o.clone());
                tasks.spawn(async move { o.run(&s, &b).await });
            }
        }
    }

    // ── what comes from it ───────────────────────────────────────────────
    let (msg_tx, mut arrived) = mpsc::channel::<(u8, messages::Message)>(64);
    let mut heard = Instant::now();
    let mut chunks_rx = 0u64;
    let mut seen: Option<(u64, u64)> = None;
    let (mut bytes, mut frames) = (0u64, 0u64);
    let mut out = Vec::new();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let end = loop {
        let next = video
            .values()
            .filter_map(Reassembler::due)
            .chain(sensors.values().filter_map(|s| s.due))
            .min();
        let timer = async {
            match next {
                Some(t) => tokio::time::sleep_until(t.into()).await,
                None => std::future::pending().await,
            }
        };
        let mut message = None;
        tokio::select! {
            _ = shared.state.stop.notified() => {
                say!(json!({"type": "bye"}));
                break End::Stopped;
            }
            _ = session.closed() => break gone(),
            l = lines.recv() => {
                let Some(l) = l else { break gone() };
                heard = Instant::now();
                match serde_json::from_str(&l) {
                    Ok(FromRobot::QosAck { qos }) => {
                        let (delta, key) = deadlines(&qos);
                        for r in video.values_mut() {
                            (r.deadline_delta, r.deadline_key) = (delta, key);
                        }
                    }
                    // Both counters as of this moment: what is on its way then
                    // weighs the same at both ends of the window (ADR 0006).
                    Ok(FromRobot::AgentStats(v)) => {
                        seen = v["chunks_sent"].as_u64().map(|sent| (sent, chunks_rx));
                    }
                    Ok(FromRobot::MessageGap { ch, missed, reason }) if reason == "too-old" => {
                        tell!(PilotEvent::MessageGap { channel: ch, missed, reason: "too-old" });
                    }
                    Ok(FromRobot::Ended { reason }) => break End::Robot(reason),
                    Ok(FromRobot::Denied { reason }) => break End::Refused(reason),
                    Ok(_) => {}
                    Err(e) => tracing::debug!("control line not understood: {e}"),
                }
            }
            d = datagrams.recv() => {
                let Some(d) = d else { break gone() };
                heard = Instant::now();
                chunks_rx += 1;
                bytes += d.len() as u64;
                if let Some((h, payload)) = ChunkHeader::parse(&d) {
                    if let Some(r) = video.get_mut(&h.channel_id) {
                        r.push(&h, payload, heard, &mut out);
                        for o in out.drain(..) {
                            match o {
                                Out::Picture(p) => {
                                    frames += 1;
                                    let frame = PilotFrame {
                                        data: p.data.into(),
                                        keyframe: p.keyframe,
                                        capture_ts_us: p.capture_ts_us.unwrap_or(u64::from(p.send_ts)),
                                        after_gap: p.after_gap,
                                    };
                                    tell!(PilotEvent::Frame { channel: h.channel_id, frame });
                                }
                                Out::Lost { frame_id, keyframe } => {
                                    say!(json!({"type": "loss", "ch": h.channel_id, "frame_id": frame_id, "key": keyframe}));
                                }
                            }
                        }
                    } else {
                        message = Some((h.channel_id, messages::Message {
                            seq: u32::from(h.frame_id),
                            send_ts: h.send_ts,
                            begun: heard,
                            payload: Bytes::copy_from_slice(payload),
                        }, true));
                    }
                }
            }
            s = streams.recv() => {
                let Some(mut s) = s else { break gone() };
                let (tx, kinds) = (msg_tx.clone(), kinds.clone());
                tasks.spawn(async move {
                    let Some(id) = messages::read_channel(&mut s).await else { return };
                    let Some(c) = kinds.get(&id).filter(|c| c.kind == ChannelKind::Sensor) else { return };
                    while let Some(m) = messages::read_message(&mut s, c.message_limit()).await {
                        if tx.send((id, m)).await.is_err() { return }
                    }
                });
            }
            Some((id, m)) = arrived.recv() => {
                heard = Instant::now();
                message = Some((id, m, false));
            }
            Some(Command { channel, payload }) = commands.recv() => {
                let ts = now_us() as u32;
                if let Some(o) = every.get(&channel) {
                    let missed = o.push(ts, &payload);
                    if missed > 0 {
                        tell!(PilotEvent::MessageGap { channel, missed, reason: "not-sent" });
                    }
                } else if let Some(slot) = slots.get(&channel) {
                    let seq = seqs.entry(channel).or_default();
                    *seq = seq.wrapping_add(1);
                    let room = session.max_datagram_size().saturating_sub(HEADER_LEN);
                    if payload.len() > room.min(MAX_IN_DATAGRAM) {
                        slot.put(*seq, ts, &payload);
                    } else {
                        slot.supersede();
                        // A full buffer or a closed session: the next one counts.
                        let _ = session.send_datagram(pack_message(channel, *seq as u16, ts, &payload));
                    }
                }
            }
            _ = timer => {
                let now = Instant::now();
                for (ch, r) in &mut video {
                    r.expire(now, &mut out);
                    for o in out.drain(..) {
                        if let Out::Lost { frame_id, keyframe } = o {
                            say!(json!({"type": "loss", "ch": ch, "frame_id": frame_id, "key": keyframe}));
                        }
                    }
                }
                for (&channel, s) in &mut sensors {
                    if s.due.is_some_and(|d| d <= now) {
                        s.due = None;
                        s.silent = true;
                        silent.insert(channel);
                        tell!(PilotEvent::Silence { channel, silent: true });
                    }
                }
            }
            _ = tick.tick() => {
                if heard.elapsed() > QUIET {
                    break End::Dropped("nothing heard from the robot".into());
                }
                say!(json!({"type": "ping", "t1": now_us()}));
                let c = total(video.values().map(|r| r.counters));
                let (kbps, fps) = (std::mem::take(&mut bytes) * 8 / 1000, std::mem::take(&mut frames));
                say!(json!({
                    "type": "pilot-stats",
                    "chunks_sent_seen": seen.map(|s| s.0), "chunks_rx_seen": seen.map(|s| s.1),
                    "chunks_rx": chunks_rx, "chunks_missing": c.chunks_missing, "chunks_late": c.chunks_late,
                    "frames_clean": c.frames_clean, "frames_recovered": c.frames_recovered,
                    "frames_incomplete": c.frames_incomplete, "frames_timed_out": c.frames_timed_out,
                    "frames_timed_out_late": c.frames_timed_out_late, "keyframes_lost": c.keyframes_lost,
                    "keyframes_timed_out": c.keyframes_timed_out, "kbps": kbps, "fps": fps,
                }));
            }
        }
        let Some((channel, m, datagram)) = message else {
            continue;
        };
        let (Some(s), Some(spec)) = (sensors.get_mut(&channel), kinds.get(&channel)) else {
            continue;
        };
        if spec.delivery == Delivery::Latest {
            if !messages::newer(s.last, m.seq) {
                continue;
            }
            s.last = Some(m.seq);
        } else if !datagram {
            let Some(missed) = messages::skipped(s.last.unwrap_or(0), m.seq) else {
                continue;
            };
            s.last = Some(m.seq);
            if missed > 0 {
                tell!(PilotEvent::MessageGap {
                    channel,
                    missed,
                    reason: "skipped"
                });
            }
        }
        s.due = s.limit.map(|l| Instant::now() + l);
        if std::mem::take(&mut s.silent) {
            silent.remove(&channel);
            tell!(PilotEvent::Silence {
                channel,
                silent: false
            });
        }
        tell!(PilotEvent::Message {
            channel,
            payload: m.payload
        });
    };
    tasks.abort_all();
    for (&channel, o) in &every {
        let missed = o.undelivered();
        if missed > 0 {
            tell!(PilotEvent::MessageGap {
                channel,
                missed,
                reason: "not-sent"
            });
        }
    }
    end
}

fn deadlines(qos: &Value) -> (Duration, Duration) {
    let ms = |k: &str, d| Duration::from_millis(qos[k].as_u64().unwrap_or(d));
    (ms("deadline_delta_ms", 30), ms("deadline_key_ms", 60))
}

fn total(each: impl Iterator<Item = Counters>) -> Counters {
    each.fold(Counters::default(), |a, b| Counters {
        chunks_late: a.chunks_late + b.chunks_late,
        chunks_missing: a.chunks_missing + b.chunks_missing,
        frames_clean: a.frames_clean + b.frames_clean,
        frames_recovered: a.frames_recovered + b.frames_recovered,
        frames_incomplete: a.frames_incomplete + b.frames_incomplete,
        frames_timed_out: a.frames_timed_out + b.frames_timed_out,
        frames_timed_out_late: a.frames_timed_out_late + b.frames_timed_out_late,
        keyframes_lost: a.keyframes_lost + b.keyframes_lost,
        keyframes_timed_out: a.keyframes_timed_out + b.keyframes_timed_out,
    })
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}
