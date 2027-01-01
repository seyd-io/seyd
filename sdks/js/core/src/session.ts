// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
// SeydSession — the public entry point. Signaling on the main thread, the
// media engine on a worker (or inline). Direct first: over QUIC, and when that
// race fails over WebRTC (ADR 0014). When both fail the session falls back
// to the cloud relay when the offer carries one (ADR 0010, surfaced as a
// `relay` event and `transport === 'relay'`), otherwise surfaces as a
// `p2p-failed` event with the robot's NatReport and is retried every 15 s.
import { EngineEvent } from './engine.js';
import { Host, InlineHost, WorkerHost, workerSupported } from './host.js';
import { MAX_IN_DATAGRAM, MESSAGE_HEADER, messageLimit, queueLimit } from './messages.js';
import { openRtc, rtcSupported } from './rtc.js';
import { SignalClient } from './signal.js';
import { SilenceWatch } from './silence.js';
import { ChannelInfo, FailureReason, Offer, P2pFailure, PilotStats, QosInfo, SessionEvents, SessionState, TransportKind } from './types.js';

export interface SeydSessionOptions {
  signalUrl: string;
  /** A session token. It lives for minutes, so give `getToken` instead if the session may have to reconnect. */
  token?: string;
  /**
   * Returns a fresh session token. Asked before every connection to signaling,
   * the first one and each reconnect, for example when a phone wakes up after
   * an hour. Takes the place of `token`. `null` connects without one; a
   * rejected promise is tried again.
   */
  getToken?: () => Promise<string | null | undefined>;
  /** Canvas to render the primary video channel into. */
  canvas?: HTMLCanvasElement | null;
  /** Also emit `frame` events (VideoFrame, transferred) — needed if you render yourself. */
  emitFrames?: boolean;
  /** 'worker' (default when supported) or 'inline'. */
  host?: 'auto' | 'worker' | 'inline';
  /** Supply your own Worker (built from `@seyd/core/worker`) if your bundler needs it. */
  worker?: Worker;
  qos?: string | null;
  loss?: { rate: number; burst: number } | null;
  /** Collect a per-frame pipeline trace in `lastStats.trace` (debugging). */
  trace?: boolean;
  /** Debug: only race candidates with these labels (e.g. ['srflx']). */
  paths?: string[] | null;
  clientName?: string;
  /**
   * Hold each decoded frame until its capture timestamp is due, up to this many
   * ms behind the capture timeline — trading latency for immunity to pipeline
   * jitter, chiefly the once-per-GOP keyframe burst (ADR 0005). 0 restores
   * decode-on-arrival. Leave unset to take the value from the robot's QoS
   * profile (latency 50, balanced 100, quality 150); setting it overrides the
   * profile for this session. On WebRTC it is how long the browser is asked to
   * hold a frame, and unset means 0.
   */
  presentationDelayMs?: number;
  /**
   * The longest a sensor channel may go without a message, in ms, by channel
   * name, before `silence` is emitted (ADR 0018). Takes the place of what the
   * robot set for that channel; 0 turns it off.
   */
  deadlines?: Record<string, number>;
  retryMs?: number;
  /**
   * Which direct transport to use (ADR 0014). `auto`, the default, tries
   * WebRTC and then QUIC, or the other way round if the robot asks for it, as
   * one with several cameras does. `quic` is the expert's choice for the lowest
   * delay, in browsers that have WebTransport. `webrtc` uses only WebRTC.
   * WebRTC needs a robot that offers it: H.264 on its first video channel.
   */
  transport?: 'auto' | 'quic' | 'webrtc';
  /**
   * STUN and TURN servers for WebRTC. Unset uses public STUN servers. A session
   * that a TURN server carries is reported as direct; it is your relay.
   */
  iceServers?: RTCIceServer[];
  /**
   * Fall back to the cloud relay when no direct path connects and the robot
   * allows it (ADR 0010). Default true. The session then reports
   * `transport: 'relay'` and emits `relay` with the direct-path diagnosis.
   */
  relay?: boolean;
  /** Allow more than one live session to the same robot from this document (multi-view). Default: a new session closes the previous one. */
  allowMultiple?: boolean;
}

