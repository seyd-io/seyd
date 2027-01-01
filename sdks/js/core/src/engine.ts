// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
// The transport-side pipeline: candidate race → datagrams → reassembly → FEC →
// decode → render, plus the control stream. Runs unchanged inside a Web
// Worker (worker.ts) or on the main thread (host.ts InlineHost); the only
// difference is where `sink` delivers events.
//
// When the race fails and the offer carries a relay, the same pipeline runs
// over the cloud relay instead (ADR 0010). That is the only fallback there is,
// it is taken last, and everything above learns about it (`relaying`,
// `transport: 'relay'` in stats and welcome) rather than being shielded from it.
import { Clock, nowUs } from './clock.js';
import { ControlMessage, ControlStream } from './control.js';
import { Decoder } from './decoder.js';
import { MjpegDecoder } from './mjpeg.js';
import { Presenter } from './presenter.js';
import { AssembledFrame, Reassembler } from './reassembler.js';
import { RaceError, p2pDeadlineMs, raceCandidates } from './race.js';
import { StatsTracker } from './stats.js';
import { RelayTransport, RtcStats, Transport, WebRtcTransport, WebTransportTransport } from './transport.js';
import { ChannelInfo, LinkQuality, Offer, P2pFailure, PilotStats, QosInfo } from './types.js';
import { encodeStreamMessage, MAX_IN_DATAGRAM, messageLimit, newer, Outbox, readMessages, Slot } from './messages.js';
import { encodeMessage, HEADER_LEN, parseChunk } from './wire.js';

export type EngineEvent =
  | { t: 'state'; state: 'connecting' | 'connected' | 'p2p-failed' | 'closed'; detail?: string }
  | { t: 'welcome'; sessionId: string; role: 'driver' | 'observer'; channels: ChannelInfo[]; qos: QosInfo; pathLabel: string; transport: 'p2p' | 'relay' }
  | { t: 'relaying'; failure: P2pFailure }
  /** Open a WebRTC session on the page's thread and answer with `rtc()`. */
  | { t: 'want-rtc'; sessionId: string; timeoutMs?: number }
  | { t: 'sensor'; channelId: number; seq: number; raw: Uint8Array; sendTs: number }
  | { t: 'message-gap'; channelId: number; missed: number; reason: 'skipped' | 'not-sent' | 'too-old' }
  /** Bytes of an `every` channel's queue that were sent or given up. */
  | { t: 'message-settled'; channelId: number; bytes: number }
  /** The largest message that fits in a datagram now. */
  | { t: 'datagram-limit'; bytes: number }
  | { t: 'frame'; channelId: number; frame: VideoFrame }
  | { t: 'video-size'; width: number; height: number }
  | { t: 'stats'; stats: PilotStats }
  | { t: 'link'; link: LinkQuality }
  | { t: 'p2p-failed'; failure: P2pFailure }
  | { t: 'error'; message: string; fatal: boolean }
  | { t: 'ended'; reason: string }
  | { t: 'control'; msg: ControlMessage };

/** 2.5 s. */
const QUIET_TICKS = 5;

export interface EngineOptions {
  canvas?: OffscreenCanvas | HTMLCanvasElement | null;
  emitFrames?: boolean;
  loss?: { rate: number; burst: number } | null;
  qosProfile?: string | null;
  trace?: boolean;
  /** Debug: only race candidates with these labels. */
  paths?: string[] | null;
  clientName?: string;
  token?: string;
  /**
   * Fall back to the cloud relay when the direct race fails and the offer
   * carries one (ADR 0010). Default true; false keeps the pre-0010 behaviour
   * of failing with a diagnosis.
   */
  relay?: boolean;
  /** Which direct transport to use: see `SeydSessionOptions.transport`. */
  transport?: 'auto' | 'quic' | 'webrtc';
  /**
   * Hold each frame until its capture timestamp is due, up to this many ms
   * behind the capture timeline (see presenter.ts). Overrides the QoS
   * profile's `presentation_delay_ms`; 0 restores decode-on-arrival.
   */
  presentationDelayMs?: number;
}

/** How long WebRTC gets to connect when QUIC can still be tried. It takes about a second where it works. */
const RTC_FIRST_MS = 6000;

const MAX_TRANSFER_HISTORY = 0;

/** Motion JPEG, however the agent spelled it. */
function isMjpeg(codec: string | undefined | null): boolean {
  const c = (codec ?? '').toLowerCase();
  return c === 'mjpeg' || c === 'jpeg' || c === 'image/jpeg';
}

