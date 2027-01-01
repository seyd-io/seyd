// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
//! Session engine: binds the packer and control vocabulary to
//! `seyd-transport` sessions. Owns nothing network-discovery related and
//! nothing vendor related; the host (seydd, or an SDK wrapper) feeds frames
//! and messages in and consumes `Event`s out.

use crate::auth::TokenVerifier;
use crate::channels::{ChannelKind, ChannelSpec, Delivery};
use crate::control::{encode_line, FromPilot, ToPilot};
use crate::messages::{self, Budget, GapReason, LastSeen, MessageError, Outbox, PilotClock, Slot};
use crate::packer::{self, FrameParams};
use bytes::Bytes;
use seyd_qos::abr::{AbrController, Sample as AbrSample};
use seyd_qos::simulcast::LayerSelector;
use seyd_qos::Profile;
use seyd_transport::{Endpoint, SendError, Session};
use seyd_wire::v2::{ChunkHeader, FrameMeta};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, Notify};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Driver,
    Observer,
}

impl Role {
    pub fn as_str(&self) -> &'static str {
        match self {
            Role::Driver => "driver",
            Role::Observer => "observer",
        }
    }
}

/// What the engine tells its host.
#[derive(Debug, Clone)]
pub enum Event {
    SessionStarted {
        signal_id: String,
        role: Role,
        path_label: String,
    },
    SessionEnded {
        signal_id: String,
        reason: String,
    },
    /// A driver sent a message on a command channel.
    Command {
        channel: u8,
        payload: Bytes,
    },
    /// Messages are missing and will not come (ADR 0013): commands the pilot
    /// gave up on or that were too old on arrival, or sensor messages one pilot
    /// did not get.
    /// `signal_id` names the session.
    MessageGap {
        signal_id: String,
        channel: u8,
        missed: u32,
        reason: GapReason,
    },
    /// A command channel went silent for longer than its deadline, or is back
    /// (ADR 0018).
    Silence {
        channel: u8,
        silent: bool,
    },
    /// Seyd's request to the publisher (`video-config`).
    RequestedConfig(serde_json::Value),
    /// A pilot needs a recovery point on this channel (`recovery-request`).
    RecoveryRequest {
        channel: u8,
        kind: &'static str,
        reason: &'static str,
    },
    /// The relayed simulcast layer changed (ADR 0008). The host may use it to
    /// force an IDR on the incoming layer so the switch lands sooner; the engine
    /// switches on that layer's next keyframe either way.
    LayerChanged {
        channel: u8,
        layer: u8,
        name: String,
        reason: &'static str,
    },
}

/// One encoded picture from the host.
pub struct VideoFrame {
    pub data: Bytes,
    pub keyframe: bool,
    pub capture_ts_us: u64,
}

#[derive(Clone)]
pub struct EngineConfig {
    pub channels: Vec<ChannelSpec>,
    pub profile: &'static Profile,
    pub max_sessions: usize,
    /// Ask for the cheapest useful recovery point (LTR, then intra-refresh,
    /// then IDR) rather than always demanding a keyframe. Set false for a
    /// publisher that mishandles anything but `idr`.
    pub recovery_ladder: bool,
    pub chunk_len: u16,
    /// Verifies the session token in every pilot's `hello` (ADR 0012). `None`
    /// admits any pilot the cloud announced, token or not: development only.
    pub auth: Option<Arc<TokenVerifier>>,
    /// How much of the bitrate messages on streams may use beside video, in
    /// percent (ADR 0013).
    pub message_share: u32,
}

#[derive(Default, Debug)]
pub struct Counters {
    pub frames_in: AtomicU64,
    pub frames_sent: AtomicU64,
    pub frames_dropped_backlog: AtomicU64,
    pub frames_skipped_stale: AtomicU64,
    /// Frames arriving on a simulcast layer we are not relaying. Expected and
    /// large whenever more than one layer is declared — it is the cost of
    /// having the alternative already encoded and ready to switch to.
    pub frames_dropped_inactive_layer: AtomicU64,
    pub keyframes_requested: AtomicU64,
    pub chunks_sent: AtomicU64,
    pub parity_sent: AtomicU64,
    pub bytes_sent: AtomicU64,
}

struct SessionState {
    transport: Arc<Session>,
    signal_id: String,
    role: Role,
    lines: mpsc::UnboundedSender<String>,
    /// Set after a delta frame was dropped for this session; every following
    /// delta is useless to its decoder until a keyframe arrives.
    skip_until_key: std::sync::atomic::AtomicBool,
    /// Epoch-relative millisecond deadline after which delta frames resume
    /// even without a keyframe. 0 while not waiting. See `FrameQueue::resume_due`.
    skip_deadline_ms: std::sync::atomic::AtomicU64,
    /// What this pilot last reported, paired with our own counters, for ABR.
    pilot: Mutex<PilotSample>,
    /// When the last keyframe was queued to this session and its size on the
    /// wire, so admission control can tell that keyframe draining from a
    /// congested link (`keyframe_allowance`).
    last_keyframe: Mutex<Option<(Instant, usize)>>,
    /// Since when this session's backlog has been continuously over the
    /// threshold; `None` while it is under. See `backlog_sustained`.
    backlog_since: Mutex<Option<Instant>>,
    /// The `every` sensor channels, for a pilot that can read streams.
    outboxes: HashMap<u8, Outbox>,
    /// The `latest` ones, for messages too large for a datagram.
    slots: HashMap<u8, Slot>,
    budget: Budget,
    clock: PilotClock,
    /// The newest command seen on each channel, by datagram or stream.
    last: LastSeen,
    /// Why the host is ending this session, once it is (`end_session`).
    ending: std::sync::OnceLock<String>,
    ending_notify: tokio::sync::Notify,
}

/// The last message of a `retain` channel, for pilots who join later.
struct Retained {
    seq: u32,
    send_ts: u32,
    payload: Bytes,
}

#[derive(Default)]
struct PilotSample {
    /// (arrival time, agent `chunks_sent`, pilot `chunks_rx`) as the pilot read
    /// them together; loss is measured across a sliding window of them (≥ 3 s),
    /// so a keyframe burst in flight at one boundary cannot read as 10 % loss.
    pairs: VecDeque<(Instant, u64, u64)>,
    loss_pct: Option<f64>,
    /// The pilot's own `chunks_missing`-based estimate, for cross-checking.
    loss_pilot_pct: Option<f64>,
    last_incomplete: Option<(u64, u64)>,
    /// Genuinely incomplete frames (timed-out ones excluded) since last tick.
    incomplete_delta: u64,
    /// Lifetime QUIC lost packets at the last ABR tick (for the delta).
    prev_lost_packets: u64,
}

struct AbrView {
    message_kbps: u32,
    bitrate_kbps: u32,
    fec: (u32, u32),
    reason: &'static str,
    loss_pct: Option<f64>,
    loss_pilot_pct: Option<f64>,
}

/// ABR state shared between the 1 Hz loop, the sender and the stats task.
struct AbrState {
    controllers: HashMap<u8, AbrController>,
    /// FEC rates in force (delta %, key %) — the profile's until ABR moves them.
    fec: (u32, u32),
    bitrate_kbps: u32,
    reason: &'static str,
    prev_backlog: u64,
    loss_pct: Option<f64>,
    loss_pilot_pct: Option<f64>,
    last_keyframe_sent: Option<Instant>,
    /// What messages on streams used over the last second, the busiest session.
    message_kbps: u32,
}

#[derive(Clone, Copy)]
struct Pending {
    role: Role,
    since: Instant,
}

/// How long an announced session may take to reach us. Longer than the pilot's
/// whole candidate race (10 s); a relayed attempt is announced again.
const PENDING_TTL: Duration = Duration::from_secs(30);

/// How long a `hello` waits for its announcement. The cloud tells the robot
/// and the pilot at the same moment over different sockets, and a pilot on the
/// same LAN can be quicker than the robot's own signaling link.
const ANNOUNCE_WAIT: Duration = Duration::from_secs(3);

/// How long a connected peer may take to say `hello`.
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

/// Which simulcast layer a video channel is relaying (ADR 0008).
struct ChannelLayers {
    selector: LayerSelector,
    /// The layer whose frames reach the queue.
    active: u8,
    /// Set when the selector moved; the switch completes on this layer's next
    /// keyframe, so the pilot's decoder never meets a mid-GOP change of SPS.
    pending: Option<u8>,
}

/// Chunk loss across one window of pilot-paired counters, or `None` when the
/// window is too short or too small to divide meaningfully. Both deltas must
/// come from counters the pilot read at the same instant (see
/// `note_pilot_stats`); differencing counters sampled at different moments
/// measures rate variation, not loss.
///
/// `d_rx` can exceed `d_sent` by the chunks in flight when the pilot sampled,
/// which is why the result is clamped rather than allowed to go negative.
fn windowed_loss_pct(span: Duration, d_sent: u64, d_rx: u64) -> Option<f64> {
    if span < Duration::from_secs(3) || d_sent < 50 {
        return None;
    }
    Some(((1.0 - d_rx as f64 / d_sent as f64) * 100.0).clamp(0.0, 100.0))
}

/// Bounded, in-order frame queue between the input and the sender.
///
/// The prototype used a single slot ("latest frame wins"). That is wrong for
/// H.264: a skipped delta frame breaks the reference chain and every later
/// frame decodes against the wrong picture until the next IDR — measured as
/// 10 % of frames skipped on the demo camera (bursty RTSP delivery), i.e. a
/// visible warp/"replay" every few hundred milliseconds. Frames are therefore
/// sent in order; when the queue is full the *new* delta is dropped and every
/// following delta too, until a keyframe (which clears the queue — an IDR
/// makes the queued deltas that lead nowhere irrelevant — see
/// `keyframe_flushes_queue`) and a recovery request goes out.
struct FrameQueue {
    frames: VecDeque<(u8, VideoFrame)>,
    skip_until_key: bool,
    /// When to resume sending deltas even though no keyframe arrived. Set
    /// when recovery was asked for in a form that never produces one.
    resume_at: Option<Instant>,
}

const MAX_QUEUED_FRAMES: usize = 6;

/// Queue depth from which an arriving keyframe discards what is queued. Half
/// capacity: shallow enough that the common case keeps its frames, deep enough
/// that a keyframe still leaves the sender room to recover.
const KEYFRAME_FLUSH_FRAMES: usize = MAX_QUEUED_FRAMES / 2;

/// Whether an arriving keyframe should discard the frames already queued.
///
/// An IDR makes queued deltas unnecessary for *decoding*, which is not the same
/// as worthless. When the queue is contiguous with the keyframe — the ordinary
/// case, the sender simply being a few frames behind — those deltas are the
/// motion between the last frame sent and this recovery point. Dropping them
/// hands the pilot a jump of exactly the kind ADR 0005 exists to remove, and
/// buys almost nothing: the queue drains at link speed, not capture rate, and
/// they are small deltas (~2.3 KB on the wire against a keyframe's 14.6 KB).
///
/// They are genuinely stale in two cases. With `skip_until_key` set the chain
/// is already broken, so a gap sits between them and the keyframe either way
/// and sending them only delays the recovery point the pilot is waiting for.
/// And from `KEYFRAME_FLUSH_FRAMES` up the sender is far enough behind that
/// draining the queue matters more than the motion in it.
impl FrameQueue {
    /// Whether the wait for a recovery point has run out.
    ///
    /// A publisher answering with intra-refresh or an LTR reference never
    /// sends a keyframe, so a latch that only a keyframe can clear would hold
    /// the stream silent for the rest of the session. This is the release
    /// valve, and the grace period is the QoS profile's (`recovery_grace_ms`).
    fn resume_due(&self) -> bool {
        self.resume_at.is_some_and(|t| Instant::now() >= t)
    }
}

fn keyframe_flushes_queue(queued: usize, skip_until_key: bool) -> bool {
    skip_until_key || queued >= KEYFRAME_FLUSH_FRAMES
}

/// Whether the transport backlog for one session has exceeded the profile's
/// byte budget, so the next delta frame should be dropped rather than queued.
///
/// `queued` is what sits in quinn's datagram buffer, not yet packetised
/// (`Session::send_buffer_queued`). The threshold is
/// `Profile::drop_threshold_bytes`: a few frames' worth at the ceiling rate.
///
/// The check used to be `space < threshold` against the buffer's *free* space,
/// which with a 750 KB buffer meant nothing was dropped until ~725 KB — about
/// two seconds of video — had queued up. That hid the latency inside the
/// stack and silenced the ABR's primary congestion signal, which is this drop.
fn backlog_exceeds(queued: usize, threshold: usize, keyframe_allowance: usize) -> bool {
    queued.saturating_sub(keyframe_allowance) > threshold
}

/// The backlog a WebRTC session may hold (ADR 0014): half a second at the rate
/// its link is estimated to carry, never less than on QUIC. Its sender spreads
/// each picture out at that rate, and the estimate starts low, so a queue there
/// is normal at the start; the QUIC threshold froze every session for 1.5 to 2 s
/// (measured 2026-12-30, 80 ms round trip, no loss).
fn paced_threshold(threshold: usize, estimate_kbps: u32) -> usize {
    threshold.max(estimate_kbps as usize * 1000 / 8 / 2)
}

/// How long the backlog must stay over the threshold before a delta is
/// dropped for it.
///
/// This exists because of BBR's ProbeRTT. Every 10 s quinn's controller
/// shrinks the congestion window to 0.75 × its bandwidth-delay estimate for
/// 200 ms (`quinn-proto` `congestion/bbr`, `PROBE_RTT_BASED_ON_BDP`), so the
/// link is throttled to three quarters of the video rate for a fifth of a
/// second and the queue crosses a two-frame threshold every time — on a
/// loopback RTT it does not matter, at 46 ms RTT it did (measured 2026-09-08
/// through a 4.5 Mbps shaped link: 21–28 delta frames dropped once every 10 s,
/// each followed by a 700–900 ms freeze while the sender waited for a
/// keyframe). A backlog that persists longer than the probe is congestion; one
/// that does not is the controller measuring the path, and dropping for it
/// costs the operator a freeze to save 200 ms of queue that drains by itself.
///
/// Not a QoS-profile knob: it tracks the congestion controller's behaviour,
/// not a latency/quality preference, and is the same for every profile.
const BACKLOG_SUSTAIN: Duration = Duration::from_millis(300);

/// Whether a backlog reading should drop the frame: `over` must have held
/// continuously for `sustain`. `since` is the session's record of when the
/// backlog was first seen over the threshold, cleared whenever it is under.
fn backlog_sustained(
    over: bool,
    since: &mut Option<Instant>,
    now: Instant,
    sustain: Duration,
) -> bool {
    if !over {
        *since = None;
        return false;
    }
    let start = *since.get_or_insert(now);
    now.duration_since(start) >= sustain
}