/** A robot lets go of a silent pilot after 10 s, so after this long the session is gone. */
const SLEPT_MS = 11_000;
/** A session that lasted this long and then dropped is worth one quiet retry. */
const SETTLED_MS = 5_000;

// One live session per (signal URL, robot) per document unless opted out.
// Two sessions on one page mean two decoders on one canvas and a second
// signaling subject that the cloud gives the observer role — exactly the
// "picture replays / controls dead" failure seen in the field.
const liveSessions = new Map<string, SeydSession>();

type Handler<T> = (ev: T) => void;

export class SeydSession {
  state: SessionState = 'idle';
  channels: ChannelInfo[] = [];
  qos: QosInfo | null = null;
  role: 'driver' | 'observer' | null = null;
  sessionId: string | null = null;
  robotId: string | null = null;
  pathLabel: string | null = null;
  /** 'p2p' or 'relay' once connected (ADR 0010); null before. */
  transport: TransportKind | null = null;
  /** Candidates the robot advertised in the last offer (label/url/priority). */
  candidates: Offer['candidates'] = [];
  lastStats: PilotStats | null = null;
  lastFailure: P2pFailure | null = null;

  private signal: SignalClient;
  private host: Host;
  private handlers = new Map<string, Set<Handler<unknown>>>();
  private offer: Offer | null = null;
  private peerGone = false;
  private retryTimer: ReturnType<typeof setTimeout> | null = null;
  private closed = false;
  /** Between leaving the page and coming back to it (back/forward cache). */
  private suspended = false;
  /** The engine was told to disconnect; whatever it still reports is about the old session. */
  private engineDetached = false;
  private decoderText = new TextDecoder();
  /** Bytes given to the engine on each `every` channel and not yet sent. */
  private queued = new Map<number, number>();
  private datagramLimit = 0;

  private silence = new SilenceWatch((id, silent) => {
    const channel = this.channels.find((c) => c.id === id);
    if (channel) this.emit('silence', { channel, silent });
  });

  private inWorker = false;
  private liveSince = 0;
  /** When the engine last said anything, by the wall clock, which goes on while a phone sleeps. */
  private heardAt = 0;
  private slept = false;
  private hiddenAt = 0;

  constructor(private o: SeydSessionOptions) {
    this.signal = new SignalClient(o.signalUrl, o.getToken ?? o.token);
    const mode = o.host ?? 'auto';
    const useWorker = mode === 'worker' || (mode === 'auto' && workerSupported());
    let canvas: OffscreenCanvas | HTMLCanvasElement | null = o.canvas ?? null;
    const transfer: Transferable[] = [];
    this.inWorker = useWorker;
    if (useWorker) {
      // Literal `new Worker(new URL(..., import.meta.url))` so bundlers (Vite,
      // webpack) discover and emit the worker chunk.
      const worker = o.worker ?? new Worker(new URL('./worker.js', import.meta.url), { type: 'module' });
      this.host = new WorkerHost(worker);
      if (o.canvas) { canvas = o.canvas.transferControlToOffscreen(); transfer.push(canvas); }
    } else {
      this.host = new InlineHost();
    }
    this.host.onEvent((ev) => this.onEngine(ev));
    this.host.post({ t: 'init', options: { canvas, emitFrames: !!o.emitFrames, loss: o.loss ?? null, trace: !!o.trace, paths: o.paths ?? null, qosProfile: o.qos ?? null, clientName: o.clientName, token: o.token, presentationDelayMs: o.presentationDelayMs, relay: o.relay !== false, transport: o.transport ?? 'auto' } }, transfer);

    this.signal.on('auth-ok', () => {
      // A signaling reconnect while the P2P session is racing or live must not
      // ask for a second offer: the QUIC session survives signaling drops.
      if (!this.robotId || this.state === 'connecting' || this.state === 'connected') return;
      this.setState('waiting-robot');
      this.signal.connectRobot(this.robotId!, this.offer?.resume);
    });
    this.signal.on('offer', (offer) => this.onOffer(offer));
    this.signal.on('robot-offline', () => this.fail('robot-offline', null));
    this.signal.on('denied', ({ reason }) => {
      // The live session does not need signaling. Only a reconnect would.
      if (this.state === 'connected') { this.emit('error', { message: `signaling denied: ${reason}`, fatal: false }); return; }
      this.emit('error', { message: `signaling denied: ${reason}`, fatal: true }); this.fail('token-rejected', null, reason);
    });
    // The transport close is what tears the session down; remembering the
    // cloud's notice makes the resulting failure report say 'robot-offline'
    // instead of blaming the re-race ('handshake-timeout').
    this.signal.on('peer-disconnected', () => { this.peerGone = true; });
    this.signal.on('close', () => { if (this.state === 'signaling' || this.state === 'waiting-robot') this.setState('signaling', 'reconnecting'); });
  }