/**
 * Used until the agent's QoS profile says otherwise (and by agents older than
 * ADR 0005). Matches the `balanced` profile.
 */
export const DEFAULT_PRESENTATION_DELAY_MS = 100;

export class Engine {
  private transport: Transport | null = null;
  private control: ControlStream | null = null;
  private reassemblers = new Map<number, Reassembler>();
  private decoder: Decoder | MjpegDecoder | null = null;
  private videoChannel: ChannelInfo | null = null;
  private channels: ChannelInfo[] = [];
  private qos: QosInfo | null = null;
  private qosPublisher: string | null = null;
  private clock = new Clock();
  private stats = new StatsTracker();
  private degraded = false;
  private pathLabel: string | null = null;
  private sessionId: string | null = null;
  private ctx: OffscreenCanvasRenderingContext2D | CanvasRenderingContext2D | null = null;
  private timers: ReturnType<typeof setInterval>[] = [];
  private seqs = new Map<number, number>();
  /** Commands on `every` channels, large ones on `latest` channels, and the last sensor message seen on each. All belong to one session. */
  private outboxes = new Map<number, Outbox>();
  private slots = new Map<number, Slot>();
  private lastSeq = new Map<number, number>();
  private datagramLimit = 0;
  private welcomed: () => void = () => {};
  private closed = false;
  private offer: Offer | null = null;
  // Synthetic loss injection: xorshift so runs are reproducible.
  private rngState = 0x9e3779b9;
  private burstLeft = 0;
  private traceBuf: string[] = [];
  private lastFrameIdIn: number | null = null;
  private lastOutTs = -1;
  private outIndex = 0;
  private presenter: Presenter;
  private rtcStats: RtcStats | null = null;
  private rtcLoss: RtcStats[] = [];
  private picturesShown = 0;
  private t0 = performance.now();
  private tr(line: string): void {
    if (!this.o.trace) return;
    if (this.traceBuf.length < 20000) this.traceBuf.push(`${(performance.now() - this.t0).toFixed(1)} ${line}`);
  }

  constructor(private sink: (ev: EngineEvent, transfer?: Transferable[]) => void, private o: EngineOptions) {
    if (o.canvas) this.ctx = (o.canvas as OffscreenCanvas).getContext('2d') as OffscreenCanvasRenderingContext2D;
    this.presenter = new Presenter({
      delayMs: o.presentationDelayMs ?? DEFAULT_PRESENTATION_DELAY_MS,
      draw: (f) => this.paint(f),
    });
  }

  // ── connection ──────────────────────────────────────────────────────────

  private raceGen = 0;
  /** Half-second ticks since anything came from the robot, which speaks every second even without video. */
  private quiet = 0;

