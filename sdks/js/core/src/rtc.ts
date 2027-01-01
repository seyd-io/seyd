// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
// The page's half of a WebRTC session (ADR 0014). Browsers offer WebRTC only on
// the main thread, so the connection lives here and the engine, which may be in
// a worker, gets its data, its decoded pictures and its statistics over a
// MessagePort (`WebRtcTransport`).
import { FromRtc, RELAY_KIND_CONTROL, RELAY_KIND_DATAGRAM, RELAY_KIND_STREAM, RtcStats, ToRtc } from './transport.js';

/** The robot asks the same servers for its own public address. */
export const DEFAULT_ICE_SERVERS: RTCIceServer[] = [{ urls: ['stun:stun.l.google.com:19302', 'stun:stun.cloudflare.com:3478'] }];

/** Addresses found later than this are left out; most arrive within 100 ms. */
const GATHER_MS = 1000;
const CONNECT_MS = 12000;
/** Matches the robot, which gives up on a lost path after 10 s. */
const LOST_MS = 10000;
/** The largest datagram backlog before commands are dropped rather than queued. */
const DATAGRAM_BUFFERED = 16 * 1024;

export interface RtcOptions {
  iceServers?: RTCIceServer[];
  /** How long the browser should hold a frame, in ms. 0 asks for the least it can. */
  bufferMs?: number;
  /** Give up when not connected after this long. */
  timeoutMs?: number;
}

/** MediaStreamTrackProcessor: Chrome and Edge. Hands over each picture as it is decoded. */
interface TrackProcessor { readable: ReadableStream<VideoFrame> }
type TrackProcessorCtor = new (o: { track: MediaStreamTrack }) => TrackProcessor;

export function rtcSupported(): boolean { return typeof RTCPeerConnection !== 'undefined'; }

/**
 * Connect to a robot. `exchange` carries the offer to it and returns its
 * answer. Resolves with the port for a `WebRtcTransport` once data can flow.
 */
