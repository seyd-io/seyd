// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
// What the engine needs from a transport: datagrams in and out, one control
// byte stream, and a close signal. Three implementations: a WebTransport
// session, a WebRTC one (ADR 0014), and the cloud relay (ADR 0010) that carries
// the same bytes over a WebSocket when no direct path connected. WebRTC brings
// video as decoded pictures; otherwise the engine cannot tell them apart by
// behaviour, only by `kind` and `label`, and it shows those rather than hiding
// them.
import { TransportKind } from './types.js';

export interface ControlPipe {
  readable: ReadableStream<Uint8Array>;
  writable: WritableStream<Uint8Array>;
}

export interface Transport {
  readonly kind: TransportKind;
  /** Path label reported in stats: the winning candidate's, or 'relay'. */
  readonly label: string;
  readonly datagrams: ReadableStream<Uint8Array>;
  sendDatagram(u8: Uint8Array): void;
  /** The control stream. Opened once; the pilot speaks first on it. */
  openControl(): Promise<ControlPipe>;
  /** The largest datagram that can be sent now; it can change as the path is measured. */
  readonly maxDatagramSize: number;
  /** One-way streams the robot opens (ADR 0013). */
  readonly streams: ReadableStream<ReadableStream<Uint8Array>>;
  /** Open a one-way stream to the robot. A write waits while the link is busy. */
  openStream(): Promise<WritableStream<Uint8Array>>;
  /** Resolves with a reason once the transport is gone, however it went. */
  readonly closed: Promise<string>;
  close(): void;
}

export class WebTransportTransport implements Transport {
  readonly kind = 'p2p' as const;
  readonly datagrams: ReadableStream<Uint8Array>;
  readonly closed: Promise<string>;
  private dgWriter: WritableStreamDefaultWriter<Uint8Array>;

  constructor(private wt: WebTransport, readonly label: string) {
    this.datagrams = wt.datagrams.readable;
    this.dgWriter = wt.datagrams.writable.getWriter();
    this.closed = wt.closed.then(() => 'closed', (e) => String((e as Error)?.message ?? e));
  }
  sendDatagram(u8: Uint8Array): void { this.dgWriter.write(u8).catch(() => { /* closed */ }); }
  async openControl(): Promise<ControlPipe> {
    const s = await this.wt.createBidirectionalStream();
    return { readable: s.readable, writable: s.writable };
  }
  get maxDatagramSize(): number { return this.wt.datagrams.maxDatagramSize; }
  get streams(): ReadableStream<ReadableStream<Uint8Array>> {
    return this.wt.incomingUnidirectionalStreams as ReadableStream<ReadableStream<Uint8Array>>;
  }
  openStream(): Promise<WritableStream<Uint8Array>> { return this.wt.createUnidirectionalStream(); }
  close(): void {
    try { this.dgWriter.releaseLock(); } catch { /* ignore */ }
    try { this.wt.close(); } catch { /* ignore */ }
  }
}

/** First byte of a relay frame; mirrors packages/seyd-transport/src/relay.rs. */
export const RELAY_KIND_DATAGRAM = 1;
export const RELAY_KIND_CONTROL = 2;
export const RELAY_KIND_STREAM = 3;

const STREAM_FIN = 1;
const STREAM_RESET = 2;
/** Stream bytes per relay frame, so that a joystick command goes between them. */
const RELAY_PIECE = 16 * 1024;
/** A stream waits while the socket holds more than this. */
const RELAY_STREAM_BUFFERED = 32 * 1024;
/** The chunk header has 16 bits for a payload's length. */
const RELAY_MAX_DATAGRAM = 0xffff;

/** Outbound bytes a relay socket may hold before commands are dropped rather than queued. */
const RELAY_MAX_BUFFERED = 512 * 1024;

export class RelayError extends Error {
  constructor(readonly reason: 'relay-unavailable', message: string) { super(message); }
}

/**
 * A transport over one connection that carries whole messages, each
 * `[kind, ...payload]`: the relay's WebSocket, or the page's WebRTC data
 * channels. Subclasses move the frames; the streams are made here.
 */