  async connect(offerIn: Offer, token?: string): Promise<void> {
    let offer = offerIn;
    if (this.closed) return;
    if (token) this.o.token = token;
    // A second connect supersedes whatever is live or racing: tear it down so
    // two sessions can never decode into one canvas.
    if (this.transport) this.teardownTransport();
    const gen = ++this.raceGen;
    this.offer = offer;
    this.sessionId = offer.session_id;
    this.channels = offer.channels ?? [];
    if (this.o.paths?.length) offer = { ...offer, candidates: (offer.candidates ?? []).filter((c) => this.o.paths!.includes(c.label)) };
    this.sink({ t: 'state', state: 'connecting', detail: `trying ${offer.candidates?.length ?? 0} path(s)` });
    // The robot says which to try first; most ask for WebRTC. Chosen paths and made-up loss exist on QUIC only.
    const rtcOnly = this.o.transport === 'webrtc';
    const rtcFirst = offer.prefer_webrtc && this.o.transport !== 'quic' && !this.o.loss && !this.o.paths?.length;
    let rtcError: string | null = offer.webrtc ? null : 'the robot does not offer WebRTC';
    if (offer.webrtc && (rtcOnly || rtcFirst)) {
      // With QUIC to fall back on there is no reason to wait for the last unlikely path.
      rtcError = await this.tryRtc(offer.session_id, gen, rtcOnly ? undefined : RTC_FIRST_MS);
      if (rtcError === null) return;
    }
    let res;
    try {
      if (rtcOnly) throw new RaceError('all-candidates-timeout', rtcError ?? '');
      res = await raceCandidates(offer.candidates ?? [], offer.cert_fingerprints ?? [], { timeoutMs: p2pDeadlineMs(offer.p2p_hint) });
    } catch (e) {
      const err = e instanceof RaceError ? e : new RaceError('handshake-timeout', String((e as Error)?.message ?? e));
      const failure: P2pFailure = { reason: err.reason, natReport: offer.nat_report ?? null, candidates: offer.candidates ?? [], detail: err.message };
      if (this.closed || gen !== this.raceGen) return;
      // Both ends probe with WebRTC, so it gets through where QUIC cannot, and
      // it is still direct (ADR 0014).
      if (rtcError === null && this.o.transport !== 'quic') {
        rtcError = await this.tryRtc(offer.session_id, gen);
        if (rtcError === null) return;
      }
      if (offer.webrtc && rtcError) failure.detail = rtcOnly ? `WebRTC: ${rtcError}` : `${err.message}; WebRTC: ${rtcError}`;
      const relay = offer.relay;
      if (!relay || this.o.relay === false) {
        this.sink({ t: 'p2p-failed', failure });
        this.sink({ t: 'state', state: 'p2p-failed', detail: failure.detail });
        return;
      }
      // Last resort (ADR 0010): the same session through the cloud. The
      // diagnosis travels with the fallback so the pilot still learns what
      // to fix — a relayed session is a degraded one, not a fixed one.
      this.sink({ t: 'relaying', failure });
      this.sink({ t: 'state', state: 'connecting', detail: 'relay' });
      let rt: RelayTransport;
      try {
        rt = await RelayTransport.connect(relay.url, offer.session_id, relay.token);
      } catch (e2) {
        const detail = `${failure.detail}; relay: ${String((e2 as Error)?.message ?? e2)}`;
        if (this.closed || gen !== this.raceGen) return;
        this.sink({ t: 'p2p-failed', failure: { ...failure, reason: 'relay-unavailable', detail } });
        this.sink({ t: 'state', state: 'p2p-failed', detail });
        return;
      }
      if (this.closed || gen !== this.raceGen) { rt.close(); return; }
      await this.attach(rt);
      return;
    }
    if (this.closed || gen !== this.raceGen) { try { res.wt.close(); } catch { /* ignore */ } return; }
    await this.attach(new WebTransportTransport(res.wt, res.label));
  }

  /** Connect over WebRTC. `null` when it did, or when this attempt no longer counts; otherwise why not. */
  private async tryRtc(sessionId: string, gen: number, timeoutMs?: number): Promise<string | null> {
    this.sink({ t: 'state', state: 'connecting', detail: 'WebRTC' });
    const port = await new Promise<MessagePort | string>((r) => { this.gotRtc = r; this.sink({ t: 'want-rtc', sessionId, timeoutMs }); });
    if (this.closed || gen !== this.raceGen) { if (typeof port !== 'string') new WebRtcTransport(port).close(); return null; }
    if (typeof port === 'string') return port;
    await this.attach(new WebRtcTransport(port));
    return null;
  }

  private gotRtc: (port: MessagePort | string) => void = () => {};
  /** The page's answer to `want-rtc`: the connection, or why there is none. */
  rtc(port: MessagePort | string): void { this.gotRtc(port); }

  private async attach(t: Transport): Promise<void> {
    this.transport = t;
    this.pathLabel = t.label;
    this.rtcStats = null;
    if (t instanceof WebRtcTransport) {
      // Received, repaired, buffered and decoded by the browser: only to be shown.
      t.onPicture = (f) => {
        if (this.transport !== t) { f.close(); return; }
        this.quiet = 0;
        this.stats.framesDecoded++;
        this.stats.note(0, 0, 1);
        this.picturesShown++;
        this.paint(f);
      };
      t.onStats = (s) => {
        const bytes = s.bytesReceived - (this.rtcStats?.bytesReceived ?? 0);
        this.stats.bytesRx += bytes;
        this.stats.note(bytes, 0, 0);
        this.rtcLoss.push(s);
        if (this.rtcLoss.length > 6) this.rtcLoss.shift();
        this.rtcStats = s;
      };
      this.picturesShown = 0;
      this.rtcLoss = [];
    }
    this.lastSeq.clear();
    this.datagramLimit = 0;
    void this.datagramLoop(t);
    void this.streamLoop(t, new Promise<void>((r) => { this.welcomed = r; }));

    this.control = new ControlStream((m) => this.onControl(m), () => this.onTransportClosed('control stream closed'));
    try { await this.control.open(t); } catch (e) { this.sink({ t: 'error', message: `control stream: ${(e as Error).message}`, fatal: true }); return; }
    void t.closed.then((reason) => { if (this.transport === t) this.onTransportClosed(reason); });

    // Pilot speaks first — the agent learns the stream id from this line.
    this.control.send({ type: 'hello', proto: 2, session_id: this.sessionId, client: { kind: 'browser', name: this.o.clientName ?? '@seyd/core', version: '0.1.0' }, token: this.o.token, streams: 1 });
    this.timers.push(setInterval(() => this.control?.send({ type: 'ping', t1: nowUs() }), 1000));
    this.quiet = 0;
    this.timers.push(setInterval(() => {
      // A phone that changes network gets no word of it, and the transport's own
      // timeout is 10 s. Counted in ticks, so that a page that slept is not hasty.
      if (++this.quiet > QUIET_TICKS) { this.onTransportClosed('nothing heard from the robot'); return; }
      this.emitDatagramLimit(); this.emitStats();
    }, 500));
    this.timers.push(setInterval(() => this.sendPilotStats(), 1000));
  }