  on<K extends keyof SessionEvents>(type: K, h: Handler<SessionEvents[K]>): () => void {
    let set = this.handlers.get(type);
    if (!set) { set = new Set(); this.handlers.set(type, set); }
    set.add(h as Handler<unknown>);
    return () => set!.delete(h as Handler<unknown>);
  }
  private emit<K extends keyof SessionEvents>(type: K, ev: SessionEvents[K]): void { this.handlers.get(type)?.forEach((h) => h(ev)); }
  private setState(state: SessionState, detail?: string): void {
    if (state !== 'connected' && state !== 'connecting') this.silence.stop();
    this.state = state; this.emit('state', { state, detail });
  }

  async connect(robotId: string): Promise<void> {
    if (this.closed) throw new Error('session is closed');
    this.robotId = robotId;
    const key = `${this.o.signalUrl}|${robotId}`;
    this.liveKey = key;
    if (!this.o.allowMultiple) {
      const prev = liveSessions.get(key);
      if (prev && prev !== this) { console.warn('[seyd] closing previous session to', robotId); prev.close(); }
      liveSessions.set(key, this);
    }
    this.suspended = false;
    if (typeof window !== 'undefined') {
      // The same listener twice is registered once, so a second connect() is fine.
      window.addEventListener('pagehide', this.onPageHide);
      window.addEventListener('pageshow', this.onPageShow);
      window.addEventListener('online', this.onOnline);
      if (typeof document !== 'undefined') document.addEventListener('visibilitychange', this.onVisibility);
    }
    this.setState('signaling');
    this.signal.connect();
  }
  private liveKey: string | null = null;

  // A page the pilot navigates away from is not necessarily gone: browsers keep
  // it frozen for the Back button, sockets and all, and until they notice, the
  // robot has a driver who is not there and the next pilot is made an observer.
  // So leaving ends the session. The abort goes out on the signaling socket
  // here on the main thread because the worker may be frozen before it can say
  // goodbye itself; the cloud then revokes the session at the robot.
  private onPageHide = (): void => {
    if (this.closed || this.suspended) return;
    this.suspended = true;
    this.engineDetached = true;
    this.clearRetry();
    if (this.sessionId) this.signal.abort(this.sessionId);
    this.signal.close();
    this.host.post({ t: 'disconnect' });
    this.sessionId = null;
    this.role = null;
    this.transport = null;
    this.setState('idle', 'page-hidden');
  };

  /** Back from the back/forward cache: a new session, in whatever role is free now. */
  private onPageShow = (): void => {
    if (this.closed || !this.suspended) return;
    this.suspended = false;
    this.setState('signaling', 'page-restored');
    this.signal.connect();
  };

  // A phone that is locked, or shows another app, freezes the page: no timers, no
  // network. When it wakes, what the page believes about its connections is old
  // news, and so is any failure it reports about them. So it starts over at once.
  private onVisibility = (): void => {
    if (document.hidden) { this.hiddenAt = Date.now(); return; }
    if (this.closed || this.suspended || !this.robotId) return;
    if (this.state === 'connected') { if (this.slept || (this.inWorker && Date.now() - this.heardAt > SLEPT_MS)) this.resume(); return; }
    if (this.state === 'p2p-failed' || (this.hiddenAt && Date.now() - this.hiddenAt > SETTLED_MS)) this.resume();
  };