/// How much of the queue a recently sent keyframe accounts for.
///
/// A keyframe is several times a delta and is queued in one go, so for the
/// time it takes to drain at the requested bitrate the queue is legitimately
/// deeper than the threshold. Counting that as backlog would drop the delta
/// after every keyframe and ask the publisher for *another* keyframe — an IDR
/// storm on a link that is merely full, not congested. While the keyframe is
/// still plausibly draining (twice its serialisation time at the current
/// bitrate request, to allow for pacing), its size is discounted; after that a
/// deep queue is real congestion and the drop is right.
fn keyframe_allowance(last_keyframe: Option<(Duration, usize)>, bitrate_kbps: u32) -> usize {
    let Some((since, wire_bytes)) = last_keyframe else {
        return 0;
    };
    let drain_ms = wire_bytes as u64 * 8 / u64::from(bitrate_kbps.max(1));
    if since <= Duration::from_millis(drain_ms * 2) {
        wire_bytes
    } else {
        0
    }
}

/// What the publisher is asked to produce to make the stream decodable again,
/// cheapest first.
///
/// Seyd states intent and the robot-side publisher decides how to meet it: a
/// publisher that cannot honour `Ltr` is free to send an IDR instead, and one
/// that ignores `kind` entirely behaves exactly as before. Asking for the
/// cheapest rung matters because an IDR is a bandwidth spike — measured at
/// 30-60 KB against a ~2 KB delta — and on a ~2 Mbps uplink that spike is
/// 120-240 ms of serialisation, which is what field run A recorded as p95.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Recovery {
    /// Re-encode one frame against a long-term reference the pilot still has.
    /// Cheapest: a single ordinary-sized frame restores decodability.
    Ltr,
    /// Refresh the picture progressively across many frames. No single frame
    /// is large, so the bitrate stays flat, but decodability returns gradually.
    IntraRefresh,
    /// A full keyframe. The only rung that lets a decoder start from nothing,
    /// and the only one a pilot's `request-keyframe` can be answered with.
    Idr,
}

impl Recovery {
    fn as_str(self) -> &'static str {
        match self {
            Recovery::Ltr => "ltr",
            Recovery::IntraRefresh => "intra_refresh",
            Recovery::Idr => "idr",
        }
    }

    /// The next rung up, for when the previous request did not restore the
    /// stream. Saturates at `Idr`.
    fn escalate(self) -> Self {
        match self {
            Recovery::Ltr => Recovery::IntraRefresh,
            Recovery::IntraRefresh | Recovery::Idr => Recovery::Idr,
        }
    }

    /// Whether answering this request must produce a keyframe. Only `Idr`
    /// does; the others recover without one, which is why a sender waiting
    /// for a keyframe has to time out rather than wait forever.
    fn yields_keyframe(self) -> bool {
        matches!(self, Recovery::Idr)
    }
}

/// Quiet for this long and the ladder resets to its cheapest rung: an
/// isolated loss should not permanently escalate a link.
const RECOVERY_ESCALATE_WINDOW: Duration = Duration::from_millis(2_000);

#[derive(Clone, Copy)]
struct RecoveryState {
    /// When recovery was last asked for, for the rate limit and the reset.
    last: Instant,
    rung: Recovery,
    /// When the ladder arrived at this rung. A rung is given the profile's
    /// `recovery_grace_ms` to take effect before the ladder climbs — losses
    /// arrive faster than any publisher can answer, and escalating on arrival
    /// rate rather than on elapsed time reaches IDR within two requests and
    /// makes the cheaper rungs unreachable.
    rung_since: Instant,
}

/// Messages get this much however narrow the link is.
const MIN_MESSAGE_KBPS: u32 = 100;

/// The silence of one command channel (ADR 0018). It belongs to the channel and
/// not to a session, so a driver who reconnects in time is not a silence.
#[derive(Default)]
struct Watch {
    /// When the last command was handed to the host; `None` before the first
    /// and during a silence, when nobody waits.
    heard: Option<tokio::time::Instant>,
    silent: bool,
}

struct Inner {
    cfg: EngineConfig,
    /// Command channels that have a deadline. Held while a command or a report
    /// is handed to the host, so that they come in the right order.
    watches: HashMap<u8, tokio::sync::Mutex<Watch>>,
    profile: RwLock<&'static Profile>,
    sessions: Mutex<HashMap<u64, Arc<SessionState>>>,
    /// Sessions the cloud announced that have not connected yet. This is what
    /// admits a pilot: a session not in here is refused (ADR 0012).
    pending: Mutex<HashMap<String, Pending>>,
    pending_notify: Notify,
    frame_ids: HashMap<u8, AtomicU16>,
    seqs: HashMap<u8, AtomicU32>,
    /// Held while a message on such a channel is handed out and while a pilot
    /// joins, so that each gets every message once. Taken before `sessions`.
    retained: Mutex<HashMap<u8, Retained>>,
    /// What messages on streams may use, per session.
    message_kbps: Arc<AtomicU32>,
    counters: Counters,
    events: mpsc::Sender<Event>,
    /// Per channel: the state of the recovery ladder.
    last_recovery: Mutex<HashMap<u8, RecoveryState>>,
    queue: Mutex<FrameQueue>,
    slot_notify: Notify,
    epoch: Instant,
    abr: Mutex<AbrState>,
    /// Video channels that declared more than one layer. Absent for every
    /// single-stream channel, which therefore pays nothing for this.
    simulcast: Mutex<HashMap<u8, ChannelLayers>>,
}

impl Inner {
    /// What the publisher of `channel` declared it can encode at most, in
    /// kbps; 0 = no limit. Channel 0 asks for the tightest limit across all
    /// video channels, for the agent-wide figures.
    fn publisher_max_kbps(&self, channel: u8) -> u32 {
        self.cfg
            .channels
            .iter()
            .filter(|c| c.kind == ChannelKind::Video && (channel == 0 || c.id == channel))
            .map(|c| c.max_bitrate_kbps)
            .filter(|&k| k > 0)
            .min()
            .unwrap_or(0)
    }

    fn ceiling_kbps(&self, profile: &Profile, channel: u8) -> u32 {
        seyd_qos::abr::effective_ceiling_kbps(profile, self.publisher_max_kbps(channel))
    }

    /// Set what messages may use of a link that carries `link_kbps`. Without
    /// video there is nothing to protect.
    fn share_with_messages(&self, link_kbps: u32) {
        let video = self
            .cfg
            .channels
            .iter()
            .any(|c| c.kind == ChannelKind::Video);
        let kbps = if video {
            (link_kbps * self.cfg.message_share.min(100) / 100).max(MIN_MESSAGE_KBPS)
        } else {
            link_kbps
        };
        self.message_kbps.store(kbps, Ordering::Relaxed);
    }

    /// The profile's `video-config`, never asking for more than the channel's
    /// publisher can produce.
    fn publisher_config(&self, profile: &Profile, channel: u8, reason: &str) -> serde_json::Value {
        let mut cfg = profile.publisher_config(channel, reason);
        cfg["maxBitrateKbps"] = serde_json::json!(self.ceiling_kbps(profile, channel));
        cfg
    }
}

#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

impl Engine {
    pub fn new(cfg: EngineConfig) -> (Engine, mpsc::Receiver<Event>) {
        let (events, rx) = mpsc::channel(256);
        let frame_ids = cfg
            .channels
            .iter()
            .map(|c| (c.id, AtomicU16::new(0)))
            .collect();
        let seqs = cfg
            .channels
            .iter()
            .map(|c| (c.id, AtomicU32::new(0)))
            .collect();
        let watches = cfg
            .channels
            .iter()
            .filter(|c| c.kind == ChannelKind::Command && c.deadline_ms > 0)
            .map(|c| (c.id, Default::default()))
            .collect();
        let profile = cfg.profile;
        // Only channels that actually declared a ladder get an entry, so a
        // single-stream robot pays nothing for simulcast existing.
        let simulcast: HashMap<u8, ChannelLayers> = cfg
            .channels
            .iter()
            .filter(|c| c.kind == ChannelKind::Video && c.layers.len() > 1)
            .filter_map(|c| {
                LayerSelector::new(
                    c.layers.clone(),
                    seyd_qos::abr::effective_ceiling_kbps(profile, c.max_bitrate_kbps),
                )
                .map(|selector| {
                    let active = selector.current();
                    (
                        c.id,
                        ChannelLayers {
                            selector,
                            active,
                            pending: None,
                        },
                    )
                })
            })
            .collect();
        let initial_ceiling_kbps = seyd_qos::abr::effective_ceiling_kbps(
            profile,
            cfg.channels
                .iter()
                .filter(|c| c.kind == ChannelKind::Video)
                .map(|c| c.max_bitrate_kbps)
                .filter(|&k| k > 0)
                .min()
                .unwrap_or(0),
        );
        let inner = Arc::new(Inner {
            watches,
            profile: RwLock::new(cfg.profile),
            cfg,
            sessions: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
            pending_notify: Notify::new(),
            frame_ids,
            seqs,
            retained: Mutex::default(),
            message_kbps: Arc::default(),
            counters: Counters::default(),
            events,
            last_recovery: Mutex::new(HashMap::new()),
            queue: Mutex::new(FrameQueue {
                frames: VecDeque::new(),
                skip_until_key: false,
                resume_at: None,
            }),
            slot_notify: Notify::new(),
            epoch: Instant::now(),
            simulcast: Mutex::new(simulcast),
            abr: Mutex::new(AbrState {
                controllers: HashMap::new(),
                fec: (profile.fec_delta_pct, profile.fec_key_pct),
                bitrate_kbps: initial_ceiling_kbps,
                reason: "steady",
                prev_backlog: 0,
                loss_pct: None,
                loss_pilot_pct: None,
                last_keyframe_sent: None,
                message_kbps: 0,
            }),
        });
        inner.share_with_messages(initial_ceiling_kbps);
        let engine = Engine { inner };
        tokio::spawn(engine.clone().frame_sender());
        tokio::spawn(engine.clone().abr_loop());
        (engine, rx)
    }