  private onTransportClosed(detail: string): void {
    if (this.closed || !this.transport) return;
    const wasRelay = this.transport.kind === 'relay';
    this.teardownTransport();
    this.sink({ t: 'state', state: 'p2p-failed', detail });
    this.sink({ t: 'p2p-failed', failure: { reason: wasRelay ? 'relay-unavailable' : 'handshake-timeout', natReport: this.offer?.nat_report ?? null, candidates: this.offer?.candidates ?? [], detail: `session dropped: ${detail}` } });
  }

  /** The robot itself refused us: say so, rather than blame the network when it hangs up. */
  private onDenied(reason: string): void {
    this.sink({ t: 'error', message: `agent denied session: ${reason}`, fatal: true });
    if (!reason.startsWith('token-') && reason !== 'unknown-session') return;
    this.teardownTransport();
    this.sink({ t: 'state', state: 'p2p-failed', detail: reason });
    this.sink({ t: 'p2p-failed', failure: { reason: 'token-rejected', natReport: this.offer?.nat_report ?? null, candidates: this.offer?.candidates ?? [], detail: reason } });
  }

  private teardownTransport(): void {
    for (const t of this.timers) clearInterval(t);
    this.timers = [];
    void this.control?.close();
    this.control = null;
    const t = this.transport;
    this.transport = null;
    for (const o of this.outboxes.values()) o.stop();
    this.outboxes.clear();
    for (const s of this.slots.values()) s.supersede();
    this.slots.clear();
    t?.close();
    for (const r of this.reassemblers.values()) r.reset();
    this.presenter.reset();
    this.decoder?.close();
    this.decoder = null;
    this.videoChannel = null;
  }

  /** Drop the live session or the race, silently. Unlike `close()`, a later `connect()` works. */
  disconnect(): void {
    this.raceGen++;
    this.control?.send({ type: 'bye' });
    this.teardownTransport();
  }

  close(): void {
    this.closed = true;
    this.control?.send({ type: 'bye' });
    this.teardownTransport();
    this.sink({ t: 'state', state: 'closed' });
  }

  // ── control stream ──────────────────────────────────────────────────────

  private onControl(m: ControlMessage): void {
    this.quiet = 0;
    switch (m.type) {
      case 'welcome': {
        this.channels = (m.channels as ChannelInfo[]) ?? this.channels;
        this.qos = (m.qos as QosInfo) ?? null;
        this.setupChannels();
        this.emitDatagramLimit();
        this.welcomed();
        this.sink({ t: 'welcome', sessionId: String(m.session_id), role: (m.role as 'driver' | 'observer') ?? 'observer', channels: this.channels, qos: this.qos!, pathLabel: this.pathLabel ?? '', transport: this.transport?.kind ?? 'p2p' });
        this.sink({ t: 'state', state: 'connected' });
        if (this.o.qosProfile && this.qos && this.o.qosProfile !== this.qos.profile) this.setQos(this.o.qosProfile);
        if (this.videoChannel) this.control?.send({ type: 'request-keyframe', ch: this.videoChannel.id });
        break;
      }
      case 'denied':
        this.onDenied(String(m.reason));
        break;
      case 'ended':
        this.sink({ t: 'ended', reason: String(m.reason ?? '') });
        break;
      case 'pong':
        this.clock.onPong(Number(m.t1), Number(m.t2));
        break;
      case 'qos-ack':
        this.qos = (m.qos as QosInfo) ?? this.qos;
        this.qosPublisher = (m.publisher as string) ?? null;
        this.applyQos();
        break;
      case 'message-gap':
        if (m.reason === 'too-old') this.sink({ t: 'message-gap', channelId: Number(m.ch), missed: Number(m.missed), reason: 'too-old' });
        break;
      case 'agent-stats':
        this.stats.noteAgentStats(m as never);
        this.tr(`AGENT sent=${m.frames_sent} dropB=${m.frames_dropped_backlog} stale=${m.frames_skipped_stale} kf=${m.keyframes_requested} chunks=${m.chunks_sent} lost=${m.lost_packets} rtt=${m.rtt_ms} minrtt=${m.min_rtt_ms} cwnd=${m.cwnd} kbps=${m.delivery_kbps}`);
        break;
      default:
        this.sink({ t: 'control', msg: m });
    }
  }

