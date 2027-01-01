// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
import type { RtcStats } from './transport.js';

export type ChannelKind = 'video' | 'sensor' | 'command';

export interface ChannelInfo {
  id: number;
  kind: ChannelKind;
  name: string;
  codec: string;      // video: 'avc1.42001f'; sensors/commands: 'json' | 'octet-stream'
  fps?: number;
  /**
   * How the channel delivers its messages (ADR 0013). `latest`: the newest
   * counts, a lost or overtaken one is not sent again. `every`: each one arrives, once and
   * in order, while the session lives. Absent from a robot older than ADR 0013,
   * which only knows `latest`.
   */
  delivery?: Delivery;
  /** The largest message the channel carries, in bytes; absent means 1 MiB. */
  max_message_bytes?: number;
  /**
   * The robot keeps the last message of this sensor channel and sends it to each
   * pilot who joins, so the first `sensor` event may be about something that
   * was published long ago. `sendTs` wraps after 71 minutes and cannot say how
   * long; put the time in the message if it matters.
   */
  retain?: boolean;
  /**
   * The longest the channel may go without a message, in ms (ADR 0018); absent
   * means no limit. On a sensor channel the session reports it with `silence`.
   * On a command channel the robot stops when it passes, so send several times
   * as often for as long as the operator is in control.
   */
  deadline_ms?: number;
}

/** How a sensor or command channel delivers; set by the robot. See `ChannelInfo.delivery`. */
export type Delivery = 'latest' | 'every';

export interface QosInfo {
  profile: string;
  deadline_delta_ms: number;
  deadline_key_ms: number;
  /** Presentation pacing budget (ADR 0005); absent from pre-0005 agents. */
  presentation_delay_ms?: number;
  on_loss: 'continue' | 'freeze-until-idr';
}

export interface Candidate {
  url: string;
  label: string;
  priority: number;
  needs_probe: boolean;
  family?: 4 | 6;
}

export type P2pHint = 'likely' | 'lan-only' | 'none';

export interface NatReport {
  ipv4?: { local?: string[]; public?: string; nat?: string; cgnat?: boolean; gateway_external?: string };
  ipv6?: { present?: boolean; global?: string[]; inbound_ok?: boolean | null };
  portmap?: { protocol?: string; external?: string; error?: string; lease_s?: number };
  candidates?: { label: string; ok: boolean | null }[];
  prober?: { reachable?: string[]; unreachable?: string[]; ts?: string };
  hint?: P2pHint;
  [k: string]: unknown;
}

/** How the cloud relay is reached for one session (ADR 0010); null when not offered. */
export interface RelayOffer { url: string; token: string }

export interface Offer {
  session_id: string;
  robot_id: string;
  role: 'driver' | 'observer';
  candidates: Candidate[];
  cert_fingerprints: string[];
  p2p_hint: P2pHint;
  direction: string;
  nat_report: NatReport | null;
  channels: ChannelInfo[];
  relay?: RelayOffer | null;
  /** The robot answers WebRTC offers (ADR 0014). */
  webrtc?: boolean;
  /** Proof that this session was ours, to take its place after a lost connection. Tell nobody. */
  resume?: string;
  /** The robot asks pilots to try WebRTC before QUIC (ADR 0014). */
  prefer_webrtc?: boolean;
}

/**
 * 'p2p': a direct session to the robot — the product. `pathLabel` is `webrtc`
 * when it runs over WebRTC (ADR 0014) and the candidate's label over QUIC.
 * 'relay': the same bytes carried through the Seyd cloud because no direct
 * path connected (ADR 0010). Higher latency, metered, always shown as such.
 */
export type TransportKind = 'p2p' | 'relay';

export type FailureReason =
  | 'no-candidates' | 'all-candidates-timeout' | 'cert-mismatch' | 'token-rejected'
  | 'pilot-udp-blocked' | 'robot-offline' | 'handshake-timeout' | 'relay-unavailable';

export interface P2pFailure {
  reason: FailureReason;
  natReport: NatReport | null;
  candidates: Candidate[];
  detail?: string;
}

export type SessionState =
  | 'idle' | 'signaling' | 'waiting-robot' | 'connecting' | 'connected' | 'p2p-failed' | 'closed';

export interface LinkQuality {
  state: 'good' | 'degraded' | 'poor' | 'lost';
  rttMs: number | null;
  offsetUs: number | null;
  lossPct: number | null;
  degradedPicture: boolean;
}

export interface AgentStats {
  frames_in?: number; frames_sent?: number; frames_dropped_backlog?: number; frames_skipped_stale?: number;
  keyframes_requested?: number; chunks_sent?: number; parity_sent?: number; bytes_sent?: number;
  rtt_ms?: number; min_rtt_ms?: number; cwnd?: number; delivery_kbps?: number;
  [k: string]: unknown;
  abr_bitrate_kbps?: number; abr_ceiling_kbps?: number; abr_fec_delta?: number; abr_fec_key?: number; abr_reason?: string;
  /** What the link is estimated to carry, on WebRTC; 0 elsewhere. */
  estimate_kbps?: number;
  /** What messages on streams used over the last second, in kbps, for the busiest session (ADR 0013). */
  message_kbps?: number;
  abr_loss_pct?: number; abr_loss_pilot_pct?: number;
}