abstract class FramedTransport implements Transport {
  abstract readonly kind: TransportKind;
  abstract readonly label: string;
  abstract readonly maxDatagramSize: number;
  readonly streams: ReadableStream<ReadableStream<Uint8Array>>;
  readonly datagrams: ReadableStream<Uint8Array>;
  readonly closed: Promise<string>;
  private dgCtl!: ReadableStreamDefaultController<Uint8Array>;
  private ctlCtl: ReadableStreamDefaultController<Uint8Array> | null = null;
  private streamsCtl!: ReadableStreamDefaultController<ReadableStream<Uint8Array>>;
  private inbound = new Map<number, ReadableStreamDefaultController<Uint8Array>>();
  private lastInbound = 0;
  private lastOutbound = 0;
  private ctlReadable: ReadableStream<Uint8Array>;
  private resolveClosed!: (reason: string) => void;
  private done = false;

  constructor() {
    this.datagrams = new ReadableStream<Uint8Array>({ start: (c) => { this.dgCtl = c; } });
    this.ctlReadable = new ReadableStream<Uint8Array>({ start: (c) => { this.ctlCtl = c; } });
    this.streams = new ReadableStream<ReadableStream<Uint8Array>>({ start: (c) => { this.streamsCtl = c; } });
    this.closed = new Promise<string>((r) => { this.resolveClosed = r; });
  }

  protected abstract sendFrame(frame: Uint8Array): void;
  protected abstract get open(): boolean;
  /** Stream bytes handed over and not yet sent. */
  protected abstract get streamBuffered(): number;
  /** Whether a datagram may go now; one that would wait is dropped instead. */
  protected abstract get datagramRoom(): boolean;
  abstract close(): void;

  protected onFrame(u8: Uint8Array): void {
    if (u8.length < 1) return;
    const payload = u8.subarray(1);
    try {
      if (u8[0] === RELAY_KIND_DATAGRAM) this.dgCtl.enqueue(payload);
      else if (u8[0] === RELAY_KIND_CONTROL) this.ctlCtl?.enqueue(payload);
      else if (u8[0] === RELAY_KIND_STREAM && payload.length >= 5) this.onStreamPiece(payload);
    } catch { /* stream closed */ }
  }

  /** `[stream u32 BE, flags u8, bytes]`: a piece of a stream the robot numbered. */
  private onStreamPiece(p: Uint8Array): void {
    const id = new DataView(p.buffer, p.byteOffset).getUint32(0);
    let ctl = this.inbound.get(id);
    if (!ctl) {
      if (id <= this.lastInbound) return; // one we already gave up on
      this.lastInbound = id;
      this.streamsCtl.enqueue(new ReadableStream<Uint8Array>({
        start: (c) => { ctl = c; },
        cancel: () => { this.inbound.delete(id); },
      }));
      this.inbound.set(id, ctl!);
    }
    if (p[4] & STREAM_RESET) { this.inbound.delete(id); ctl!.error(new Error('stream reset')); return; }
    if (p.length > 5) ctl!.enqueue(p.subarray(5));
    if (p[4] & STREAM_FIN) { this.inbound.delete(id); ctl!.close(); }
  }

  async openStream(): Promise<WritableStream<Uint8Array>> {
    const id = ++this.lastOutbound;
    const piece = (flags: number, data: Uint8Array): void => {
      if (!this.open) throw new Error('connection closed');
      const p = new Uint8Array(5 + data.length);
      new DataView(p.buffer).setUint32(0, id);
      p[4] = flags;
      p.set(data, 5);
      this.sendFrame(this.frame(RELAY_KIND_STREAM, p));
    };
    piece(0, new Uint8Array(0));
    return new WritableStream<Uint8Array>({
      write: async (data, ctl) => {
        for (let i = 0; i < data.length; i += RELAY_PIECE) {
          // Neither connection has an event for "drained" that reaches here, so look again shortly.
          while (this.open && this.streamBuffered > RELAY_STREAM_BUFFERED) {
            await new Promise((r) => setTimeout(r, 5));
          }
          if (ctl.signal.aborted) return;
          piece(0, data.subarray(i, i + RELAY_PIECE));
        }
      },
      close: () => piece(STREAM_FIN, new Uint8Array(0)),
      abort: () => { try { piece(STREAM_RESET, new Uint8Array(0)); } catch { /* closed */ } },
    });
  }