  private setupChannels(): void {
    const video = this.channels.find((c) => c.kind === 'video') ?? null;
    if (this.transport instanceof WebRtcTransport) { this.videoChannel = video; this.applyQos(); return; }
    if (video && (!this.videoChannel || this.videoChannel.id !== video.id || this.videoChannel.codec !== video.codec)) {
      this.videoChannel = video;
      this.decoder?.close();
      const onErr = (e: Error) => { this.tr(`DECERR ${e.message}`); this.sink({ t: 'error', message: `decoder: ${e.message}`, fatal: false }); };
      // MJPEG is not a WebCodecs codec, so it gets its own decoder rather than
      // a codec string. Everything downstream is identical.
      this.decoder = isMjpeg(video.codec)
        ? new MjpegDecoder({ onFrame: (f) => this.onDecoded(f), onError: onErr })
        : new Decoder({
            codec: video.codec || 'avc1.42001f',
            onFrame: (f) => this.onDecoded(f),
            onError: onErr,
            onNeedKeyframe: () => this.control?.send({ type: 'request-keyframe', ch: video.id }),
          });
      const codec = video.codec || 'avc1.42001f';
      try { this.decoder.configure(); } catch (e) { this.sink({ t: 'error', message: `decoder configure: ${(e as Error).message}`, fatal: true }); }
      // Asked after configuring, not before, so the common case costs nothing:
      // configure() succeeds for an unsupported codec on some builds and then
      // simply never emits a frame. Without this the pilot connects, receives
      // everything, and shows a blank canvas with nothing in the log.
      void (isMjpeg(codec) ? MjpegDecoder.supported() : Decoder.supported(codec)).then((ok) => {
        if (ok || this.videoChannel?.codec !== video.codec) return;
        this.tr(`DECUNSUP ${codec}`);
        this.sink({
          t: 'error',
          message: `this browser cannot decode ${codec}. H.265 needs a hardware `
            + `decoder, which many machines and all headless browsers lack — `
            + `try a different browser or machine, or ask for an H.264 stream.`,
          fatal: true,
        });
      });
    }
    this.applyQos();
  }

  private applyQos(): void {
    if (!this.qos) return;
    for (const r of this.reassemblers.values()) { r.deadlineDeltaMs = this.qos.deadline_delta_ms; r.deadlineKeyMs = this.qos.deadline_key_ms; }
    // The profile owns the judder/latency trade-off (ADR 0005); an explicit
    // option is the operator overriding it, so it wins and is not re-applied.
    const fromProfile = this.qos.presentation_delay_ms;
    if (this.o.presentationDelayMs === undefined && typeof fromProfile === 'number') {
      this.presenter.setDelay(fromProfile);
    }
  }

  private reassemblerFor(channelId: number): Reassembler {
    let r = this.reassemblers.get(channelId);
    if (!r) {
      r = new Reassembler({
        deadlineDeltaMs: this.qos?.deadline_delta_ms ?? 30,
        deadlineKeyMs: this.qos?.deadline_key_ms ?? 60,
        onFrame: (f) => this.onFrame(channelId, f),
        onLoss: (l) => {
          this.tr(`LOSS id=${l.frameId} key=${l.keyframe} superseded=${l.superseded} missing=${l.chunksMissing}`);
          this.degraded = true;
          // Report the loss and let the agent choose how to repair it. A broken
          // reference chain does not necessarily need a keyframe — an LTR
          // reference or an intra-refresh cycle is far cheaper, and the agent
          // knows what it last asked for.
          //
          // Deliberately *not* also calling `requestRecovery()` here. Both
          // messages reach the agent inside its 250 ms rate limit, the
          // keyframe request wins, and every loss becomes an IDR regardless of
          // what the ladder would have chosen. `request-keyframe` is reserved
          // for the decoder genuinely needing a key chunk, which `decode()`
          // signals on its own.
          this.control?.send({ type: 'loss', ch: channelId, frame_id: l.frameId, key: l.keyframe });
        },
      });
      this.reassemblers.set(channelId, r);
    }
    return r;
  }