    pub fn channels(&self) -> &[ChannelSpec] {
        &self.inner.cfg.channels
    }
    pub fn channel_by_name(&self, name: &str) -> Option<&ChannelSpec> {
        self.inner.cfg.channels.iter().find(|c| c.name == name)
    }
    pub fn counters(&self) -> &Counters {
        &self.inner.counters
    }
    pub fn profile(&self) -> &'static Profile {
        *self.inner.profile.read().unwrap()
    }
    /// The bitrate ceiling in force for a video channel: the profile's,
    /// lowered to the publisher's declared maximum (`ChannelSpec::max_bitrate_kbps`).
    pub fn ceiling_kbps(&self, channel: u8) -> u32 {
        self.inner.ceiling_kbps(self.profile(), channel)
    }
    /// The `video-config` a publisher should receive for `channel` under the
    /// current profile, with the bitrate clamped to the channel's ceiling.
    pub fn publisher_config(&self, channel: u8, reason: &str) -> serde_json::Value {
        self.inner.publisher_config(self.profile(), channel, reason)
    }
    pub fn now_us(&self) -> u64 {
        self.inner.epoch.elapsed().as_micros() as u64
    }
    pub fn session_count(&self) -> usize {
        self.inner.sessions.lock().unwrap().len()
    }
    pub fn signal_session_ids(&self) -> Vec<String> {
        self.inner
            .sessions
            .lock()
            .unwrap()
            .values()
            .map(|s| s.signal_id.clone())
            .collect()
    }

    /// The cloud told us a pilot is coming (`pilot-connecting`). Remembered
    /// for 30 s: only an announced session is admitted, at most in this role.
    pub fn expect_pilot(&self, signal_id: &str, role: Role) {
        let mut p = self.inner.pending.lock().unwrap();
        p.retain(|_, v| v.since.elapsed() < PENDING_TTL);
        p.insert(
            signal_id.to_string(),
            Pending {
                role,
                since: Instant::now(),
            },
        );
        drop(p);
        self.inner.pending_notify.notify_waiters();
    }

    /// Wait (briefly) for the cloud's announcement of `signal_id`. `None` means
    /// the cloud never announced it, and the session must be refused.
    async fn announced(&self, signal_id: &str) -> Option<Pending> {
        let deadline = tokio::time::Instant::now() + ANNOUNCE_WAIT;
        loop {
            // Registered before looking, so an announcement in between counts.
            let notified = self.inner.pending_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let found = self.inner.pending.lock().unwrap().get(signal_id).copied();
            if let Some(p) = found.filter(|p| p.since.elapsed() < PENDING_TTL) {
                return Some(p);
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return None;
            }
        }
    }

    /// Whether the cloud announced this session and it has not begun: what a
    /// robot asks before it answers a WebRTC offer (ADR 0014).
    pub async fn expects(&self, signal_id: &str) -> bool {
        self.announced(signal_id).await.is_some()
    }

    /// Decide who a pilot is allowed to be: announced by the cloud, holding a
    /// token for this robot, and never more than either of them grants.
    async fn authorize(&self, signal_id: &str, token: Option<&str>) -> Result<Role, &'static str> {
        let announced = self.announced(signal_id).await.ok_or("unknown-session")?;
        let Some(auth) = &self.inner.cfg.auth else {
            return Ok(announced.role);
        };
        let entitled = auth.verify(token).await.map_err(|e| e.as_str())?;
        Ok(match (announced.role, entitled) {
            (Role::Driver, Role::Driver) => Role::Driver,
            _ => Role::Observer,
        })
    }

    /// Turn an authorized pilot into a live session, using up its announcement.
    /// One step under one lock, so a session revoked while its token was being
    /// checked is not started, and two pilots cannot take one free place.
    fn admit(&self, tid: u64, state: Arc<SessionState>) -> Result<(), &'static str> {
        let retained = self.inner.retained.lock().unwrap();
        let mut pending = self.inner.pending.lock().unwrap();
        let mut sessions = self.inner.sessions.lock().unwrap();
        if !pending.contains_key(&state.signal_id) {
            return Err("unknown-session");
        }
        if sessions.len() >= self.inner.cfg.max_sessions {
            return Err("robot-busy");
        }
        pending.remove(&state.signal_id);
        for (ch, m) in retained.iter() {
            if let Some(o) = state.outboxes.get(ch) {
                o.push(m.send_ts, &m.payload);
            } else if let Some(s) = state.slots.get(ch) {
                s.put(m.seq, m.send_ts, &m.payload);
            }
        }
        sessions.insert(tid, state);
        Ok(())
    }

    /// The cloud revoked a session (pilot left / abort / revoke). One that has
    /// not connected yet loses its admission.
    pub fn revoke(&self, signal_id: &str, reason: &str) {
        self.inner.pending.lock().unwrap().remove(signal_id);
        let victim = self
            .inner
            .sessions
            .lock()
            .unwrap()
            .values()
            .find(|s| s.signal_id == signal_id)
            .cloned();
        if let Some(s) = victim {
            s.transport.close(0, reason);
        }
    }

    /// End one session because the robot's program says so (ADR 0015): the
    /// pilot is told `reason`, and its commands stop counting at once. `false`
    /// if there is no such session, or it is already ending.
    pub fn end_session(&self, signal_id: &str, reason: &str) -> bool {
        let sessions = self.inner.sessions.lock().unwrap();
        let Some(s) = sessions.values().find(|s| s.signal_id == signal_id) else {
            return false;
        };
        let first = s.ending.set(reason.to_string()).is_ok();
        s.ending_notify.notify_one();
        first
    }

    /// Change the QoS ceiling live (also reachable by pilots via `set-qos`).
    pub fn set_profile(&self, profile: &'static Profile, reason: &str) {
        *self.inner.profile.write().unwrap() = profile;
        {
            // A new ceiling resets the controller; the profile's own rates
            // apply until the loop measures otherwise.
            let mut abr = self.inner.abr.lock().unwrap();
            abr.controllers.clear();
            abr.fec = (profile.fec_delta_pct, profile.fec_key_pct);
            abr.bitrate_kbps = self.inner.ceiling_kbps(profile, 0);
            self.inner.share_with_messages(abr.bitrate_kbps);
            abr.reason = "steady";
        }
        for c in self
            .inner
            .cfg
            .channels
            .iter()
            .filter(|c| c.kind == ChannelKind::Video)
        {
            let _ = self.inner.events.try_send(Event::RequestedConfig(
                self.inner.publisher_config(profile, c.id, reason),
            ));
        }
    }

    /// Offer a new frame. In-order bounded queue (see `FrameQueue`): a keyframe
    /// flushes deltas that lead nowhere (`keyframe_flushes_queue`); an
    /// overflowing delta is dropped together with every delta after it until
    /// the next keyframe, and a recovery request is raised so that keyframe
    /// arrives in ~1 RTT.
    pub fn push_video(&self, channel: u8, frame: VideoFrame) {
        self.push_video_layer(channel, 0, frame)
    }

    /// As `push_video`, for a channel that publishes several simulcast layers
    /// (ADR 0008). Frames of every declared layer are offered; the engine
    /// relays one and drops the rest, so the alternative is always encoded and
    /// one keyframe away. A channel that declared no ladder ignores `layer`.
    pub fn push_video_layer(&self, channel: u8, layer: u8, frame: VideoFrame) {
        {
            let mut sim = self.inner.simulcast.lock().unwrap();
            if let Some(st) = sim.get_mut(&channel) {
                // The switch lands here rather than at selection time: a
                // keyframe is the only point where a decoder can start on the
                // new layer's parameter sets.
                if st.pending == Some(layer) && frame.keyframe {
                    st.active = layer;
                    st.pending = None;
                }
                if st.active != layer {
                    self.inner
                        .counters
                        .frames_dropped_inactive_layer
                        .fetch_add(1, Ordering::Relaxed);
                    return;
                }
            }
        }
        self.inner
            .counters
            .frames_in
            .fetch_add(1, Ordering::Relaxed);
        let mut q = self.inner.queue.lock().unwrap();
        if frame.keyframe {
            if keyframe_flushes_queue(q.frames.len(), q.skip_until_key) {
                let flushed = q.frames.len();
                q.frames.clear();
                if flushed > 0 {
                    self.inner
                        .counters
                        .frames_skipped_stale
                        .fetch_add(flushed as u64, Ordering::Relaxed);
                }
            }
            q.skip_until_key = false;
            q.resume_at = None;
        } else if (q.skip_until_key && !q.resume_due()) || q.frames.len() >= MAX_QUEUED_FRAMES {
            let first = !q.skip_until_key;
            q.skip_until_key = true;
            self.inner
                .counters
                .frames_skipped_stale
                .fetch_add(1, Ordering::Relaxed);
            drop(q);
            if first {
                let asked = self.request_recovery(channel, "sender-backlog");
                self.arm_resume(asked);
            }
            return;
        }
        q.frames.push_back((channel, frame));
        drop(q);
        self.inner.slot_notify.notify_one();
    }

    /// Send one sensor message to every session. Never blocks.
    ///
    /// `Ok` means accepted, not delivered. On an `every` channel a pilot too
    /// slow to keep up loses its queue and `Event::MessageGap` says so; on a
    /// `latest` channel a lost message is simply replaced by the next.
    pub fn push_message(&self, channel: u8, payload: &[u8]) -> Result<(), MessageError> {
        let spec = self
            .inner
            .cfg
            .channels
            .iter()
            .find(|c| c.id == channel && c.kind == ChannelKind::Sensor)
            .ok_or(MessageError::UnknownChannel(channel))?;
        let too_large = MessageError::TooLarge {
            channel,
            len: payload.len(),
        };
        if payload.len() > spec.message_limit() {
            return Err(too_large);
        }
        let mut retained = spec.retain.then(|| self.inner.retained.lock().unwrap());
        let now = self.now_us() as u32;
        let seq = self.inner.seqs[&channel].fetch_add(1, Ordering::Relaxed);
        if let Some(r) = &mut retained {
            let m = Retained {
                seq,
                send_ts: now,
                payload: Bytes::copy_from_slice(payload),
            };
            r.insert(channel, m);
        }
        let sessions: Vec<Arc<SessionState>> = {
            let s = self.inner.sessions.lock().unwrap();
            s.values().cloned().collect()
        };
        let (on_streams, by_datagram): (Vec<_>, Vec<_>) = sessions
            .into_iter()
            .partition(|s| s.outboxes.contains_key(&channel));
        for s in &on_streams {
            let missed = s.outboxes[&channel].push(now, payload);
            if missed > 0 {
                self.gap(s, channel, missed, GapReason::Overflow);
            }
        }
        if by_datagram.is_empty() {
            return Ok(());
        }

        // The header has 16 bits for the length; no path takes even that much.
        let fits = u16::try_from(payload.len()).is_ok();
        let dg = fits.then(|| packer::pack_message(channel, seq as u16, now, payload));
        let (mut sent, mut refused) = (false, false);
        for s in &by_datagram {
            // The last message of a `retain` channel must arrive, however small.
            let slot = s.slots.get(&channel);
            let result = match &dg {
                Some(_)
                    if slot.is_some()
                        && (spec.retain || payload.len() > messages::MAX_IN_DATAGRAM) =>
                {
                    Err(SendError::TooLarge)
                }
                Some(dg) => s.transport.send_datagram(dg.clone()),
                None => Err(SendError::TooLarge),
            };
            match (result, slot) {
                (Ok(()), slot) => {
                    sent = true;
                    if let Some(slot) = slot {
                        slot.supersede();
                    }
                }
                (Err(SendError::TooLarge), Some(slot)) => slot.put(seq, now, payload),
                (Err(SendError::TooLarge), None) => refused = true,
                (Err(SendError::Blocked | SendError::Closed), _) => {}
            }
        }
        if let (true, Some(dg)) = (sent, dg) {
            // Counted once (not per session): the pilot pairs its own
            // datagram count with `chunks_sent` to measure true loss, and it
            // receives sensor datagrams on the same socket as video chunks.
            // Messages on streams stay out of it for the same reason.
            let c = &self.inner.counters;
            c.chunks_sent.fetch_add(1, Ordering::Relaxed);
            c.bytes_sent.fetch_add(dg.len() as u64, Ordering::Relaxed);
        }
        if refused {
            return Err(too_large);
        }
        Ok(())
    }

    /// A place for the newest large message of each `latest` sensor channel.
    fn slots(&self, streams: u8) -> HashMap<u8, Slot> {
        if streams == 0 {
            return HashMap::new();
        }
        self.inner
            .cfg
            .channels
            .iter()
            .filter(|c| c.kind == ChannelKind::Sensor && c.delivery == Delivery::Latest)
            .map(|c| (c.id, Slot::new(c.id)))
            .collect()
    }

    /// A queue per `every` sensor channel, for a pilot that reads streams. An
    /// older pilot gets those channels as datagrams, the best it can do.
    fn outboxes(&self, streams: u8) -> HashMap<u8, Outbox> {
        if streams == 0 {
            return HashMap::new();
        }
        self.inner
            .cfg
            .channels
            .iter()
            .filter(|c| c.kind == ChannelKind::Sensor && c.delivery == Delivery::Every)
            .map(|c| (c.id, Outbox::new(c.id, c.message_limit())))
            .collect()
    }

    fn commands(&self) -> impl Iterator<Item = &ChannelSpec> {
        let all = self.inner.cfg.channels.iter();
        all.filter(|c| c.kind == ChannelKind::Command)
    }

    fn gap(&self, st: &SessionState, channel: u8, missed: u32, reason: GapReason) {
        tracing::warn!(session = %st.signal_id, channel, missed, reason = reason.as_str(), "messages missed");
        let _ = self.inner.events.try_send(Event::MessageGap {
            signal_id: st.signal_id.clone(),
            channel,
            missed,
            reason,
        });
    }

    /// Accept the driver's command streams until the session ends; aborting it
    /// aborts every reader, so nothing arrives after `SessionEnded`.
    async fn read_commands(self, st: Arc<SessionState>) {
        let Some(mut streams) = st.transport.take_streams() else {
            return;
        };
        if st.role != Role::Driver {
            return; // dropping the receiver refuses every stream (ADR 0012)
        }
        // One stream per channel at a time, and room for a replacement to
        // arrive before the one it replaces is seen to be reset.
        let most = 2 * self.commands().count();
        let mut readers = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                s = streams.recv() => {
                    let Some(s) = s else { break };
                    if readers.len() < most {
                        readers.spawn(self.clone().read_command_stream(st.clone(), s));
                    }
                }
                Some(_) = readers.join_next() => {}
            }
        }
        while readers.join_next().await.is_some() {}
    }

    async fn read_command_stream(
        self,
        st: Arc<SessionState>,
        mut stream: seyd_transport::StreamReceiver,
    ) {
        let Some(id) = messages::read_channel(&mut stream).await else {
            return;
        };
        let Some(ch) = self.commands().find(|c| c.id == id) else {
            tracing::debug!(channel = id, "stream for a channel that takes none");
            return;
        };
        let limit = ch.message_limit();
        while let Some(m) = messages::read_message(&mut stream, limit).await {
            if !self.deliver_command(&st, ch, m, true).await {
                return;
            }
        }
    }

    /// Hand one command to the host, unless it was overtaken or is too old.
    /// `false` when the host is gone.
    async fn deliver_command(
        &self,
        st: &SessionState,
        ch: &ChannelSpec,
        m: messages::Message,
        numbered: bool,
    ) -> bool {
        // Held until the host has the command, so two readers of one channel
        // cannot hand theirs over in the wrong order.
        let mut last = st.last.lock().await;
        if st.ending.get().is_some() {
            return false;
        }
        if numbered {
            let seen = last.get(&ch.id).copied();
            let missed = match ch.delivery {
                Delivery::Every => messages::skipped(seen.unwrap_or(0), m.seq),
                Delivery::Latest => messages::newer(seen, m.seq).then_some(0),
            };
            let Some(missed) = missed else { return true };
            last.insert(ch.id, m.seq);
            if missed > 0 {
                self.gap(st, ch.id, missed, GapReason::Skipped);
            }
        }
        if let Some(limit) = ch.age_limit_ms() {
            let begun = m.begun.duration_since(self.inner.epoch).as_micros() as u64;
            let age = st.clock.age_ms(m.send_ts, begun);
            if age.is_some_and(|age| age > limit) {
                let reason = GapReason::TooOld;
                self.gap(st, ch.id, 1, reason);
                let _ = st.lines.send(encode_line(&ToPilot::MessageGap {
                    ch: ch.id,
                    missed: 1,
                    reason: reason.as_str(),
                }));
                return true;
            }
        }
        let command = Event::Command {
            channel: ch.id,
            payload: m.payload,
        };
        let Some(watch) = self.inner.watches.get(&ch.id) else {
            return self.inner.events.send(command).await.is_ok();
        };
        let mut w = watch.lock().await;
        if std::mem::take(&mut w.silent) {
            self.silence(ch.id, false).await;
        }
        let taken = self.inner.events.send(command).await.is_ok();
        let now = tokio::time::Instant::now();
        if w.heard.replace(now).is_none() {
            let limit = Duration::from_millis(ch.deadline_ms.into());
            tokio::spawn(self.clone().watch_silence(ch.id, now + limit, limit));
        }
        taken
    }

    /// Wait for a command channel to go silent, report it, and be done: the next
    /// command starts a new watch.
    async fn watch_silence(self, channel: u8, mut due: tokio::time::Instant, limit: Duration) {
        loop {
            tokio::time::sleep_until(due).await;
            let mut w = self.inner.watches[&channel].lock().await;
            let Some(heard) = w.heard else { return };
            due = heard + limit;
            if due <= tokio::time::Instant::now() {
                *w = Watch {
                    heard: None,
                    silent: true,
                };
                self.silence(channel, true).await;
                return;
            }
        }
    }

    async fn silence(&self, channel: u8, silent: bool) {
        tracing::info!(channel, silent, "commands");
        let _ = self
            .inner
            .events
            .send(Event::Silence { channel, silent })
            .await;
    }

    /// Accept sessions from the endpoint forever.
    pub async fn accept_loop(self, endpoint: Arc<Endpoint>) {
        while let Some(session) = endpoint.accept().await {
            tokio::spawn(self.clone().run_session(Arc::new(session)));
        }
    }

    /// Serve a session that did not come from the endpoint — a relayed one
    /// (ADR 0010). It is treated exactly like an accepted WebTransport session;
    /// only its path label differs.
    pub fn serve(&self, session: Session) {
        tokio::spawn(self.clone().run_session(Arc::new(session)));
    }

    async fn frame_sender(self) {
        loop {
            let next = self.inner.queue.lock().unwrap().frames.pop_front();
            match next {
                Some((channel, frame)) => self.send_frame(channel, frame).await,
                None => self.inner.slot_notify.notified().await,
            }
        }
    }

    async fn send_frame(&self, channel: u8, frame: VideoFrame) {
        let sessions: Vec<Arc<SessionState>> = self
            .inner
            .sessions
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect();
        let frame_id = match self.inner.frame_ids.get(&channel) {
            Some(f) => f.fetch_add(1, Ordering::Relaxed),
            None => return,
        };
        if sessions.is_empty() {
            return;
        }
        let profile = self.profile();
        // FEC rates in force: the profile's, or what ABR moved them to; and
        // the bitrate currently asked of the publisher, for the keyframe
        // allowance in admission control.
        let ((fec_delta, fec_key), bitrate_kbps) = {
            let abr = self.inner.abr.lock().unwrap();
            (abr.fec, abr.bitrate_kbps)
        };
        let fec_pct = if frame.keyframe { fec_key } else { fec_delta };
        let fps = self
            .inner
            .cfg
            .channels
            .iter()
            .find(|c| c.id == channel)
            .map(|c| c.fps)
            .filter(|f| *f > 0)
            .unwrap_or(30);
        let pack = packer::pack_video(
            FrameParams {
                channel_id: channel,
                frame_id,
                keyframe: frame.keyframe,
                fec_pct,
                chunk_len: self.inner.cfg.chunk_len,
                send_ts: self.now_us() as u32,
                meta: Some(FrameMeta {
                    capture_ts_us: frame.capture_ts_us,
                    seq_in_gop: 0,
                }),
            },
            &frame.data,
        );
        let wire_bytes: usize = pack.chunks.iter().map(|c| c.len()).sum();
        let threshold =
            profile.drop_threshold_bytes_at(self.inner.ceiling_kbps(profile, channel), fps);
        let mut sent_any = false;
        tracing::trace!(
            frame_id,
            keyframe = frame.keyframe,
            bytes = frame.data.len(),
            wire_bytes,
            chunks = pack.chunks.len(),
            "frame"
        );

        for s in &sessions {
            // Admission control before the first chunk leaves: whole frame or
            // nothing. A delta frame that would not fit the remaining send
            // buffer — or arrives while the bytes already queued exceed the
            // profile's backlog budget — is skipped cleanly. Keyframes always go.
            let space = s.transport.send_buffer_space();
            let queued = s.transport.send_buffer_queued();
            if frame.keyframe {
                s.skip_until_key.store(false, Ordering::Relaxed);
                s.skip_deadline_ms.store(0, Ordering::Relaxed);
            } else if s.skip_until_key.load(Ordering::Relaxed)
                && self.now_ms() < s.skip_deadline_ms.load(Ordering::Relaxed)
            {
                self.inner
                    .counters
                    .frames_dropped_backlog
                    .fetch_add(1, Ordering::Relaxed);
                continue;
            } else {
                let allowance = keyframe_allowance(
                    s.last_keyframe
                        .lock()
                        .unwrap()
                        .map(|(at, bytes)| (at.elapsed(), bytes)),
                    bitrate_kbps,
                );
                let threshold = if s.transport.takes_pictures() {
                    paced_threshold(threshold, s.transport.stats().estimate_kbps)
                } else {
                    threshold
                };
                let over = backlog_exceeds(queued, threshold, allowance);
                let sustained = backlog_sustained(
                    over,
                    &mut s.backlog_since.lock().unwrap(),
                    Instant::now(),
                    BACKLOG_SUSTAIN,
                );
                if wire_bytes > space || sustained {
                    self.inner
                        .counters
                        .frames_dropped_backlog
                        .fetch_add(1, Ordering::Relaxed);
                    s.skip_until_key.store(true, Ordering::Relaxed);
                    s.skip_deadline_ms.store(
                        self.now_ms() + self.profile().recovery_grace_ms as u64,
                        Ordering::Relaxed,
                    );
                    tracing::debug!(
                        frame_id,
                        wire_bytes,
                        queued,
                        allowance,
                        threshold,
                        "delta frame dropped: backlog; skipping until keyframe"
                    );
                    let asked = self.request_recovery(channel, "backlog");
                    self.arm_resume(asked);
                    continue;
                }
            }
            if s.transport.takes_pictures() {
                // One track, for the channel the pilot page shows (ADR 0014).
                if Some(channel) != self.first_video() {
                    continue;
                }
                let sent = s
                    .transport
                    .send_video(frame.data.clone(), frame.capture_ts_us);
                if sent.is_ok() {
                    sent_any = true;
                    if frame.keyframe {
                        *s.last_keyframe.lock().unwrap() = Some((Instant::now(), frame.data.len()));
                    }
                }
                continue;
            }
            let mut ok = true;
            for c in &pack.chunks {
                let mut tries = 0;
                loop {
                    match s.transport.send_datagram(c.clone()) {
                        Ok(()) => break,
                        Err(SendError::Blocked) if frame.keyframe && tries < 50 => {
                            tries += 1;
                            tokio::time::sleep(Duration::from_millis(1)).await;
                        }
                        Err(_) => {
                            ok = false;
                            break;
                        }
                    }
                }
                if !ok {
                    break;
                }
            }
            if ok {
                sent_any = true;
                if frame.keyframe {
                    *s.last_keyframe.lock().unwrap() = Some((Instant::now(), wire_bytes));
                }
            }
        }
        if sent_any {
            let c = &self.inner.counters;
            c.frames_sent.fetch_add(1, Ordering::Relaxed);
            c.chunks_sent
                .fetch_add(pack.chunks.len() as u64, Ordering::Relaxed);
            c.parity_sent
                .fetch_add(pack.parity_chunks as u64, Ordering::Relaxed);
            c.bytes_sent.fetch_add(wire_bytes as u64, Ordering::Relaxed);
            if frame.keyframe {
                self.inner.abr.lock().unwrap().last_keyframe_sent = Some(Instant::now());
            }
        }
    }

    /// The video channel a pilot page shows, and the one WebRTC carries.
    fn first_video(&self) -> Option<u8> {
        let mut channels = self.inner.cfg.channels.iter();
        channels
            .find(|c| c.kind == ChannelKind::Video)
            .map(|c| c.id)
    }

    async fn run_session(self, transport: Arc<Session>) {
        let tid = transport.session_id();
        let remote = transport
            .remote_addr()
            .map(|a| a.to_string())
            .unwrap_or_else(|| format!("{:?}", transport.kind()).to_lowercase());
        let Ok(Some((mut reader, mut writer))) =
            tokio::time::timeout(Duration::from_secs(5), transport.control()).await
        else {
            tracing::warn!(%remote, "session opened no control stream within 5 s");
            transport.close(1, "no control stream");
            return;
        };
        // The pilot speaks first.
        let Ok(Some(first)) = tokio::time::timeout(
            HELLO_TIMEOUT,
            seyd_transport::control::read_line(&mut reader),
        )
        .await
        else {
            transport.close(1, "no hello");
            return;
        };
        let (signal_id, token, streams) = match serde_json::from_str::<FromPilot>(&first) {
            Ok(FromPilot::Hello {
                proto: 2,
                session_id,
                token,
                streams,
                ..
            }) => (session_id, token, streams),
            Ok(FromPilot::Hello { proto, .. }) => {
                let _ = seyd_transport::control::write_line(
                    &mut writer,
                    &encode_line(&ToPilot::Denied {
                        reason: "unsupported proto",
                    }),
                )
                .await;
                transport.close(1, &format!("proto {proto}"));
                return;
            }
            _ => {
                transport.close(1, "expected hello");
                return;
            }
        };
        let role = match self.authorize(&signal_id, token.as_deref()).await {
            Ok(role) => role,
            Err(reason) => return refuse(&transport, &mut writer, &remote, reason).await,
        };

        let (lines_tx, mut lines_rx) = mpsc::unbounded_channel::<String>();
        let state = Arc::new(SessionState {
            transport: transport.clone(),
            signal_id: signal_id.clone(),
            role,
            lines: lines_tx,
            skip_until_key: std::sync::atomic::AtomicBool::new(false),
            skip_deadline_ms: std::sync::atomic::AtomicU64::new(0),
            pilot: Mutex::new(PilotSample::default()),
            last_keyframe: Mutex::new(None),
            backlog_since: Mutex::new(None),
            outboxes: self.outboxes(streams),
            slots: self.slots(streams),
            budget: Budget::new(self.inner.message_kbps.clone()),
            clock: PilotClock::default(),
            last: LastSeen::default(),
            ending: std::sync::OnceLock::new(),
            ending_notify: tokio::sync::Notify::new(),
        });
        if let Err(reason) = self.admit(tid, state.clone()) {
            return refuse(&transport, &mut writer, &remote, reason).await;
        }
        // What the pilot is told it is on. A relayed session is never
        // dressed up as a direct one: the label reaches the HUD (ADR 0010).
        let path_label = match transport.kind() {
            seyd_transport::SessionKind::Relay => "relay",
            seyd_transport::SessionKind::WebRtc => "webrtc",
            seyd_transport::SessionKind::Direct => match transport.remote_addr() {
                Some(a) if a.ip().is_ipv6() => "host6",
                _ => "host",
            },
        }
        .to_string();
        let _ = state.lines.send(encode_line(&ToPilot::Welcome {
            session_id: &signal_id,
            role: role.as_str(),
            channels: &self.inner.cfg.channels,
            qos: self.profile().pilot_config(),
            t_agent_us: self.now_us(),
        }));
        let _ = self
            .inner
            .events
            .send(Event::SessionStarted {
                signal_id: signal_id.clone(),
                role,
                path_label: path_label.clone(),
            })
            .await;
        tracing::info!(session = %signal_id, %remote, role = role.as_str(), "session started");

        // Writer task: serialises every line to the control stream.
        let writer_task = tokio::spawn(async move {
            while let Some(line) = lines_rx.recv().await {
                if seyd_transport::control::write_line(&mut writer, &line)
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });

        // Datagram task: command channels from the driver.
        let engine = self.clone();
        let st = state.clone();
        let dg_task = tokio::spawn(async move {
            let Some(mut rx) = st.transport.take_datagrams() else {
                return;
            };
            while let Some(dg) = rx.recv().await {
                let Some((h, payload)) = ChunkHeader::parse(&dg) else {
                    continue;
                };
                let Some(ch) = engine
                    .inner
                    .cfg
                    .channels
                    .iter()
                    .find(|c| c.id == h.channel_id)
                else {
                    continue;
                };
                if ch.kind != ChannelKind::Command || st.role != Role::Driver {
                    continue;
                }
                let m = messages::Message {
                    seq: u32::from(h.frame_id),
                    send_ts: h.send_ts,
                    begun: Instant::now(),
                    payload: Bytes::copy_from_slice(payload),
                };
                // An `every` command in a datagram is from an older pilot, whose
                // numbers are not the stream's.
                let numbered = ch.delivery == Delivery::Latest;
                if !engine.deliver_command(&st, ch, m, numbered).await {
                    return;
                }
            }
        });

        // Message tasks: sensor messages out on streams, commands in.
        let outbox_task = {
            let st = state.clone();
            tokio::spawn(async move {
                let every = st
                    .outboxes
                    .values()
                    .map(|o| o.run(&st.transport, &st.budget));
                let latest = st.slots.values().map(|o| o.run(&st.transport, &st.budget));
                tokio::join!(
                    futures_util::future::join_all(every),
                    futures_util::future::join_all(latest)
                );
            })
        };
        let inbox_task = tokio::spawn(self.clone().read_commands(state.clone()));

        // Stats task: 1 Hz agent-stats.
        let engine = self.clone();
        let st = state.clone();
        let stats_task = tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            loop {
                tick.tick().await;
                let c = &engine.inner.counters;
                let p = st.transport.stats();
                let abr = {
                    let a = engine.inner.abr.lock().unwrap();
                    AbrView {
                        message_kbps: a.message_kbps,
                        bitrate_kbps: a.bitrate_kbps,
                        fec: a.fec,
                        reason: a.reason,
                        loss_pct: a.loss_pct,
                        loss_pilot_pct: a.loss_pilot_pct,
                    }
                };
                let v = serde_json::json!({
                    "frames_in": c.frames_in.load(Ordering::Relaxed),
                    "frames_sent": c.frames_sent.load(Ordering::Relaxed),
                    "frames_dropped_backlog": c.frames_dropped_backlog.load(Ordering::Relaxed),
                    "frames_skipped_stale": c.frames_skipped_stale.load(Ordering::Relaxed),
                    "keyframes_requested": c.keyframes_requested.load(Ordering::Relaxed),
                    "chunks_sent": c.chunks_sent.load(Ordering::Relaxed),
                    "parity_sent": c.parity_sent.load(Ordering::Relaxed),
                    "bytes_sent": c.bytes_sent.load(Ordering::Relaxed),
                    "rtt_ms": p.rtt_ms, "min_rtt_ms": p.min_rtt_ms, "cwnd": p.cwnd,
                    "estimate_kbps": p.estimate_kbps, "delivery_kbps": p.delivery_kbps, "lost_packets": p.lost_packets, "mtu": p.current_mtu,
                    "abr_bitrate_kbps": abr.bitrate_kbps, "abr_ceiling_kbps": engine.ceiling_kbps(0),
                    "abr_fec_delta": abr.fec.0, "abr_fec_key": abr.fec.1, "abr_reason": abr.reason, "message_kbps": abr.message_kbps,
                    "abr_loss_pct": abr.loss_pct.map(|x| (x * 10.0).round() / 10.0),
                    "abr_loss_pilot_pct": abr.loss_pilot_pct.map(|x| (x * 10.0).round() / 10.0),
                });
                if st.lines.send(encode_line(&ToPilot::AgentStats(v))).is_err() {
                    break;
                }
            }
        });

        // Control reader (this task).
        let mut reason = "pilot-closed".to_string();
        let mut hang_up: Option<tokio::time::Instant> = None;
        loop {
            tokio::select! {
                _ = state.ending_notify.notified(), if hang_up.is_none() => {
                    let why = state.ending.get().map_or("", |r| r);
                    let _ = state.lines.send(encode_line(&ToPilot::Ended { reason: why }));
                    // Closing discards what is still queued, and the pilot needs
                    // the reason. It says goodbye when it has it.
                    hang_up = Some(tokio::time::Instant::now() + HANG_UP);
                }
                _ = async { tokio::time::sleep_until(hang_up.unwrap()).await }, if hang_up.is_some() => break,
                line = seyd_transport::control::read_line(&mut reader) => {
                    let Some(line) = line else { break };
                    match serde_json::from_str::<FromPilot>(&line) {
                        Ok(FromPilot::Ping { t1 }) => {
                            state.clock.ping(t1, self.now_us());
                            let _ = state.lines.send(encode_line(&ToPilot::Pong { t1, t2: self.now_us() }));
                        }
                        Ok(FromPilot::Loss { ch, .. }) => {
                            let asked = self.request_recovery(ch, "pilot-loss");
                            self.arm_resume(asked);
                        }
                        Ok(FromPilot::RequestKeyframe { ch }) => {
                            // Always answered with an IDR, so no resume timer.
                            let _ = self.request_recovery(ch, "pilot-request");
                        }
                        Ok(FromPilot::SetQos { profile }) => {
                            match seyd_qos::get(&profile) {
                                // The profile is the robot's, shared by every session, so
                                // only the driver may move it. An observer is told what is
                                // in force instead of being left waiting.
                                Some(_) if role != Role::Driver => {
                                    let p = self.profile();
                                    let _ = state.lines.send(encode_line(&ToPilot::QosAck { profile: p.name, qos: p.pilot_config(), publisher: "unavailable" }));
                                }
                                Some(p) => {
                                    self.set_profile(p, "pilot-request");
                                    let _ = state.lines.send(encode_line(&ToPilot::QosAck { profile: p.name, qos: p.pilot_config(), publisher: "requested" }));
                                }
                                None => tracing::debug!(%profile, "unknown qos profile"),
                            }
                        }
                        Ok(FromPilot::PilotStats(v)) => {
                            tracing::trace!(stats = %v, "pilot-stats");
                            self.note_pilot_stats(&state, &v);
                        }
                        Ok(FromPilot::Bye) => { reason = "bye".into(); break; }
                        Ok(FromPilot::Hello { .. }) => {}
                        Ok(FromPilot::Unknown) => {}
                        Err(e) => tracing::debug!(error = %e, "bad control line"),
                    }
                }
                _ = transport.keyframe_wanted() => {
                    if let Some(ch) = self.first_video() {
                        let _ = self.request_recovery(ch, "pilot-request");
                    }
                }
                _ = transport.closed() => { reason = "transport-closed".into(); break; }
            }
        }
        self.inner.sessions.lock().unwrap().remove(&tid);
        if let Some(why) = state.ending.get() {
            reason = why.clone();
        }
        transport.close(0, &reason);
        writer_task.abort();
        dg_task.abort();
        stats_task.abort();
        outbox_task.abort();
        inbox_task.abort();
        tracing::info!(session = %signal_id, %reason, "session ended");
        for o in state.outboxes.values() {
            let missed = o.undelivered();
            if missed > 0 {
                self.gap(&state, o.channel, missed, GapReason::SessionEnded);
            }
        }
        let _ = self
            .inner
            .events
            .send(Event::SessionEnded { signal_id, reason })
            .await;
    }

    /// Pair the pilot's counters with ours: `chunks_sent` vs `chunks_rx`
    /// between two reports is the true chunk loss over that window (a frame
    /// whose chunks were *all* lost is invisible to the pilot alone).
    ///
    /// Both halves of the pair are read by the *pilot*, at the instant our
    /// `agent-stats` reached it (`chunks_sent_seen` / `chunks_rx_seen`).
    /// Aligning them on one clock is the whole point. This used to difference
    /// our own send log as of (now − rtt − 100 ms) against a `chunks_rx` taken
    /// at a different moment, so the two ends of the ratio covered windows
    /// offset by ~100 ms. Whenever the chunk rate varied across that offset —
    /// a keyframe, a pan changing frame sizes — the mismatch surfaced as loss,
    /// and because the result was clamped at zero the negative excursions were
    /// discarded while the positive ones survived. That rectified ordinary
    /// rate variation into a steady 0.25–2.7 % phantom loss, comfortably above
    /// the controller's 0.2 % FEC threshold, and the bitrate flapped
    /// 3000↔2760↔2500 kbps against a link that was losing nothing at all.
    /// Chunks in flight at the sampling instant still bias both endpoints, but
    /// equally, so they cancel in the difference.
    fn note_pilot_stats(&self, st: &SessionState, v: &serde_json::Value) {
        let get = |k: &str| v.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
        let opt = |k: &str| v.get(k).and_then(|x| x.as_u64());
        let rx = get("chunks_rx");
        let missing = get("chunks_missing");
        let incomplete = get("frames_incomplete");
        // Timed-out frames whose chunks then arrived late are jitter, not loss.
        let timed_out = get("frames_timed_out_late");
        let now = Instant::now();
        // A pilot too old to send the pair leaves `loss_pct` at None: the ABR
        // then runs on residual loss and latency alone, which is strictly
        // better than steering on a number we cannot compute correctly.
        let pair = opt("chunks_sent_seen").zip(opt("chunks_rx_seen"));
        let mut ps = st.pilot.lock().unwrap();
        if let Some((sent_seen, rx_seen)) = pair {
            ps.pairs.push_back((now, sent_seen, rx_seen));
            while ps
                .pairs
                .front()
                .is_some_and(|(t, _, _)| now.duration_since(*t) > Duration::from_secs(5))
            {
                ps.pairs.pop_front();
            }
            if let (Some(first), Some(last)) = (ps.pairs.front(), ps.pairs.back()) {
                if let Some(pct) = windowed_loss_pct(
                    last.0.duration_since(first.0),
                    last.1.saturating_sub(first.1),
                    last.2.saturating_sub(first.2),
                ) {
                    ps.loss_pct = Some(pct);
                }
            }
        }
        if rx + missing > 0 {
            ps.loss_pilot_pct = Some(missing as f64 / (rx + missing) as f64 * 100.0);
        }
        if let Some((i0, t0)) = ps.last_incomplete {
            let genuine = incomplete
                .saturating_sub(i0)
                .saturating_sub(timed_out.saturating_sub(t0));
            ps.incomplete_delta += genuine;
        }
        ps.last_incomplete = Some((incomplete, timed_out));
    }

    /// 1 Hz: feed the controller the worst session's view and apply.
    async fn abr_loop(self) {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let sessions: Vec<Arc<SessionState>> = self
                .inner
                .sessions
                .lock()
                .unwrap()
                .values()
                .cloned()
                .collect();
            if sessions.is_empty() {
                continue;
            }
            let profile = self.profile();
            let backlog_total = self
                .inner
                .counters
                .frames_dropped_backlog
                .load(Ordering::Relaxed);
            let mut sample = AbrSample::default();
            let mut worst_inflation = f64::MIN;
            let mut loss_pilot = 0.0f64;
            for st in &sessions {
                let p = st.transport.stats();
                let mut ps = st.pilot.lock().unwrap();
                let lost_delta = p.lost_packets.saturating_sub(ps.prev_lost_packets);
                ps.prev_lost_packets = p.lost_packets;
                if st.transport.takes_pictures() {
                    // It measures the link itself, which says more than the
                    // round trip does.
                    let e = p.estimate_kbps;
                    sample.estimate_kbps = Some(sample.estimate_kbps.map_or(e, |x| x.min(e)));
                }
                let inflation = p.rtt_ms - p.min_rtt_ms;
                if !st.transport.takes_pictures() && inflation > worst_inflation {
                    worst_inflation = inflation;
                    sample.rtt_ms = p.rtt_ms;
                    sample.min_rtt_ms = p.min_rtt_ms;
                }
                sample.delivery_kbps = sample.delivery_kbps.max(p.delivery_kbps);
                sample.send_kbps = sample.send_kbps.max(p.delivery_kbps);
                sample.lost_packets_delta += lost_delta;
                sample.pilot_frames_incomplete_delta += std::mem::take(&mut ps.incomplete_delta);
                if let Some(l) = ps.loss_pct {
                    sample.pilot_chunk_loss_pct =
                        Some(sample.pilot_chunk_loss_pct.map_or(l, |x: f64| x.max(l)));
                }
                loss_pilot = loss_pilot.max(ps.loss_pilot_pct.unwrap_or(0.0));
                let kbps = (st.budget.take_used() / 125) as u32; // over the last second
                sample.message_kbps = sample.message_kbps.max(kbps);
            }
            let mut abr = self.inner.abr.lock().unwrap();
            sample.keyframe_just_sent = abr
                .last_keyframe_sent
                .is_some_and(|t| t.elapsed() < Duration::from_millis(1200));
            abr.loss_pct = sample.pilot_chunk_loss_pct;
            abr.loss_pilot_pct = Some(loss_pilot);
            sample.frames_dropped_backlog_delta = backlog_total.saturating_sub(abr.prev_backlog);
            abr.prev_backlog = backlog_total;
            abr.message_kbps = sample.message_kbps;
            let video_channels: Vec<u8> = self
                .inner
                .cfg
                .channels
                .iter()
                .filter(|c| c.kind == ChannelKind::Video)
                .map(|c| c.id)
                .collect();
            for ch in video_channels.iter().copied() {
                let ctl = abr.controllers.entry(ch).or_insert_with(|| {
                    AbrController::with_ceiling(profile, self.inner.publisher_max_kbps(ch))
                });
                let Some(d) = ctl.step(&sample) else { continue };
                abr.fec = (d.fec_delta_pct, d.fec_key_pct);
                abr.reason = d.reason;
                if d.bitrate_changed {
                    let up = d.max_bitrate_kbps > abr.bitrate_kbps;
                    abr.bitrate_kbps = d.max_bitrate_kbps;
                    let mut cfg = self.inner.publisher_config(
                        profile,
                        ch,
                        if up { "abr-up" } else { "abr-down" },
                    );
                    cfg["maxBitrateKbps"] = serde_json::json!(d.max_bitrate_kbps);
                    cfg["suggestedFps"] = serde_json::json!(d.suggested_fps);
                    let _ = self.inner.events.try_send(Event::RequestedConfig(cfg));
                }
                tracing::info!(
                    channel = ch,
                    bitrate = d.max_bitrate_kbps,
                    fec_delta = d.fec_delta_pct,
                    fec_key = d.fec_key_pct,
                    reason = d.reason,
                    loss = ?sample.pilot_chunk_loss_pct,
                    loss_pilot_est = loss_pilot,
                    residual = sample.pilot_frames_incomplete_delta,
                    kf_recent = sample.keyframe_just_sent,
                    rtt = sample.rtt_ms,
                    min_rtt = sample.min_rtt_ms,
                    "abr"
                );
            }

            // Messages follow the link down, and back up (ADR 0013).
            if let Some(link) = abr.controllers.values().map(|c| c.link_kbps()).min() {
                self.inner.share_with_messages(link);
            }

            // Which encoding those bits buy (ADR 0008). Stepped every tick and
            // not only when the bitrate moved, so a link that recovers while
            // sitting at a steady target still climbs back up the ladder.
            let target = abr.bitrate_kbps;
            let mut sim = self.inner.simulcast.lock().unwrap();
            for ch in video_channels {
                let Some(st) = sim.get_mut(&ch) else { continue };
                let Some(sel) = st.selector.step(target) else {
                    continue;
                };
                // Armed, not applied: `push_video_layer` completes the switch on
                // the target layer's next keyframe.
                st.pending = Some(sel.layer);
                let _ = self.inner.events.try_send(Event::LayerChanged {
                    channel: ch,
                    layer: sel.layer,
                    name: st.selector.current_name().to_string(),
                    reason: sel.reason,
                });
                tracing::info!(
                    channel = ch,
                    layer = sel.layer,
                    name = st.selector.current_name(),
                    reason = sel.reason,
                    target_kbps = target,
                    "simulcast"
                );
            }
        }
    }

    fn now_ms(&self) -> u64 {
        self.inner.epoch.elapsed().as_millis() as u64
    }

    /// After asking for a recovery point that will not produce a keyframe,
    /// set the time at which the sender gives up waiting and resumes deltas.
    ///
    /// Without this a stream recovered by intra-refresh or an LTR reference
    /// latches silent: `skip_until_key` is cleared only by a keyframe, and one
    /// never comes.
    fn arm_resume(&self, asked: Option<Recovery>) {
        let Some(kind) = asked else { return };
        if kind.yields_keyframe() {
            return;
        }
        let grace = Duration::from_millis(self.profile().recovery_grace_ms as u64);
        let mut q = self.inner.queue.lock().unwrap();
        q.resume_at = Some(Instant::now() + grace);
    }

    /// Ask the publisher for a recovery point, climbing the ladder only as far
    /// as the situation needs.
    ///
    /// Returns the rung asked for, so the caller can decide how long to wait:
    /// only `Idr` promises a keyframe.
    fn request_recovery(&self, channel: u8, reason: &'static str) -> Option<Recovery> {
        // One request per 250 ms: a lost delta frame smears the picture until
        // a recovery point arrives, so waiting longer costs the operator more
        // than the keyframe costs the link. Spurious requests are avoided at
        // the source (adaptive close-out in the pilot), not by waiting here.
        let min_gap = Duration::from_millis(250);
        let now = Instant::now();
        let mut last = self.inner.last_recovery.lock().unwrap();
        let previous = last.get(&channel).copied();
        if let Some(p) = previous {
            if now.duration_since(p.last) < min_gap {
                return None;
            }
        }

        let grace = Duration::from_millis(self.profile().recovery_grace_ms as u64);
        let kind = if reason == "pilot-request" {
            // The pilot's decoder cannot start or resync without a key frame;
            // no cheaper rung can answer this one.
            Recovery::Idr
        } else if !self.inner.cfg.recovery_ladder {
            Recovery::Idr
        } else {
            match previous {
                // Quiet for a while: an isolated loss, start cheap again.
                Some(p) if now.duration_since(p.last) >= RECOVERY_ESCALATE_WINDOW => Recovery::Ltr,
                // This rung has had its grace period and loss continues, so it
                // did not work — climb.
                Some(p) if now.duration_since(p.rung_since) >= grace => p.rung.escalate(),
                // Still inside the grace: the publisher has not had time yet.
                Some(p) => p.rung,
                None => Recovery::Ltr,
            }
        };

        // `pilot-request` is an out-of-band demand for a key chunk, not a rung.
        // Recording it as one pins the ladder at IDR for every later loss,
        // because IDR escalates to itself — which is how the cheaper rungs
        // became unreachable the first time this ran against a real pilot.
        let ladder_rung = reason != "pilot-request";
        let (rung, rung_since) = match previous {
            _ if !ladder_rung => previous
                .map(|p| (p.rung, p.rung_since))
                .unwrap_or((Recovery::Ltr, now)),
            Some(p) if p.rung == kind => (kind, p.rung_since),
            _ => (kind, now),
        };
        last.insert(
            channel,
            RecoveryState {
                last: now,
                rung,
                rung_since,
            },
        );
        drop(last);

        self.inner
            .counters
            .keyframes_requested
            .fetch_add(1, Ordering::Relaxed);
        let _ = self.inner.events.try_send(Event::RecoveryRequest {
            channel,
            kind: kind.as_str(),
            reason,
        });
        Some(kind)
    }
}