  sendDatagram(u8: Uint8Array): void {
    if (this.open && this.datagramRoom) this.sendFrame(this.frame(RELAY_KIND_DATAGRAM, u8));
  }

  async openControl(): Promise<ControlPipe> {
    const writable = new WritableStream<Uint8Array>({
      write: (chunk) => { if (this.open) this.sendFrame(this.frame(RELAY_KIND_CONTROL, chunk)); },
    });
    return { readable: this.ctlReadable, writable };
  }

  private frame(kind: number, payload: Uint8Array): Uint8Array {
    const out = new Uint8Array(payload.length + 1);
    out[0] = kind;
    out.set(payload, 1);
    return out;
  }

  protected finish(reason: string): void {
    if (this.done) return;
    this.done = true;
    try { this.dgCtl.close(); } catch { /* ignore */ }
    try { this.ctlCtl?.close(); } catch { /* ignore */ }
    try { this.streamsCtl.close(); } catch { /* ignore */ }
    for (const c of this.inbound.values()) { try { c.error(new Error(reason)); } catch { /* ignore */ } }
    this.inbound.clear();
    this.resolveClosed(reason);
  }
}

/**
 * The cloud relay as a Transport. One WebSocket to the signal server's
 * `/relay`; the first message attaches to the session with the token from the
 * offer, and the robot is only dialled by the cloud once we have. Binary
 * frames are `[kind, ...payload]`; nothing else crosses.
 */
export class RelayTransport extends FramedTransport {
  readonly kind = 'relay' as const;
  readonly label = 'relay';
  readonly maxDatagramSize = RELAY_MAX_DATAGRAM;

  private constructor(private ws: WebSocket) {
    super();
    ws.onmessage = (ev) => this.onMessage(ev);
    ws.onclose = (ev) => this.finish(`relay socket closed (${ev.code}${ev.reason ? ' ' + ev.reason : ''})`);
    ws.onerror = () => this.finish('relay socket error');
  }

  /**
   * Dial and attach. Resolves once the cloud reports the robot attached too,
   * so a `hello` sent right after is delivered; rejects with `RelayError` if
   * the relay refuses, the robot never shows up, or `timeoutMs` passes.
   */
  static connect(url: string, sessionId: string, token: string, { timeoutMs = 15000 }: { timeoutMs?: number } = {}): Promise<RelayTransport> {
    return new Promise((resolve, reject) => {
      let ws: WebSocket;
      try { ws = new WebSocket(url); } catch (e) { reject(new RelayError('relay-unavailable', String((e as Error)?.message ?? e))); return; }
      ws.binaryType = 'arraybuffer';
      let settled = false;
      const fail = (msg: string) => { if (settled) return; settled = true; clearTimeout(timer); try { ws.close(); } catch { /* ignore */ } reject(new RelayError('relay-unavailable', msg)); };
      const timer = setTimeout(() => fail(`relay attach timed out after ${timeoutMs} ms`), timeoutMs);
      ws.onopen = () => ws.send(JSON.stringify({ type: 'relay-attach', session_id: sessionId, token, party: 'pilot' }));
      ws.onerror = () => fail('relay socket error');
      ws.onclose = (ev) => fail(`relay closed before attach (${ev.code}${ev.reason ? ' ' + ev.reason : ''})`);
      ws.onmessage = (ev) => {
        if (typeof ev.data !== 'string') return;
        let msg: { type?: string; reason?: string };
        try { msg = JSON.parse(ev.data); } catch { return; }
        if (msg.type === 'relay-attached') {
          settled = true; clearTimeout(timer);
          resolve(new RelayTransport(ws));
        } else if (msg.type === 'denied' || msg.type === 'relay-closed') {
          fail(`relay ${msg.type}: ${msg.reason ?? 'unknown'}`);
        }
      };
    });
  }