export async function openRtc(exchange: (sdp: string) => Promise<string>, o: RtcOptions = {}): Promise<MessagePort> {
  const pc = new RTCPeerConnection({ iceServers: o.iceServers ?? DEFAULT_ICE_SERVERS });
  const { port1: port, port2: engine } = new MessageChannel();
  const post = (m: FromRtc, transfer: Transferable[] = []): void => port.postMessage(m, transfer);
  let over = false;
  let stopVideo: () => void = () => {};
  let statsTimer: ReturnType<typeof setInterval> | undefined;
  let lost: ReturnType<typeof setTimeout> | undefined;
  let failed: (e: Error) => void = () => {};
  const end = (reason: string): void => {
    if (over) return;
    over = true;
    clearInterval(statsTimer);
    clearTimeout(lost);
    stopVideo();
    pc.close();
    post({ t: 'closed', reason });
    failed(new Error(reason));
  };

  const dg = pc.createDataChannel('datagrams', { ordered: false, maxRetransmits: 0 });
  const ctl = pc.createDataChannel('control');
  const streams = pc.createDataChannel('streams');
  const kinds: [RTCDataChannel, number][] = [[dg, RELAY_KIND_DATAGRAM], [ctl, RELAY_KIND_CONTROL], [streams, RELAY_KIND_STREAM]];
  for (const [dc, kind] of kinds) {
    dc.binaryType = 'arraybuffer';
    dc.onmessage = (ev) => {
      const data = new Uint8Array(ev.data as ArrayBuffer);
      const frame = new Uint8Array(data.length + 1);
      frame[0] = kind;
      frame.set(data, 1);
      post({ t: 'data', frame }, [frame.buffer]);
    };
  }
  ctl.onclose = () => end('robot closed');

  // What the browser still holds of the streams, so that the engine waits.
  const inBrowser: number[] = [];
  const settle = (): void => {
    let held = inBrowser.reduce((a, b) => a + b, 0);
    let bytes = 0;
    while (inBrowser.length && held - inBrowser[0] >= streams.bufferedAmount) { held -= inBrowser[0]; bytes += inBrowser.shift()!; }
    if (bytes) post({ t: 'buffered', bytes });
  };
  streams.bufferedAmountLowThreshold = 16 * 1024;
  streams.onbufferedamountlow = settle;

  port.onmessage = (ev: MessageEvent<ToRtc>) => {
    const m = ev.data;
    if (m.t === 'close') { end('closed'); return; }
    const payload = m.frame.subarray(1) as Uint8Array<ArrayBuffer>;
    try {
      if (m.frame[0] === RELAY_KIND_DATAGRAM) { if (dg.bufferedAmount < DATAGRAM_BUFFERED) dg.send(payload); }
      else if (m.frame[0] === RELAY_KIND_CONTROL) ctl.send(payload);
      else { inBrowser.push(m.frame.length); streams.send(payload); settle(); }
    } catch { /* closing */ }
  };

  const { receiver } = pc.addTransceiver('video', { direction: 'recvonly' });
  if ('jitterBufferTarget' in receiver) receiver.jitterBufferTarget = o.bufferMs ?? 0;
  pc.ontrack = (e) => { stopVideo = pictures(e.track, (frame) => post({ t: 'frame', frame }, [frame])); };
  pc.onconnectionstatechange = () => {
    clearTimeout(lost);
    if (pc.connectionState === 'failed') end('no path to the robot');
    else if (pc.connectionState === 'disconnected') lost = setTimeout(() => end('path lost'), LOST_MS);
  };

  try {
    await pc.setLocalDescription();
    if (pc.iceGatheringState !== 'complete') {
      await new Promise<void>((resolve) => {
        const t = setTimeout(resolve, GATHER_MS);
        pc.addEventListener('icegatheringstatechange', () => { if (pc.iceGatheringState === 'complete') { clearTimeout(t); resolve(); } });
      });
    }
    const open = Promise.all(kinds.map(([dc]) => new Promise<void>((r) => { dc.onopen = () => r(); })));
    const gone = new Promise<never>((_, reject) => { failed = reject; });
    const late = setTimeout(() => end('no path to the robot'), o.timeoutMs ?? CONNECT_MS);
    gone.catch(() => { /* reported through the race, or already connected */ });
    const connected = async (): Promise<void> => {
      await pc.setRemoteDescription({ type: 'answer', sdp: await exchange(pc.localDescription!.sdp) });
      await open;
    };
    try { await Promise.race([connected(), gone]); } finally { clearTimeout(late); }
  } catch (e) {
    end('failed');
    engine.close();
    throw e;
  }

  let last: { emitted: number; delay: number } | null = null;
  statsTimer = setInterval(() => {
    void pc.getStats().then((report) => {
      report.forEach((r) => {
        if (r.type !== 'inbound-rtp' || r.kind !== 'video') return;
        const emitted = r.jitterBufferEmittedCount ?? 0, delay = r.jitterBufferDelay ?? 0;
        const n = last ? emitted - last.emitted : 0;
        const stats: RtcStats = {
          packetsReceived: r.packetsReceived ?? 0, packetsLost: Math.max(0, r.packetsLost ?? 0), bytesReceived: r.bytesReceived ?? 0,
          framesReceived: r.framesReceived ?? 0, framesDecoded: r.framesDecoded ?? 0, framesDropped: r.framesDropped ?? 0,
          keyFramesDecoded: r.keyFramesDecoded ?? 0, freezeCount: r.freezeCount ?? 0,
          bufferMs: n > 0 ? ((delay - last!.delay) / n) * 1000 : null,
        };
        last = { emitted, delay };
        post({ t: 'stats', stats });
      });
    });
  }, 1000);
  return engine;
}

/** Every picture of a track as a VideoFrame, as early as the browser allows. */
function pictures(track: MediaStreamTrack, take: (f: VideoFrame) => void): () => void {
  let stopped = false;
  const Processor = (globalThis as { MediaStreamTrackProcessor?: TrackProcessorCtor }).MediaStreamTrackProcessor;
  if (Processor) {
    const reader = new Processor({ track }).readable.getReader();
    void (async () => {
      for (;;) {
        const { value, done } = await reader.read();
        if (done) return;
        if (stopped) { value.close(); return; }
        take(value);
      }
    })().catch(() => { /* track ended */ });
    return () => { stopped = true; void reader.cancel().catch(() => { /* ended */ }); };
  }
  // Elsewhere a video element decodes, and says when it has a new picture.
  const v = document.createElement('video');
  v.muted = true;
  v.playsInline = true;
  v.srcObject = new MediaStream([track]);
  void v.play().catch(() => { /* starts with the first picture */ });
  const next = (): void => {
    v.requestVideoFrameCallback(() => {
      if (stopped) return;
      take(new VideoFrame(v, { timestamp: Math.round(performance.now() * 1000) }));
      next();
    });
  };
  next();
  return () => { stopped = true; v.srcObject = null; };
}