/// How long a pilot has to hang up after it was told the session is over.
const HANG_UP: Duration = Duration::from_secs(1);

/// Tell a pilot why it is not getting in, then hang up.
async fn refuse(
    transport: &Session,
    writer: &mut seyd_transport::ControlWriter,
    remote: &str,
    reason: &'static str,
) {
    tracing::warn!(%remote, reason, "session refused");
    let line = encode_line(&ToPilot::Denied { reason });
    let _ = seyd_transport::control::write_line(writer, &line).await;
    // Closing discards what is still queued, and the pilot needs the reason.
    let _ = tokio::time::timeout(Duration::from_millis(250), transport.closed()).await;
    transport.close(1, reason);
}

#[cfg(test)]
mod tests {
    use super::*;
    use seyd_qos::BALANCED;

    const W: Duration = Duration::from_secs(5);

    #[test]
    fn clean_link_reads_zero() {
        assert_eq!(windowed_loss_pct(W, 1000, 1000), Some(0.0));
    }

    fn near(got: Option<f64>, want: f64) {
        let g = got.expect("expected a measurement");
        assert!((g - want).abs() < 1e-9, "got {g}, want {want}");
    }

    #[test]
    fn loss_is_the_shortfall_against_what_was_sent() {
        near(windowed_loss_pct(W, 1000, 950), 5.0);
        near(windowed_loss_pct(W, 200, 100), 50.0);
    }