  private onMessage(ev: MessageEvent): void {
    if (typeof ev.data === 'string') {
      let msg: { type?: string; reason?: string };
      try { msg = JSON.parse(ev.data); } catch { return; }
      if (msg.type === 'relay-closed' || msg.type === 'denied') this.finish(`relay ${msg.type}: ${msg.reason ?? 'unknown'}`);
      return;
    }
    this.onFrame(new Uint8Array(ev.data as ArrayBuffer));
  }

  protected get open(): boolean { return this.ws.readyState === WebSocket.OPEN; }
  protected get streamBuffered(): number { return this.ws.bufferedAmount; }
  protected get datagramRoom(): boolean { return this.ws.bufferedAmount <= RELAY_MAX_BUFFERED; }
  protected sendFrame(f: Uint8Array): void { this.ws.send(f as Uint8Array<ArrayBuffer>); }

  close(): void {
    try { this.ws.close(1000, 'bye'); } catch { /* ignore */ }
    this.finish('closed');
  }
}

/** From the page's WebRTC connection to the engine. */
export type FromRtc =
  | { t: 'data'; frame: Uint8Array }
  | { t: 'buffered'; bytes: number }
  | { t: 'frame'; frame: VideoFrame }
  | { t: 'stats'; stats: RtcStats }
  | { t: 'closed'; reason: string };
/** From the engine to the page's WebRTC connection. */
export type ToRtc = { t: 'data'; frame: Uint8Array } | { t: 'close' };

/** What the browser reports about a WebRTC session. Counters run from its start. */
export interface RtcStats {
  packetsReceived: number;
  packetsLost: number;
  bytesReceived: number;
  framesReceived: number;
  framesDecoded: number;
  framesDropped: number;
  keyFramesDecoded: number;
  freezeCount: number;
  /** Time a frame waits in the browser's buffer, over the last second. */
  bufferMs: number | null;
}

/**
 * A WebRTC session as a Transport (ADR 0014). Browsers have WebRTC only on the
 * page's own thread, so the connection lives there (`rtc.ts`) and this end,
 * which may be in the worker, talks to it over a MessagePort. Video does not
 * pass here as datagrams: the browser receives and decodes it, and hands over
 * pictures.
 */
export class WebRtcTransport extends FramedTransport {
  readonly kind = 'p2p' as const;
  readonly label = 'webrtc';
  readonly maxDatagramSize = 1100;
  onPicture: ((f: VideoFrame) => void) | null = null;
  onStats: ((s: RtcStats) => void) | null = null;
  private live = true;
  private buffered = 0;

  constructor(private port: MessagePort) {
    super();
    port.onmessage = (ev: MessageEvent<FromRtc>) => {
      const m = ev.data;
      switch (m.t) {
        case 'data': this.onFrame(m.frame); break;
        case 'buffered': this.buffered = Math.max(0, this.buffered - m.bytes); break;
        case 'frame': if (this.live && this.onPicture) this.onPicture(m.frame); else m.frame.close(); break;
        case 'stats': this.onStats?.(m.stats); break;
        case 'closed': this.live = false; this.finish(m.reason); break;
      }
    };
  }

  protected get open(): boolean { return this.live; }
  protected get streamBuffered(): number { return this.buffered; }
  protected get datagramRoom(): boolean { return true; }
  protected sendFrame(frame: Uint8Array): void {
    if (frame[0] === RELAY_KIND_STREAM) this.buffered += frame.length;
    this.port.postMessage({ t: 'data', frame } satisfies ToRtc, [frame.buffer]);
  }

  close(): void {
    if (this.live) this.port.postMessage({ t: 'close' } satisfies ToRtc);
    this.live = false;
    this.finish('closed');
  }
}