export interface PilotStats {
  /** Present only with the `trace` option: pipeline trace lines since the last snapshot. */
  trace?: string[];
  chunksRx: number; bytesRx: number; parityRx: number; chunksDup: number; chunksBadHeader: number;
  chunksDropped: number; chunksMissing: number; chunksTooOld: number;
  framesSeen: number; framesClean: number; framesRecovered: number; framesIncomplete: number;
  /** Chunks that arrived for a frame already decoded/closed (typically parity after data completed). */
  chunksLate: number;
  /** Frames closed by the (adaptive) silence timer rather than superseded. */
  framesTimedOut: number;
  keyframesTimedOut: number;
  framesTimedOutLate: number;
  /** Current adaptive delta-frame close-out deadline (ms). */
  deadlineDeltaMs: number;
  keyframesClean: number; keyframesLost: number; framesDecoded: number; decodeErrors: number; keyframesRequested: number;
  degraded: boolean;
  kbps: number; kbpsPayload: number; fps: number;
  spreadP50Ms: number; spreadP95Ms: number;
  g2gP50Ms: number | null; g2gP95Ms: number | null;
  rttMs: number | null; offsetUs: number | null;
  decodeQueue: number;
  /** Frames actually painted (see presenter.ts). */
  framesShown: number;
  /** Decoded frames superseded before they were painted, after a stall. */
  framesSkippedLate: number;
  /** Frames decoded and waiting for their presentation slot. */
  renderQueue: number;
  /** Times the capture→local mapping was re-established (robot restart, drift). */
  renderReanchors: number;
  /** Smoothed |actual − scheduled| paint error (ms): the judder left after pacing. */
  renderJitterMs: number;
  /** Presentation delay in force (ms); 0 means decode-on-arrival. */
  presentationDelayMs: number;
  /** Loss the pilot can see itself (missing chunks of frames it knew about) — biased low. */
  lossEstPct: number;
  /** Loss vs the agent's own send count, over the last ~5 s of agent-stats samples. */
  lossTruePct: number | null;
  pathLabel: string | null;
  /**
   * Set in a WebRTC session: the browser's own counters. `chunksRx`,
   * `chunksMissing`, the frame counts and the loss are then taken from it (a
   * chunk is an RTP packet), `presentationDelayMs` is the time a frame waits in
   * the browser's buffer, and `g2gP50Ms` stays null.
   */
  webrtc?: RtcStats | null;
  /** Which transport carries this session, once connected. */
  transport: TransportKind | null;
  // Short aliases (same values) for HUDs and tests.
  path: string | null; lossTrue: number | null; g2gP50: number | null; g2gP95: number | null; rtt: number | null;
  qos: QosInfo | null;
  qosPublisher: string | null;
  agent: AgentStats | null;
  injecting: { rate: number; burst: number } | null;
}

export interface VideoFrameEvent {
  channel: ChannelInfo;
  frame: VideoFrame;
}

/** Messages are missing and will not come (ADR 0013). */
export interface MessageGapEvent {
  channel: ChannelInfo;
  /** How many. */
  missed: number;
  /**
   * `skipped`: the robot discarded sensor messages this pilot was too slow to
   * take. `not-sent`: commands given to `send` had not left the browser when
   * the session, or the stream they were on, ended. They are not sent later.
   * `too-old`: the robot dropped a command that took longer to arrive than the
   * channel allows, two seconds unless it says otherwise. It was not acted on.
   */
  reason: 'skipped' | 'not-sent' | 'too-old';
}

export interface SensorEvent {
  channel: ChannelInfo;
  /** Counts up per channel: 16 bits on a `latest` channel, 32 bits and from 1 in each session on an `every` one. */
  seq: number;
  data: unknown;          // parsed JSON for codec 'json'
  raw: Uint8Array;
  sendTs: number;
}

export interface SessionEvents {
  state: { state: SessionState; detail?: string };
  welcome: { sessionId: string; role: 'driver' | 'observer'; channels: ChannelInfo[]; qos: QosInfo; pathLabel: string; transport: TransportKind };
  /**
   * The direct race failed and the session is falling back to the cloud
   * relay (ADR 0010). Carries the diagnosis so the UI can say *why* the
   * session is relayed; `p2p-failed` is not emitted for this attempt.
   */
  relay: { failure: P2pFailure };
  frame: VideoFrameEvent;
  sensor: SensorEvent;
  /** Messages are missing: sensor messages the robot gave up on, or your own commands. */
  'message-gap': MessageGapEvent;
  /**
   * A sensor channel with a deadline (ADR 0018) has gone without a message for
   * that long (`silent: true`), or is back (`silent: false`, just before the
   * message). Each comes once. Mark what you show as old in between. Not
   * reported while there is no connection: `state` says that.
   */
  silence: { channel: ChannelInfo; silent: boolean };
  link: LinkQuality;
  stats: PilotStats;
  error: { message: string; fatal: boolean };
  'p2p-failed': P2pFailure;
  /**
   * The robot ended the session (ADR 0015), for example because a visit has a
   * time limit. `reason` is the robot program's own word, such as `time-limit`.
   * The session is `closed` and does not reconnect: create a new one, with a
   * fresh token, when the person asks for it.
   */
  ended: { reason: string };
  'video-size': { width: number; height: number };
}