  /** The network is back: no reason to sit out a wait that began without it. */
  private onOnline = (): void => {
    if (!this.closed && !this.suspended && this.robotId && this.state !== 'connected' && !(typeof document !== 'undefined' && document.hidden)) this.resume();
  };

  /** Start a new session in place of one that is gone, without calling it a failure. */
  private resume(): void {
    this.clearRetry();
    this.slept = false;
    this.peerGone = false;
    this.liveSince = 0;
    this.engineDetached = true;
    // Gives the driver's place back, in case the robot has not noticed yet.
    if (this.sessionId) this.signal.abort(this.sessionId);
    this.host.post({ t: 'disconnect' });
    this.sessionId = null; this.role = null; this.transport = null;
    // A signaling connection made with a token that cannot be renewed is worth keeping.
    if (this.signal.isOpen && !this.o.getToken) {
      this.setState('waiting-robot', 'reconnecting');
      this.signal.connectRobot(this.robotId!, this.offer?.resume);
      // It may be as dead as the session was, and a socket does not say so.
      this.retryTimer = setTimeout(() => this.reopenSignaling(), 3000);
      return;
    }
    this.reopenSignaling();
  }

  private reopenSignaling(): void {
    this.signal.close();
    this.setState('signaling', 'reconnecting');
    this.signal.connect();
  }

  private onOffer(offer: Offer): void {
    this.peerGone = false;
    if (this.closed) return;
    if (this.state === 'connecting' || this.state === 'connected') {
      // Already racing or live: this offer is a duplicate (or a stale retry);
      // taking it would replace sessionId/role with a second session's.
      this.signal.abort(offer.session_id);
      return;
    }
    this.offer = offer;
    this.sessionId = offer.session_id;
    this.role = offer.role;
    this.candidates = offer.candidates ?? [];
    this.channels = offer.channels ?? [];
    this.transport = null;
    this.clearRetry();
    this.engineDetached = false;
    this.host.post({ t: 'connect', offer, token: this.signal.token });
  }

  private fail(reason: FailureReason, failure: P2pFailure | null, detail?: string): void {
    if (this.peerGone && reason !== 'robot-offline') { reason = 'robot-offline'; failure = null; detail = 'robot went offline'; }
    const f: P2pFailure = failure ?? { reason, natReport: this.offer?.nat_report ?? null, candidates: this.offer?.candidates ?? [], detail };
    this.lastFailure = f;
    if (this.sessionId) this.signal.report(this.sessionId, 'failed', { failure_reason: f.reason });
    this.setState('p2p-failed', f.detail ?? f.reason);
    this.emit('p2p-failed', f);
    this.scheduleRetry();
  }

  private scheduleRetry(): void {
    this.clearRetry();
    if (this.closed) return;
    this.retryTimer = setTimeout(() => {
      if (this.closed || !this.robotId) return;
      // Ask the cloud for a fresh offer (and a NAT punch); the offer callback re-races.
      if (this.sessionId) this.signal.retry(this.sessionId);
      this.setState('waiting-robot', 'retrying');
      this.signal.connectRobot(this.robotId!, this.offer?.resume);
    }, this.o.retryMs ?? 15000);
  }
  private clearRetry(): void { if (this.retryTimer) clearTimeout(this.retryTimer); this.retryTimer = null; }

  /** The connection lives here, on the page's thread; the engine gets a port to it. */
  private async openWebRtc(sessionId: string, timeoutMs?: number): Promise<void> {
    let off: () => void = () => {};
    const answer = (sdp: string) => new Promise<string>((resolve, reject) => {
      const late = setTimeout(() => reject(new Error('the robot did not answer')), 8000);
      off = this.signal.on('rtc-answer', (a) => {
        if (a.session_id !== sessionId) return;
        clearTimeout(late);
        if (a.sdp) resolve(a.sdp); else reject(new Error(`the robot refused: ${a.error ?? 'no reason given'}`));
      });
      if (!this.signal.rtcOffer(sessionId, sdp)) { clearTimeout(late); reject(new Error('signaling is down')); }
    });
    let port: MessagePort | string;
    try {
      if (!rtcSupported()) throw new Error('this browser has no WebRTC');
      port = await openRtc(answer, { iceServers: this.o.iceServers, bufferMs: this.o.presentationDelayMs, timeoutMs });
    } catch (e) { port = String((e as Error)?.message ?? e); }
    off();
    if (this.sessionId !== sessionId) { if (typeof port !== 'string') port.postMessage({ t: 'close' }); return; }
    this.host.post({ t: 'rtc', port }, typeof port === 'string' ? [] : [port]);
  }