    #[test]
    fn in_flight_skew_reads_zero_not_negative() {
        // The pilot can have received a few chunks the agent had not yet
        // counted when it composed agent-stats; that is skew, not gain.
        assert_eq!(windowed_loss_pct(W, 1000, 1008), Some(0.0));
    }

    #[test]
    fn a_window_too_short_or_too_small_yields_nothing() {
        assert_eq!(windowed_loss_pct(Duration::from_secs(2), 1000, 900), None);
        assert_eq!(windowed_loss_pct(W, 49, 0), None);
    }

    #[test]
    fn a_keyframe_keeps_a_shallow_contiguous_queue() {
        // The ordinary case: the sender is a frame or two behind and the queued
        // deltas run straight into this keyframe. Discarding them would skip
        // that motion and show the operator a jump instead.
        assert!(!keyframe_flushes_queue(0, false));
        assert!(!keyframe_flushes_queue(1, false));
        assert!(!keyframe_flushes_queue(KEYFRAME_FLUSH_FRAMES - 1, false));
    }

    #[test]
    fn a_keyframe_flushes_deltas_that_lead_nowhere() {
        // Chain already broken: a gap sits between these and the keyframe
        // whatever we do, so sending them only delays the recovery point.
        assert!(keyframe_flushes_queue(1, true));
        assert!(keyframe_flushes_queue(0, true));
        // Sender far enough behind that draining beats the motion.
        assert!(keyframe_flushes_queue(KEYFRAME_FLUSH_FRAMES, false));
        assert!(keyframe_flushes_queue(MAX_QUEUED_FRAMES, false));
    }