  setQos(profile: string): void {
    this.control?.send({ type: 'set-qos', profile });
  }

  requestKeyframe(): void {
    if (this.videoChannel) this.control?.send({ type: 'request-keyframe', ch: this.videoChannel.id });
  }

  // ── datagrams ───────────────────────────────────────────────────────────

  private shouldDrop(): boolean {
    const l = this.o.loss;
    if (!l || l.rate <= 0) return false;
    if (this.burstLeft > 0) { this.burstLeft--; return true; }
    let x = this.rngState;
    x ^= x << 13; x ^= x >>> 17; x ^= x << 5;
    this.rngState = x >>> 0;
    if (this.rngState / 4294967296 < l.rate / l.burst) { this.burstLeft = l.burst - 1; return true; }
    return false;
  }

  private async datagramLoop(t: Transport): Promise<void> {
    const reader = t.datagrams.getReader();
    try {
      for (;;) {
        const { value, done } = await reader.read();
        if (done || this.transport !== t) break;
        if (this.shouldDrop()) { this.stats.chunksDropped++; continue; }
        this.onDatagram(value);
      }
    } catch { /* transport closed; t.closed handles it */ }
    try { reader.releaseLock(); } catch { /* ignore */ }
  }

  /** Messages too large for a datagram, and those on `every` channels. They wait for `welcome`, which says what the channels are. */
  private async streamLoop(t: Transport, welcomed: Promise<void>): Promise<void> {
    const reader = t.streams.getReader();
    try {
      for (;;) {
        const { value, done } = await reader.read();
        if (done || this.transport !== t) break;
        void welcomed.then(() => readMessages(
          value,
          (id) => {
            const ch = this.transport === t && this.channels.find((c) => c.id === id && c.kind === 'sensor');
            return ch ? messageLimit(ch) : null;
          },
          (id, m) => {
            if (this.transport !== t) return;
            const every = this.channels.find((c) => c.id === id)?.delivery === 'every';
            const last = this.lastSeq.get(id) ?? 0;
            if (every ? m.seq <= last : !newer(this.lastSeq.get(id), m.seq)) return;
            this.lastSeq.set(id, m.seq);
            if (every && m.seq > last + 1) this.sink({ t: 'message-gap', channelId: id, missed: m.seq - last - 1, reason: 'skipped' });
            this.stats.bytesRx += m.payload.length;
            this.sink({ t: 'sensor', channelId: id, seq: m.seq, raw: m.payload, sendTs: m.sendTs }, [m.payload.buffer as ArrayBuffer]);
          },
        ));
      }
    } catch { /* transport closed; t.closed handles it */ }
  }

  private emitDatagramLimit(): void {
    const bytes = Math.max(0, (this.transport?.maxDatagramSize ?? 0) - HEADER_LEN);
    if (bytes === this.datagramLimit) return;
    this.datagramLimit = bytes;
    this.sink({ t: 'datagram-limit', bytes });
  }

  private onDatagram(u8: Uint8Array): void {
    this.quiet = 0;
    this.stats.chunksRx++;
    this.stats.bytesRx += u8.byteLength;
    const p = parseChunk(u8);
    if (!p) { this.stats.chunksBadHeader++; return; }
    const h = p.header;
    const ch = this.channels.find((c) => c.id === h.channelId);
    if (h.chunkIdx >= h.n) this.stats.parityRx++;
    if (ch?.kind === 'sensor') {
      if (ch.delivery === 'latest') {
        if (!newer(this.lastSeq.get(ch.id), h.frameId)) return; // overtaken by a newer one
        this.lastSeq.set(ch.id, h.frameId);
      }
      this.sink({ t: 'sensor', channelId: h.channelId, seq: h.frameId, raw: p.payload.slice(), sendTs: h.sendTs });
      return;
    }
    if (!ch || ch.kind !== 'video') return;
    this.stats.note(u8.byteLength, h.chunkIdx >= h.n ? u8.byteLength : 0, 0);
    this.reassemblerFor(h.channelId).push(h, p.payload);
  }