  private onEngine(ev: EngineEvent): void {
    const now = Date.now();
    if (this.inWorker && this.state === 'connected' && now - this.heardAt > SLEPT_MS) this.slept = true;
    this.heardAt = now;
    if (this.slept && !this.closed && typeof document !== 'undefined' && !document.hidden) this.resume();
    if (this.engineDetached && !this.closed) { if (ev.t === 'frame') ev.frame.close(); return; }
    switch (ev.t) {
      case 'state':
        if (ev.state === 'connecting') this.setState('connecting', ev.detail);
        else if (ev.state === 'connected') { this.liveSince = now; this.setState('connected'); }
        else if (ev.state === 'closed') { if (this.onClosedAck) { const k = this.onClosedAck; this.onClosedAck = null; k(); } else this.setState('closed'); }
        break;
      case 'welcome':
        this.queued.clear();
        this.channels = ev.channels; this.qos = ev.qos; this.role = ev.role; this.pathLabel = ev.pathLabel; this.transport = ev.transport;
        if (this.sessionId) this.signal.report(this.sessionId, ev.transport, { path_label: ev.pathLabel });
        this.silence.start(new Map(ev.channels.filter((c) => c.kind === 'sensor')
          .map((c): [number, number] => [c.id, this.o.deadlines?.[c.name] ?? c.deadline_ms ?? 0]).filter(([, ms]) => ms > 0)));
        this.emit('welcome', { sessionId: ev.sessionId, role: ev.role, channels: ev.channels, qos: ev.qos, pathLabel: ev.pathLabel, transport: ev.transport });
        break;
      case 'want-rtc': void this.openWebRtc(ev.sessionId, ev.timeoutMs); break;
      case 'relaying':
        // Not a failure yet: the diagnosis is kept so the UI can say why the
        // session is relayed, and `p2p-failed` stays for the real thing.
        this.lastFailure = ev.failure;
        this.transport = 'relay';
        this.emit('relay', { failure: ev.failure });
        break;
      case 'p2p-failed':
        this.transport = null;
        // A session that worked and dropped: try once more before calling it a failure.
        if (!this.closed && this.liveSince && now - this.liveSince > SETTLED_MS) { this.resume(); break; }
        this.liveSince = 0;
        this.fail(ev.failure.reason, ev.failure); break;
      case 'sensor': {
        const ch = this.channels.find((c) => c.id === ev.channelId);
        if (!ch) break;
        this.silence.heard(ch.id);
        let data: unknown = ev.raw;
        if (ch.codec === 'json') { try { data = JSON.parse(this.decoderText.decode(ev.raw)); } catch { data = null; } }
        this.emit('sensor', { channel: ch, seq: ev.seq, data, raw: ev.raw, sendTs: ev.sendTs });
        break;
      }
      case 'message-gap': {
        const ch = this.channels.find((c) => c.id === ev.channelId);
        if (ch) this.emit('message-gap', { channel: ch, missed: ev.missed, reason: ev.reason });
        break;
      }
      case 'message-settled': this.queued.set(ev.channelId, Math.max(0, (this.queued.get(ev.channelId) ?? 0) - ev.bytes)); break;
      case 'datagram-limit': this.datagramLimit = ev.bytes; break;
      case 'frame': {
        const ch = this.channels.find((c) => c.id === ev.channelId);
        if (ch) this.emit('frame', { channel: ch, frame: ev.frame }); else ev.frame.close();
        break;
      }
      case 'video-size': this.emit('video-size', { width: ev.width, height: ev.height }); break;
      case 'stats': this.lastStats = ev.stats; this.emit('stats', ev.stats); break;
      case 'link': this.emit('link', ev.link); break;
      case 'error': this.emit('error', { message: ev.message, fatal: ev.fatal }); break;
      case 'ended':
        if (this.closed) break;
        this.end('ended-by-robot');
        this.emit('ended', { reason: ev.reason });
        break;
      case 'control': break;
    }
  }