    #[test]
    fn backlog_is_measured_on_queued_bytes_not_free_space() {
        // balanced at 30 fps: 2 frames = 25 000 B. Nothing queued → admit.
        let threshold = BALANCED.drop_threshold_bytes(30);
        assert!(!backlog_exceeds(0, threshold, 0));
        assert!(
            !backlog_exceeds(threshold, threshold, 0),
            "at the budget still admits"
        );
        // One byte over the budget drops, whatever the buffer's total size —
        // the old free-space check needed ~725 KB queued to reach this point.
        assert!(backlog_exceeds(threshold + 1, threshold, 0));
    }

    #[test]
    fn a_backlog_shorter_than_a_probe_rtt_does_not_drop() {
        // BBR's ProbeRTT throttles the link for 200 ms every 10 s; the queue
        // it builds must not cost a frame, because a dropped delta costs a
        // freeze until the next keyframe.
        let t0 = Instant::now();
        let mut since = None;
        assert!(!backlog_sustained(true, &mut since, t0, BACKLOG_SUSTAIN));
        assert!(!backlog_sustained(
            true,
            &mut since,
            t0 + Duration::from_millis(200),
            BACKLOG_SUSTAIN
        ));
        // Back under: the clock resets.
        assert!(!backlog_sustained(
            false,
            &mut since,
            t0 + Duration::from_millis(250),
            BACKLOG_SUSTAIN
        ));
        assert!(since.is_none());
        // Over again and staying over: drops once the sustain has elapsed.
        let t1 = t0 + Duration::from_secs(1);
        assert!(!backlog_sustained(true, &mut since, t1, BACKLOG_SUSTAIN));
        assert!(backlog_sustained(
            true,
            &mut since,
            t1 + BACKLOG_SUSTAIN,
            BACKLOG_SUSTAIN
        ));
        assert!(backlog_sustained(
            true,
            &mut since,
            t1 + Duration::from_secs(2),
            BACKLOG_SUSTAIN
        ));
    }

    #[test]
    fn a_draining_keyframe_is_not_backlog() {
        let threshold = BALANCED.drop_threshold_bytes(30);
        let kf = 30_000; // wire bytes of a keyframe, ~80 ms at 3 Mbps
                         // Just after the keyframe the queue is keyframe + a delta: legitimately
                         // deep, and the allowance discounts the keyframe.
        let a = keyframe_allowance(Some((Duration::from_millis(30), kf)), 3000);
        assert_eq!(a, kf);
        assert!(!backlog_exceeds(kf + 12_500, threshold, a));
        // Still over the budget *beyond* the keyframe: real backlog, drop.
        assert!(backlog_exceeds(kf + threshold + 1, threshold, a));
        // Long after its drain time the keyframe is not an excuse any more.
        let late = keyframe_allowance(Some((Duration::from_millis(500), kf)), 3000);
        assert_eq!(late, 0);
        assert!(backlog_exceeds(kf + 12_500, threshold, late));
        // No keyframe yet: no allowance.
        assert_eq!(keyframe_allowance(None, 3000), 0);
    }

    #[test]
    fn a_slower_bitrate_request_gives_the_keyframe_longer_to_drain() {
        let kf = 60_000; // 320 ms at 1500 kbps, so the window is 640 ms
        assert_eq!(
            keyframe_allowance(Some((Duration::from_millis(600), kf)), 1500),
            kf
        );
        assert_eq!(
            keyframe_allowance(Some((Duration::from_millis(700), kf)), 1500),
            0
        );
    }

    #[test]
    fn keeping_a_queue_still_leaves_the_sender_room() {
        // A kept queue plus the keyframe itself must stay within capacity, or
        // the very next delta would overflow and set skip_until_key.
        let kept = KEYFRAME_FLUSH_FRAMES - 1;
        assert!(kept + 1 < MAX_QUEUED_FRAMES);
    }

    /// The regression this pairing exists to prevent. The link is clean — the
    /// pilot received every chunk — but the send rate ramps hard across the
    /// window (a pan enlarging frames, a keyframe at one boundary). Paired on
    /// one clock the deltas match exactly and loss reads 0. The old code
    /// differenced a send count shifted ~100 ms against an unshifted rx count,
    /// so a rate ramp of this shape leaked in as a percent or two of loss —
    /// over the controller's 0.2 % FEC threshold, flapping the bitrate.
    #[test]
    fn a_changing_send_rate_is_not_loss() {
        let mut sent = 0u64;
        let mut rx = 0u64;
        // 5 s of 1 Hz samples, chunk rate climbing 60 → 140 per second.
        let mut pairs = Vec::new();
        for i in 0..6u64 {
            pairs.push((sent, rx));
            let rate = 60 + i * 16;
            sent += rate;
            rx += rate; // nothing is actually lost
        }
        let (s0, r0) = pairs[0];
        let (s1, r1) = *pairs.last().unwrap();
        assert_eq!(windowed_loss_pct(W, s1 - s0, r1 - r0), Some(0.0));
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;

    #[test]
    fn the_ladder_climbs_on_repeat_and_resets_when_quiet() {
        assert_eq!(Recovery::Ltr.escalate(), Recovery::IntraRefresh);
        assert_eq!(Recovery::IntraRefresh.escalate(), Recovery::Idr);
        // Saturates: there is nothing more expensive than a keyframe.
        assert_eq!(Recovery::Idr.escalate(), Recovery::Idr);
    }

    #[test]
    fn only_an_idr_promises_a_keyframe() {
        // This is what decides whether the sender may wait for one, or must
        // arm a timer instead. Getting it wrong latches a stream silent.
        assert!(Recovery::Idr.yields_keyframe());
        assert!(!Recovery::Ltr.yields_keyframe());
        assert!(!Recovery::IntraRefresh.yields_keyframe());
    }

    #[test]
    fn the_wire_names_match_the_documented_publisher_control_vocabulary() {
        // docs/protocol/seydd.md publishes these strings; a robot-side
        // publisher matches on them.
        assert_eq!(Recovery::Ltr.as_str(), "ltr");
        assert_eq!(Recovery::IntraRefresh.as_str(), "intra_refresh");
        assert_eq!(Recovery::Idr.as_str(), "idr");
    }

    #[test]
    fn a_queue_waiting_on_a_keyframe_releases_itself_when_the_grace_expires() {
        // The no-IDR hazard: a publisher recovering by intra-refresh never
        // sends a keyframe, so a latch only a keyframe can clear would hold
        // the stream silent for the rest of the session.
        let mut q = FrameQueue {
            frames: VecDeque::new(),
            skip_until_key: true,
            resume_at: Some(Instant::now() - Duration::from_millis(1)),
        };
        assert!(q.resume_due(), "an expired grace must release the latch");

        q.resume_at = Some(Instant::now() + Duration::from_secs(5));
        assert!(!q.resume_due(), "an unexpired grace must still hold it");

        // No deadline armed means an IDR was asked for: wait for it.
        q.resume_at = None;
        assert!(!q.resume_due());
    }
}

/// Whole sessions against the real engine, carried by the relay backend so no
/// QUIC client is needed: the test plays the cloud's relay and the pilot.
#[cfg(test)]
mod admission_tests {
    use super::*;
    use crate::auth::testing::{now, Mint};
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{json, Value};
    use tokio_tungstenite::tungstenite::Message;

    type Ws = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

    fn engine(auth: Option<Arc<TokenVerifier>>, max: usize) -> (Engine, mpsc::Receiver<Event>) {
        engine_with(auth, max, true)
    }

    /// Without a video channel nothing holds messages back but this figure.
    fn unhurried(kbps: u32) -> (Engine, mpsc::Receiver<Event>) {
        let (e, rx) = engine_with(None, 4, false);
        e.inner.message_kbps.store(kbps, Ordering::Relaxed);
        (e, rx)
    }

    fn engine_with(
        auth: Option<Arc<TokenVerifier>>,
        max: usize,
        video: bool,
    ) -> (Engine, mpsc::Receiver<Event>) {
        let ch = |id, kind, name: &str| ChannelSpec {
            id,
            kind,
            name: name.into(),
            codec: "json".into(),
            fps: 30,
            layers: vec![],
            max_bitrate_kbps: 0,
            delivery: Delivery::Latest,
            max_message_bytes: 0,
            retain: false,
            max_age_ms: None,
            deadline_ms: 0,
        };
        let every = |c: ChannelSpec| ChannelSpec {
            delivery: Delivery::Every,
            ..c
        };
        Engine::new(EngineConfig {
            channels: vec![
                match video {
                    true => ch(1, ChannelKind::Video, "cam"),
                    false => ch(1, ChannelKind::Sensor, "cam"),
                },
                ChannelSpec {
                    deadline_ms: 300,
                    ..ch(2, ChannelKind::Command, "drive")
                },
                ch(3, ChannelKind::Sensor, "position"),
                every(ch(4, ChannelKind::Sensor, "log")),
                every(ch(5, ChannelKind::Command, "mode")),
                ChannelSpec {
                    retain: true,
                    ..ch(6, ChannelKind::Sensor, "map")
                },
                ChannelSpec {
                    retain: true,
                    ..every(ch(7, ChannelKind::Sensor, "config"))
                },
            ],
            profile: &seyd_qos::BALANCED,
            max_sessions: max,
            recovery_ladder: true,
            chunk_len: 1000,
            auth,
            message_share: 20,
        })
    }

    /// Connect a pilot and return its socket once `hello` is sent.
    async fn pilot(e: &Engine, tid: u64, session: &str, token: Option<&str>) -> Ws {
        let hello =
            json!({"type":"hello","proto":2,"session_id":session,"client":{},"token":token});
        connect(e, tid, hello).await
    }