  private onFrame(channelId: number, f: AssembledFrame): void {
    this.stats.note(0, 0, 1);
    this.stats.noteSpread(f.lastSeenMs - f.firstSeenMs);
    const g2g = this.clock.oneWayMs(f.sendTsFirst);
    if (g2g !== null) this.stats.noteG2g(g2g);
    if (f.keyframe) this.degraded = false;
    if (this.o.trace) {
      const order = this.lastFrameIdIn === null ? 'first' : ((f.frameId - this.lastFrameIdIn) & 0xffff) === 1 ? 'ok' : `GAP(${(f.frameId - this.lastFrameIdIn) & 0xffff})`;
      this.lastFrameIdIn = f.frameId;
      this.tr(`IN id=${f.frameId} key=${f.keyframe ? 1 : 0} bytes=${f.data.length} rec=${f.recovered ? 1 : 0} cap=${f.captureTsUs ?? -1} spread=${(f.lastSeenMs - f.firstSeenMs).toFixed(1)} g2g=${g2g === null ? '-' : g2g.toFixed(1)} q=${this.decoder?.queueSize ?? '-'} ${order}`);
    }
    if (!this.decoder) return;
    if (this.qos?.on_loss === 'freeze-until-idr' && this.degraded && !f.keyframe) return;
    // The agent's capture clock, not arrival time: it is the only timeline on
    // which frames are evenly spaced, and the presenter pays frames out on it.
    // Falls back to arrival for an agent that sends no frame meta.
    const tsUs = f.captureTsUs === null ? nowUs() : Number(f.captureTsUs);
    this.decoder.decode(f.data, f.keyframe, tsUs);
  }

  private onDecoded(frame: VideoFrame): void {
    this.stats.framesDecoded++;
    if (this.o.trace) {
      const ts = frame.timestamp;
      this.tr(`OUT #${this.outIndex++} ts=${ts} ${ts < this.lastOutTs ? 'BACKWARDS' : 'ok'} q=${this.decoder?.queueSize ?? '-'}`);
      this.lastOutTs = ts;
    }
    this.presenter.push(frame);
  }

  /** Paint one frame at its scheduled moment. Owns the frame from here. */
  private paint(frame: VideoFrame): void {
    this.tr(`SHOW ts=${frame.timestamp} q=${this.presenter.counters.queued}`);
    const canvas = this.o.canvas;
    if (canvas && this.ctx) {
      if (canvas.width !== frame.displayWidth || canvas.height !== frame.displayHeight) {
        canvas.width = frame.displayWidth;
        canvas.height = frame.displayHeight;
        this.sink({ t: 'video-size', width: canvas.width, height: canvas.height });
      }
      this.ctx.drawImage(frame, 0, 0);
    }
    if (this.o.emitFrames && this.videoChannel) {
      const clone = canvas ? frame.clone() : frame;
      this.sink({ t: 'frame', channelId: this.videoChannel.id, frame: clone }, [clone as unknown as Transferable]);
      if (canvas) frame.close();
    } else {
      frame.close();
    }
  }

  /**
   * Send a message on a command channel, the way the channel delivers.
   * `SeydSession.send` decides beforehand whether it can go.
   */
  send(channelId: number, payload: Uint8Array): boolean {
    const every = this.channels.find((c) => c.id === channelId)?.delivery === 'every';
    const t = this.transport;
    if (!t) {
      if (every) this.sink({ t: 'message-gap', channelId, missed: 1, reason: 'not-sent' });
      return false;
    }
    if (every) {
      let o = this.outboxes.get(channelId);
      if (!o) {
        o = new Outbox(channelId, () => t.openStream(), {
          now: nowUs,
          onSettled: (bytes) => this.sink({ t: 'message-settled', channelId, bytes }),
          onLost: (missed) => this.sink({ t: 'message-gap', channelId, missed, reason: 'not-sent' }),
        });
        this.outboxes.set(channelId, o);
      }
      o.push(payload);
      return true;
    }
    const seq = (this.seqs.get(channelId) ?? 0) + 1;
    this.seqs.set(channelId, seq);
    let slot = this.slots.get(channelId);
    if (payload.length > Math.min(MAX_IN_DATAGRAM, t.maxDatagramSize - HEADER_LEN) && this.channels.find((c) => c.id === channelId)?.delivery) {
      if (!slot) { slot = new Slot(channelId, () => t.openStream()); this.slots.set(channelId, slot); }
      slot.put(encodeStreamMessage(seq, nowUs(), payload));
      return true;
    }
    slot?.supersede();
    t.sendDatagram(encodeMessage(channelId, seq, payload, nowUs()));
    return true;
  }