  /**
   * Send a command on a named command channel. An object is JSON-encoded, a
   * string is sent as UTF-8, a `Uint8Array` as it is.
   *
   * How it travels is the channel's `delivery`, which the robot declares. On a
   * `latest` channel the newest counts: a lost command is not sent again, and
   * one over about 1 kB, which takes longer, is skipped if a newer one is sent
   * before its turn. On an `every` channel
   * each one arrives, once and in order, while the session lives; those that
   * had not left when it ended, and those the robot dropped because they were
   * too old on arrival, are reported by `message-gap` and are not sent later. Arrival at the robot is not proof that it acted: show the state the
   * robot reports on a sensor channel, not the button.
   *
   * @returns `false`, with nothing sent, when the session is not `connected`,
   * the robot has no such command channel, or the message is too large: over
   * the channel's `max_message_bytes`, or over one datagram (about 1 kB) to a
   * robot older than ADR 0013. On an `every` channel also when its queue is
   * full, or when you are an observer.
   */
  send(channel: string, payload: unknown): boolean {
    const ch = this.channels.find((c) => c.name === channel && c.kind === 'command');
    if (!ch || this.state !== 'connected') return false;
    const bytes = payload instanceof Uint8Array ? payload : new TextEncoder().encode(typeof payload === 'string' ? payload : JSON.stringify(payload));
    if (bytes.length > messageLimit(ch)) return false;
    if (ch.delivery === 'every') {
      const queued = (this.queued.get(ch.id) ?? 0) + MESSAGE_HEADER + bytes.length;
      if (this.role !== 'driver' || queued > queueLimit(ch)) return false;
      this.queued.set(ch.id, queued);
    } else if (!ch.delivery) {
      if (bytes.length > this.datagramLimit) return false; // an older robot
    } else if (this.role !== 'driver' && bytes.length > Math.min(MAX_IN_DATAGRAM, this.datagramLimit)) return false;
    this.host.post({ t: 'send', channelId: ch.id, payload: bytes }, [bytes.buffer as ArrayBuffer]);
    return true;
  }

  hasCommandChannel(name: string): boolean { return this.channels.some((c) => c.kind === 'command' && c.name === name); }
  setQos(profile: string): void { this.host.post({ t: 'set-qos', profile }); }
  requestKeyframe(): void { this.host.post({ t: 'request-keyframe' }); }

  close(): void { this.end(); }

  private end(detail?: string): void {
    if (this.closed) return;
    this.closed = true;
    if (typeof window !== 'undefined') {
      window.removeEventListener('pagehide', this.onPageHide);
      window.removeEventListener('pageshow', this.onPageShow);
      window.removeEventListener('online', this.onOnline);
      if (typeof document !== 'undefined') document.removeEventListener('visibilitychange', this.onVisibility);
    }
    this.clearRetry();
    if (this.liveKey && liveSessions.get(this.liveKey) === this) liveSessions.delete(this.liveKey);
    if (this.sessionId) this.signal.abort(this.sessionId);
    // Let the engine close the WebTransport before the worker is terminated —
    // terminating first leaves a zombie QUIC session on the robot until idle
    // timeout. The engine answers with state 'closed'; 300 ms is the backstop.
    this.host.post({ t: 'close' });
    const kill = () => { if (this.terminateTimer) clearTimeout(this.terminateTimer); this.terminateTimer = null; this.host.terminate(); };
    this.terminateTimer = setTimeout(kill, 300);
    this.onClosedAck = kill;
    this.signal.close();
    this.setState('closed', detail);
  }
  private terminateTimer: ReturnType<typeof setTimeout> | null = null;
  private onClosedAck: (() => void) | null = null;
}