    async fn connect(e: &Engine, tid: u64, hello: Value) -> Ws {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/relay", l.local_addr().unwrap());
        let e = e.clone();
        tokio::spawn(async move {
            e.serve(Session::relay(tid, &url, "s", "t", 1 << 18).await.unwrap());
        });
        let mut ws = tokio_tungstenite::accept_async(l.accept().await.unwrap().0)
            .await
            .unwrap();
        ws.next().await.unwrap().unwrap(); // relay-attach
        ws.send(Message::Text(r#"{"type":"relay-attached"}"#.into()))
            .await
            .unwrap();
        say(&mut ws, hello).await;
        ws
    }

    async fn say(ws: &mut Ws, v: Value) {
        let mut b = vec![2u8];
        b.extend(v.to_string().as_bytes());
        b.push(b'\n');
        ws.send(Message::Binary(b.into())).await.unwrap();
    }

    /// The next control line of one of `types`, and whether media came first.
    async fn hear(ws: &mut Ws, types: &[&str]) -> (Value, bool) {
        let mut media = false;
        let mut buf = Vec::new();
        let read = async {
            while let Some(Ok(m)) = ws.next().await {
                let Message::Binary(b) = m else { continue };
                if b[0] == 1 {
                    media = true;
                    continue;
                }
                buf.extend_from_slice(&b[1..]);
                while let Some(i) = buf.iter().position(|&c| c == b'\n') {
                    let line: Vec<u8> = buf.drain(..=i).collect();
                    let v: Value = serde_json::from_slice(&line).unwrap_or_default();
                    if types.iter().any(|t| v["type"] == *t) {
                        return v;
                    }
                }
            }
            panic!("socket closed while waiting for {types:?}");
        };
        let v = tokio::time::timeout(Duration::from_secs(8), read)
            .await
            .expect("no answer");
        (v, media)
    }

    /// `role` on welcome, `reason` on denial.
    async fn outcome(ws: &mut Ws) -> String {
        let (v, media) = hear(ws, &["welcome", "denied"]).await;
        assert!(!media, "media before the session was admitted");
        let k = if v["type"] == "welcome" {
            "role"
        } else {
            "reason"
        };
        v[k].as_str().unwrap().to_string()
    }

    #[tokio::test]
    async fn a_session_the_cloud_never_announced_is_refused() {
        let m = Mint::new("k");
        let (e, _rx) = engine(Some(m.verifier("r1")), 4);
        e.expect_pilot("someone-else", Role::Driver);
        let t = m.token("r1", "drive", now() + 300);
        let mut ws = pilot(&e, 1, "guess", Some(&t)).await;
        for i in 0..5 {
            e.push_video(
                1,
                VideoFrame {
                    data: Bytes::from_static(b"private"),
                    keyframe: true,
                    capture_ts_us: i,
                },
            );
        }
        assert_eq!(outcome(&mut ws).await, "unknown-session");
        assert_eq!(e.session_count(), 0);
        // Also with tokens switched off: development mode is not an open port.
        let (e, _rx) = engine(None, 4);
        let mut ws = pilot(&e, 1, "guess", None).await;
        assert_eq!(outcome(&mut ws).await, "unknown-session");
    }

    #[tokio::test]
    async fn an_announced_session_still_needs_a_token_for_this_robot() {
        let m = Mint::new("k");
        let (e, _rx) = engine(Some(m.verifier("r1")), 4);
        let other = m.token("r2", "drive", now() + 300);
        for (i, (token, want)) in [
            (None, "token-required"),
            (Some("garbage"), "token-rejected"),
            (Some(other.as_str()), "token-rejected"),
        ]
        .into_iter()
        .enumerate()
        {
            e.expect_pilot("s", Role::Driver);
            let mut ws = pilot(&e, i as u64, "s", token).await;
            assert_eq!(outcome(&mut ws).await, want);
        }
        assert_eq!(e.session_count(), 0);
    }

    #[tokio::test]
    async fn the_lesser_of_announcement_and_token_decides_the_role() {
        let m = Mint::new("k");
        let (e, _rx) = engine(Some(m.verifier("r1")), 8);
        let mut keep = Vec::new();
        for (i, (announced, scope, want)) in [
            (Role::Driver, "drive", "driver"),
            (Role::Driver, "observe", "observer"),
            (Role::Observer, "drive", "observer"),
        ]
        .into_iter()
        .enumerate()
        {
            let sid = format!("s{i}");
            e.expect_pilot(&sid, announced);
            let t = m.token("r1", scope, now() + 300);
            let mut ws = pilot(&e, i as u64, &sid, Some(&t)).await;
            assert_eq!(outcome(&mut ws).await, want);
            keep.push(ws);
        }
        assert_eq!(e.session_count(), 3);
    }

    #[tokio::test]
    async fn a_pilot_faster_than_its_announcement_is_waited_for() {
        let (e, _rx) = engine(None, 4);
        let mut ws = pilot(&e, 1, "s", None).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(e.session_count(), 0);
        e.expect_pilot("s", Role::Driver);
        assert_eq!(outcome(&mut ws).await, "driver");
    }

    #[tokio::test]
    async fn an_announcement_admits_once_and_not_after_revocation() {
        let (e, _rx) = engine(None, 4);
        e.expect_pilot("s", Role::Driver);
        let mut first = pilot(&e, 1, "s", None).await;
        assert_eq!(outcome(&mut first).await, "driver");
        let mut replay = pilot(&e, 2, "s", None).await;
        assert_eq!(outcome(&mut replay).await, "unknown-session");

        e.expect_pilot("gone", Role::Driver);
        e.revoke("gone", "pilot-abort");
        let mut late = pilot(&e, 3, "gone", None).await;
        assert_eq!(outcome(&mut late).await, "unknown-session");
    }

    #[tokio::test]
    async fn refused_pilots_do_not_take_the_drivers_place() {
        let (e, _rx) = engine(None, 1);
        let mut strangers = Vec::new();
        for i in 0..4 {
            strangers.push(pilot(&e, 10 + i, "guess", None).await);
        }
        e.expect_pilot("s", Role::Driver);
        let mut ws = pilot(&e, 1, "s", None).await;
        assert_eq!(outcome(&mut ws).await, "driver");
        e.expect_pilot("s2", Role::Observer);
        let mut full = pilot(&e, 2, "s2", None).await;
        assert_eq!(outcome(&mut full).await, "robot-busy");
    }

    #[tokio::test]
    async fn only_the_driver_changes_the_robots_profile() {
        let (e, _rx) = engine(None, 4);
        let ask = json!({"type":"set-qos","profile":"latency"});
        e.expect_pilot("o", Role::Observer);
        let mut obs = pilot(&e, 1, "o", None).await;
        assert_eq!(outcome(&mut obs).await, "observer");
        say(&mut obs, ask.clone()).await;
        let (ack, _) = hear(&mut obs, &["qos-ack"]).await;
        assert_eq!(
            (&ack["profile"], &ack["publisher"]),
            (&json!("balanced"), &json!("unavailable"))
        );
        assert_eq!(e.profile().name, "balanced");

        e.expect_pilot("d", Role::Driver);
        let mut drv = pilot(&e, 2, "d", None).await;
        assert_eq!(outcome(&mut drv).await, "driver");
        say(&mut drv, ask).await;
        let (ack, _) = hear(&mut drv, &["qos-ack"]).await;
        assert_eq!(ack["profile"], "latency");
        assert_eq!(e.profile().name, "latency");
    }

    // ── messages on streams (ADR 0013) ───────────────────────────────────

    async fn stream_pilot(e: &Engine, tid: u64, session: &str, role: Role) -> Ws {
        e.expect_pilot(session, role);
        let hello = json!({"type":"hello","proto":2,"session_id":session,"streams":1});
        let mut ws = connect(e, tid, hello).await;
        assert_eq!(outcome(&mut ws).await, role.as_str());
        ws
    }

    /// A relay frame of kind 3: a piece of a one-way stream.
    async fn piece(ws: &mut Ws, stream: u32, flags: u8, data: &[u8]) {
        let mut b = vec![3u8];
        b.extend(stream.to_be_bytes());
        b.push(flags);
        b.extend(data);
        ws.send(Message::Binary(b.into())).await.unwrap();
    }

    fn message(seq: u32, payload: &[u8]) -> Vec<u8> {
        let mut b = seq.to_be_bytes().to_vec();
        b.extend([0; 4]);
        b.extend((payload.len() as u32).to_be_bytes());
        b.extend(payload);
        b
    }

    /// The next frame of `kind`, without its kind byte.
    async fn frame(ws: &mut Ws, kind: u8) -> Bytes {
        let read = async {
            loop {
                match ws.next().await.expect("socket closed").unwrap() {
                    Message::Binary(b) if b[0] == kind => return b.slice(1..),
                    _ => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(8), read)
            .await
            .expect("no such frame")
    }

    /// The next event about messages.
    async fn event(rx: &mut mpsc::Receiver<Event>) -> Event {
        let next = async {
            loop {
                let e = rx.recv().await.unwrap();
                if matches!(
                    e,
                    Event::Command { .. }
                        | Event::MessageGap { .. }
                        | Event::SessionEnded { .. }
                        | Event::Silence { .. }
                ) {
                    return e;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(8), next)
            .await
            .expect("no event")
    }

    fn command(e: Event) -> (u8, Vec<u8>) {
        match e {
            Event::Command { channel, payload } => (channel, payload.to_vec()),
            e => panic!("{e:?}"),
        }
    }

    #[tokio::test]
    async fn every_sensor_messages_arrive_in_order_beside_datagrams() {
        let (e, _rx) = engine(None, 4);
        let mut ws = stream_pilot(&e, 1, "s", Role::Observer).await;
        let big = vec![7u8; 100_000];
        e.push_message(4, b"first").unwrap();
        e.push_message(4, &big).unwrap();
        e.push_message(3, b"here").unwrap();
        assert_eq!(
            &frame(&mut ws, 1).await[seyd_wire::v2::HEADER_LEN..],
            b"here"
        );
        // `frame` skipped the pieces ahead of the datagram, so ask again.
        let mut ws = stream_pilot(&e, 2, "s2", Role::Observer).await;
        e.push_message(4, b"first").unwrap();
        e.push_message(4, &big).unwrap();
        let mut got = Vec::new();
        let want = [vec![1, 4], message(1, b"first"), message(2, &big)].concat();
        while got.len() < want.len() {
            got.extend_from_slice(&frame(&mut ws, 3).await[5..]);
        }
        // Timestamps differ; blank them.
        got[6..10].fill(0);
        got[23..27].fill(0);
        assert!(got == want);
    }

    #[tokio::test]
    async fn an_older_pilot_gets_every_channels_as_datagrams() {
        let (e, _rx) = engine(None, 4);
        e.expect_pilot("s", Role::Observer);
        let mut ws = pilot(&e, 1, "s", None).await;
        assert_eq!(outcome(&mut ws).await, "observer");
        e.push_message(4, b"log line").unwrap();
        let f = frame(&mut ws, 1).await;
        assert_eq!(&f[seyd_wire::v2::HEADER_LEN..], b"log line");
    }

    #[tokio::test]
    async fn a_message_that_cannot_go_is_refused_and_not_counted() {
        let (e, _rx) = engine(None, 4);
        let _ws = stream_pilot(&e, 1, "s", Role::Observer).await;
        let too_large = |channel, len| Err(MessageError::TooLarge { channel, len });
        let over = crate::channels::DEFAULT_MAX_MESSAGE_BYTES as usize + 1;
        assert_eq!(e.push_message(4, &vec![0; over]), too_large(4, over));
        assert_eq!(e.push_message(3, &vec![0; over]), too_large(3, over));
        // One over a datagram has no way to an older pilot, and that is said.
        e.expect_pilot("old", Role::Observer);
        let mut old = pilot(&e, 2, "old", None).await;
        assert_eq!(outcome(&mut old).await, "observer");
        assert_eq!(e.push_message(3, &[0; 70_000]), too_large(3, 70_000));
        assert_eq!(
            e.push_message(2, b"x"),
            Err(MessageError::UnknownChannel(2))
        );
        assert_eq!(
            e.push_message(9, b"x"),
            Err(MessageError::UnknownChannel(9))
        );
        // Counting it would read as packet loss at the pilot.
        assert_eq!(e.inner.counters.chunks_sent.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn commands_on_a_stream_arrive_once_in_order_and_a_gap_is_told() {
        let (e, mut rx) = engine(None, 4);
        let mut ws = stream_pilot(&e, 1, "s", Role::Driver).await;
        piece(&mut ws, 1, 0, &[1, 5]).await;
        let two = [message(1, b"park"), message(2, b"photo")].concat();
        piece(&mut ws, 1, 0, &two[..20]).await;
        piece(&mut ws, 1, 0, &two[20..]).await;
        assert_eq!(command(event(&mut rx).await), (5, b"park".to_vec()));
        assert_eq!(command(event(&mut rx).await), (5, b"photo".to_vec()));
        // The pilot gives up on a stream half way and goes on with 5.
        piece(&mut ws, 1, 0, &message(3, b"never whole")[..15]).await;
        piece(&mut ws, 1, 2, &[]).await;
        piece(&mut ws, 2, 0, &[1, 5]).await;
        piece(&mut ws, 2, 0, &message(2, b"photo")).await; // a repeat
        piece(&mut ws, 2, 0, &message(5, b"dock")).await;
        match event(&mut rx).await {
            Event::MessageGap {
                channel: 5,
                missed: 2,
                reason: GapReason::Skipped,
                ..
            } => {}
            e => panic!("{e:?}"),
        }
        assert_eq!(command(event(&mut rx).await), (5, b"dock".to_vec()));
    }

    #[tokio::test]
    async fn a_silent_command_channel_is_told_once_and_so_is_its_return() {
        let (e, mut rx) = engine(None, 4);
        let silence = |e: Event| match e {
            Event::Silence { channel: 2, silent } => silent,
            e => panic!("{e:?}"),
        };
        let mut a = stream_pilot(&e, 1, "a", Role::Driver).await;
        // Nobody has driven yet, which is not a silence.
        let none = tokio::time::timeout(Duration::from_millis(500), event(&mut rx));
        assert!(none.await.is_err());
        piece(&mut a, 1, 0, &[1, 2]).await;
        for seq in 1..=4 {
            piece(&mut a, 1, 0, &message(seq, b"go")).await;
            assert_eq!(command(event(&mut rx).await).0, 2);
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        let last = Instant::now();
        assert!(silence(event(&mut rx).await));
        assert!(last.elapsed() < Duration::from_millis(1000));
        // Once, however long it lasts; then its return, before the command.
        let none = tokio::time::timeout(Duration::from_millis(700), event(&mut rx));
        assert!(none.await.is_err());
        piece(&mut a, 1, 0, &message(5, b"go")).await;
        assert!(!silence(event(&mut rx).await));
        assert_eq!(command(event(&mut rx).await), (2, b"go".to_vec()));
        // The driver leaves and another is there in time: only the end is told.
        drop(a.close(None).await);
        assert!(matches!(event(&mut rx).await, Event::SessionEnded { .. }));
        let mut b = stream_pilot(&e, 2, "b", Role::Driver).await;
        let open = [vec![1, 2], message(1, b"mine")].concat();
        piece(&mut b, 1, 0, &open).await;
        assert_eq!(command(event(&mut rx).await), (2, b"mine".to_vec()));
        // Nobody follows this one, and the robot is told though no session is left.
        drop(b.close(None).await);
        assert!(matches!(event(&mut rx).await, Event::SessionEnded { .. }));
        assert!(silence(event(&mut rx).await));
    }

    #[tokio::test]
    async fn an_observers_command_stream_is_never_read() {
        let (e, mut rx) = engine(None, 4);
        let mut obs = stream_pilot(&e, 1, "o", Role::Observer).await;
        let open = [vec![1, 5], message(1, b"observer")].concat();
        piece(&mut obs, 1, 0, &open).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut drv = stream_pilot(&e, 2, "d", Role::Driver).await;
        // Nor a stream for a channel that takes none.
        piece(
            &mut drv,
            1,
            0,
            &[vec![1, 4], message(1, b"not a command")].concat(),
        )
        .await;
        piece(
            &mut drv,
            2,
            0,
            &[vec![1, 5], message(1, b"driver")].concat(),
        )
        .await;
        assert_eq!(command(event(&mut rx).await), (5, b"driver".to_vec()));
    }

    #[tokio::test]
    async fn a_pilot_that_stops_reading_loses_its_queue_and_nobody_elses() {
        let (e, mut rx) = unhurried(10_000_000);
        let _stuck = stream_pilot(&e, 1, "stuck", Role::Observer).await;
        let mut fine = stream_pilot(&e, 2, "fine", Role::Observer).await;
        let reader = tokio::spawn(async move {
            let mut n = 0;
            while n < 40 * 1024 * 1024 {
                n += frame(&mut fine, 3).await.len() - 5;
            }
        });
        for _ in 0..40 {
            e.push_message(4, &vec![0u8; 1024 * 1024]).unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        reader.await.unwrap();
        match event(&mut rx).await {
            Event::MessageGap {
                signal_id,
                channel: 4,
                reason: GapReason::Overflow,
                missed,
            } => assert!(signal_id == "stuck" && missed > 0),
            e => panic!("{e:?}"),
        }
        // What is still waiting when it goes is reported, before the end is.
        e.revoke("stuck", "test");
        let mut last = event(&mut rx).await;
        loop {
            let next = event(&mut rx).await;
            match next {
                Event::SessionEnded { signal_id, .. } if signal_id == "stuck" => break,
                Event::MessageGap { .. } => last = next,
                _ => {} // the other pilot has read all it wanted and left
            }
        }
        match last {
            Event::MessageGap { reason, missed, .. } => {
                assert!(reason == GapReason::SessionEnded && missed > 0)
            }
            e => panic!("{e:?}"),
        }
    }

    #[tokio::test]
    async fn the_host_ends_a_session_and_the_pilot_learns_why() {
        let (e, mut rx) = engine(None, 4);
        let mut drv = stream_pilot(&e, 1, "drv", Role::Driver).await;
        let mut obs = stream_pilot(&e, 2, "obs", Role::Observer).await;
        piece(
            &mut drv,
            1,
            0,
            &[vec![1, 5], message(1, b"before")].concat(),
        )
        .await;
        assert_eq!(command(event(&mut rx).await), (5, b"before".to_vec()));

        assert!(e.end_session("drv", "time-limit"));
        assert!(!e.end_session("drv", "again"), "the first reason stands");
        assert!(!e.end_session("nobody", "time-limit"));
        let told = async {
            loop {
                let line = frame(&mut drv, 2).await;
                let v: Value = serde_json::from_slice(line.trim_ascii()).unwrap();
                if v["type"] == "ended" {
                    return v["reason"].as_str().unwrap().to_string();
                }
            }
        };
        assert_eq!(told.await, "time-limit");
        // This pilot neither hangs up nor stops driving: it is not obeyed.
        piece(&mut drv, 1, 0, &message(2, b"after")).await;
        match event(&mut rx).await {
            Event::SessionEnded { signal_id, reason } => {
                assert_eq!((&*signal_id, &*reason), ("drv", "time-limit"))
            }
            e => panic!("{e:?}"),
        }
        assert_eq!(e.signal_session_ids(), ["obs"]);
        // It may come back, as a driver.
        let _again = stream_pilot(&e, 3, "drv2", Role::Driver).await;
        drop(obs.close(None).await);
    }

    #[tokio::test]
    async fn messages_the_writer_failed_on_are_still_counted() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/relay", l.local_addr().unwrap());
        let (_ws, session) = tokio::join!(
            async {
                let mut ws = tokio_tungstenite::accept_async(l.accept().await.unwrap().0)
                    .await
                    .unwrap();
                ws.next().await.unwrap().unwrap();
                let ok = Message::Text(r#"{"type":"relay-attached"}"#.into());
                ws.send(ok).await.unwrap();
                ws
            },
            Session::relay(1, &url, "s", "t", 1 << 18)
        );
        let session = session.unwrap();
        session.close(0, "gone");
        session.closed().await;
        let o = Outbox::new(4, 1000);
        let budget = Budget::new(Arc::new(AtomicU32::new(1000)));
        o.push(0, b"one");
        o.push(0, b"two");
        let run = tokio::time::timeout(Duration::from_secs(5), o.run(&session, &budget));
        run.await.expect("the writer stops with the session");
        o.push(0, b"three");
        assert_eq!(o.undelivered(), 3);
    }

    /// Every `latest` message on a stream that ends well, as (seq, payload).
    async fn next_large(ws: &mut Ws) -> (u32, Vec<u8>) {
        let mut open: HashMap<Vec<u8>, Vec<u8>> = HashMap::new();
        loop {
            let f = frame(ws, 3).await;
            let data = open.entry(f[..4].to_vec()).or_default();
            data.extend_from_slice(&f[5..]);
            if f[4] & 1 != 0 {
                assert_eq!(data[..2], [1, 3]);
                let len = u32::from_be_bytes(data[10..14].try_into().unwrap()) as usize;
                assert_eq!(data.len(), 14 + len, "not whole");
                let seq = u32::from_be_bytes(data[2..6].try_into().unwrap());
                return (seq, data[14..].to_vec());
            }
        }
    }

    #[tokio::test]
    async fn too_much_on_a_latest_channel_arrives_whole_newest_last_and_never_piles_up() {
        // 8 Mbps offered to a share of 1.6 Mbps, a message of 0.1 s each.
        let (e, _rx) = unhurried(1_600);
        let mut ws = stream_pilot(&e, 1, "s", Role::Observer).await;
        let reader = tokio::spawn(async move {
            let mut got = Vec::new();
            while got.last() != Some(&59) {
                let (seq, data) = next_large(&mut ws).await;
                assert!(data.len() == 20_000 && data.iter().all(|&b| b == seq as u8));
                got.push(seq);
            }
            got
        });
        for i in 0..60u8 {
            e.push_message(3, &[i; 20_000]).unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let pushed = Instant::now();
        let got = reader.await.unwrap();
        assert!(
            pushed.elapsed() < Duration::from_secs(1),
            "a queue built up"
        );
        assert!(got.windows(2).all(|w| w[0] < w[1]), "{got:?}");
        // The point of letting one finish: progress under overload.
        assert!((6..=25).contains(&got.len()), "{got:?}");
    }

    #[tokio::test]
    async fn a_newer_datagram_overtakes_a_large_message() {
        let (e, _rx) = unhurried(800);
        let mut ws = stream_pilot(&e, 1, "s", Role::Observer).await;
        e.push_message(3, &[1; 200_000]).unwrap(); // two seconds' worth
        tokio::time::sleep(Duration::from_millis(100)).await;
        e.push_message(3, b"newer").unwrap();
        let reset = async {
            loop {
                let f = frame(&mut ws, 3).await;
                assert_eq!(f[4] & 1, 0, "the stale one was delivered");
                if f[4] & 2 != 0 {
                    return;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(1), reset)
            .await
            .expect("still sending it");
        e.push_message(3, &[2; 5_000]).unwrap();
        assert_eq!(next_large(&mut ws).await, (2, vec![2; 5_000]));
    }

    #[tokio::test]
    async fn an_overtaken_command_is_dropped() {
        let (e, mut rx) = engine(None, 4);
        let mut ws = stream_pilot(&e, 1, "s", Role::Driver).await;
        let dg = |seq, text: &[u8]| {
            let mut b = vec![1u8];
            b.extend_from_slice(&packer::pack_message(2, seq, 0, text));
            Message::Binary(b.into())
        };
        // A large one on a stream, overtaken half way.
        let large = [vec![1, 2], message(7, &[9; 3000])].concat();
        piece(&mut ws, 1, 0, &large[..1000]).await;
        ws.send(dg(8, b"newer")).await.unwrap();
        assert_eq!(command(event(&mut rx).await), (2, b"newer".to_vec()));
        piece(&mut ws, 1, 1, &large[1000..]).await;
        ws.send(dg(6, b"reordered")).await.unwrap();
        let large = [vec![1, 2], message(9, &[3; 3000])].concat();
        piece(&mut ws, 2, 1, &large).await;
        assert_eq!(command(event(&mut rx).await), (2, vec![3; 3000]));
    }

    #[tokio::test]
    async fn messages_get_their_share_beside_video_and_all_of_it_without() {
        let (e, _rx) = engine(None, 4);
        assert_eq!(e.inner.message_kbps.load(Ordering::Relaxed), 600);
        e.set_profile(&seyd_qos::LATENCY, "test");
        assert_eq!(e.inner.message_kbps.load(Ordering::Relaxed), 300);
        e.inner.share_with_messages(375);
        assert_eq!(e.inner.message_kbps.load(Ordering::Relaxed), 100);
        let (e, _rx) = engine_with(None, 4, false);
        assert_eq!(e.inner.message_kbps.load(Ordering::Relaxed), 3000);
    }

    /// As `stream_pilot`, with the stream frames that came before `welcome`,
    /// which may overtake it and which a pilot keeps for after.
    async fn join(e: &Engine, tid: u64, session: &str, role: Role) -> (Ws, VecDeque<Bytes>) {
        e.expect_pilot(session, role);
        let hello = json!({"type":"hello","proto":2,"session_id":session,"streams":1});
        let mut ws = connect(e, tid, hello).await;
        let mut early = VecDeque::new();
        let read = async {
            loop {
                let Some(Ok(Message::Binary(b))) = ws.next().await else {
                    continue;
                };
                match b[0] {
                    3 => early.push_back(b.slice(1..)),
                    2 if b.starts_with(b"\x02{\"type\":\"welcome\"") => return,
                    _ => {}
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(8), read)
            .await
            .expect("no welcome");
        (ws, early)
    }

    /// What arrives on streams until `bytes` have: (channel, seq, payload),
    /// for one message per stream.
    async fn on_streams(
        (ws, early): &mut (Ws, VecDeque<Bytes>),
        bytes: usize,
    ) -> Vec<(u8, u32, Vec<u8>)> {
        let mut streams: HashMap<Vec<u8>, Vec<u8>> = HashMap::new();
        while streams.values().map(Vec::len).sum::<usize>() < bytes {
            let f = match early.pop_front() {
                Some(f) => f,
                None => frame(ws, 3).await,
            };
            let s = streams.entry(f[..4].to_vec()).or_default();
            s.extend_from_slice(&f[5..]);
        }
        let mut got: Vec<_> = streams
            .into_values()
            .filter(|b| !b.is_empty()) // the end of an earlier one
            .map(|b| {
                let seq = u32::from_be_bytes(b[2..6].try_into().unwrap());
                (b[1], seq, b[14..].to_vec())
            })
            .collect();
        got.sort();
        got
    }

    #[tokio::test]
    async fn a_late_pilot_gets_the_last_message_of_a_retained_channel() {
        let (e, mut rx) = unhurried(100_000);
        // Published before anyone is there, the old map replaced by a new one.
        e.push_message(6, b"old map").unwrap();
        e.push_message(6, &[8; 50_000]).unwrap();
        e.push_message(7, b"config").unwrap();
        e.push_message(3, b"not retained").unwrap();
        let bytes = 14 + 50_000 + 14 + 6;
        let want = vec![(6, 1, vec![8; 50_000]), (7, 1, b"config".to_vec())];
        let mut a = join(&e, 1, "a", Role::Driver).await;
        assert_eq!(on_streams(&mut a, bytes).await, want);
        // Commands are not kept, for the next session or any other.
        let photo = [vec![1, 5], message(1, b"photo")].concat();
        piece(&mut a.0, 1, 0, &photo).await;
        assert_eq!(command(event(&mut rx).await), (5, b"photo".to_vec()));
        drop(a);
        assert!(matches!(event(&mut rx).await, Event::SessionEnded { .. }));
        let mut b = join(&e, 2, "b", Role::Driver).await;
        assert_eq!(on_streams(&mut b, bytes).await, want);
        while let Ok(e) = rx.try_recv() {
            assert!(!matches!(e, Event::Command { .. }), "replayed: {e:?}");
        }
        // One already there gets the next one on a stream too, small as it is.
        e.push_message(6, b"new").unwrap();
        assert_eq!(on_streams(&mut b, 17).await, [(6, 2, b"new".to_vec())]);
    }

    #[tokio::test]
    async fn a_pilot_joining_while_messages_flow_misses_none_and_gets_none_twice() {
        let (e, _rx) = unhurried(100_000);
        let pusher = e.clone();
        let push = tokio::spawn(async move {
            for i in 1..=400u32 {
                pusher.push_message(7, &i.to_be_bytes()).unwrap();
                tokio::time::sleep(Duration::from_micros(500)).await;
            }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        let (mut ws, mut early) = join(&e, 1, "s", Role::Observer).await;
        push.await.unwrap();
        let mut data: Vec<u8> = Vec::new();
        let mut got: Vec<u32> = Vec::new();
        while got.last() != Some(&400) {
            // Channel 6 has nothing to send, so this is the one stream.
            let f = match early.pop_front() {
                Some(f) => f,
                None => frame(&mut ws, 3).await,
            };
            data.extend_from_slice(&f[5..]);
            got = data
                .get(2..)
                .unwrap_or_default()
                .chunks_exact(16)
                .map(|m| u32::from_be_bytes(m[12..].try_into().unwrap()))
                .collect();
        }
        assert!(got[0] > 1, "the pilot was not late");
        assert!(got.windows(2).all(|w| w[1] == w[0] + 1), "{got:?}");
    }

    #[tokio::test]
    async fn a_command_too_old_on_arrival_is_dropped_and_both_ends_are_told() {
        let (e, mut rx) = engine(None, 4);
        let mut ws = stream_pilot(&e, 1, "s", Role::Driver).await;
        let now = 5_000_000u64; // the pilot's clock
        say(&mut ws, json!({"type":"ping","t1":now})).await;
        hear(&mut ws, &["pong"]).await;
        let at = |seq, us: u64, text: &[u8]| {
            let mut m = message(seq, text);
            m[4..8].copy_from_slice(&(us as u32).to_be_bytes());
            m
        };
        piece(&mut ws, 1, 0, &[1, 5]).await;
        piece(&mut ws, 1, 0, &at(1, now - 2_500_000, b"late")).await;
        piece(&mut ws, 1, 0, &at(2, now - 1_000_000, b"in time")).await;
        match event(&mut rx).await {
            Event::MessageGap {
                channel: 5,
                missed: 1,
                reason: GapReason::TooOld,
                ..
            } => {}
            e => panic!("{e:?}"),
        }
        assert_eq!(command(event(&mut rx).await), (5, b"in time".to_vec()));
        let (told, _) = hear(&mut ws, &["message-gap"]).await;
        let want = json!({"type":"message-gap","ch":5,"missed":1,"reason":"too-old"});
        assert_eq!(told, want);
        // `latest` has no limit unless it sets one.
        let mut dg = vec![1u8];
        dg.extend_from_slice(&packer::pack_message(2, 1, (now - 4_000_000) as u32, b"go"));
        ws.send(Message::Binary(dg.into())).await.unwrap();
        assert_eq!(command(event(&mut rx).await), (2, b"go".to_vec()));
    }
}