  // ── stats ───────────────────────────────────────────────────────────────

  private snapshot(): PilotStats {
    const r = this.videoChannel ? this.reassemblerFor(this.videoChannel.id).counters : new Reassembler({ deadlineDeltaMs: 0, deadlineKeyMs: 0, onFrame: () => {}, onLoss: () => {} }).counters;
    const s = this.stats.snapshot({
      reassembler: r,
      decodeErrors: this.decoder?.errors ?? 0, keyframesRequested: this.decoder?.keyframesRequested ?? 0,
      decodeQueue: this.decoder?.queueSize ?? 0, degraded: this.degraded,
      presenter: this.presenter.counters, presentationDelayMs: this.presenter.delayMs,
      rttMs: this.clock.rttUs === null ? null : this.clock.rttUs / 1000, offsetUs: this.clock.offsetUs,
      pathLabel: this.pathLabel, transport: this.transport?.kind ?? null, qos: this.qos, qosPublisher: this.qosPublisher, injecting: this.o.loss && this.o.loss.rate > 0 ? this.o.loss : null,
    });
    return this.transport instanceof WebRtcTransport ? this.asRtc(s) : s;
  }

  /** The browser's own counters in place of ours, which see no video on WebRTC. */
  private asRtc(s: PilotStats): PilotStats {
    const r = this.rtcStats, first = this.rtcLoss[0];
    const rx = r ? r.packetsReceived - first.packetsReceived : 0, lost = r ? r.packetsLost - first.packetsLost : 0;
    const loss = rx + lost > 0 ? Math.max(0, lost / (rx + lost) * 100) : 0;
    return {
      ...s, webrtc: r, chunksRx: r?.packetsReceived ?? 0, chunksMissing: r?.packetsLost ?? 0,
      framesSeen: r?.framesReceived ?? 0, framesClean: r?.framesDecoded ?? 0, framesIncomplete: r?.framesDropped ?? 0,
      keyframesClean: r?.keyFramesDecoded ?? 0, framesShown: this.picturesShown,
      presentationDelayMs: r?.bufferMs ?? 0, lossEstPct: loss, lossTruePct: loss, lossTrue: loss,
    };
  }

  private emitStats(): void {
    const s = this.snapshot();
    if (this.o.trace) { s.trace = this.traceBuf; this.traceBuf = []; }
    this.sink({ t: 'stats', stats: s });
    const loss = s.lossTruePct ?? s.lossEstPct;
    const state: LinkQuality['state'] = !this.transport ? 'lost' : loss >= 5 || s.keyframesLost > 0 && this.degraded ? 'poor' : loss >= 1 || this.degraded ? 'degraded' : 'good';
    this.sink({ t: 'link', link: { state, rttMs: s.rttMs, offsetUs: s.offsetUs, lossPct: loss, degradedPicture: this.degraded } });
  }

  private sendPilotStats(): void {
    const s = this.snapshot();
    if (this.transport instanceof WebRtcTransport) {
      // The robot has its own measure of this link; these are for its log.
      this.control?.send({ type: 'pilot-stats', kbps: s.kbps, fps: s.fps, webrtc: this.rtcStats });
      return;
    }
    // Both counters as of one instant (see StatsTracker.lastLossPair): the
    // agent differences them to measure loss, and a pairing taken at two
    // different moments turns ordinary rate variation into phantom loss.
    const pair = this.stats.lastLossPair();
    this.control?.send({
      type: 'pilot-stats',
      chunks_sent_seen: pair?.sent, chunks_rx_seen: pair?.rx,
      chunks_rx: s.chunksRx, chunks_missing: s.chunksMissing, frames_clean: s.framesClean,
      frames_recovered: s.framesRecovered, frames_incomplete: s.framesIncomplete, keyframes_lost: s.keyframesLost,
      frames_timed_out: s.framesTimedOut, frames_timed_out_late: s.framesTimedOutLate, keyframes_timed_out: s.keyframesTimedOut, chunks_late: s.chunksLate,
      kbps: s.kbps, fps: s.fps, g2g_ms: s.g2gP50Ms, decode_q: s.decodeQueue,
    });
  }
}
void MAX_TRANSFER_HISTORY;
