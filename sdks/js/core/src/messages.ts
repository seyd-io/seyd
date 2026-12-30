// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
// Messages on one-way streams (ADR 0013): the framing, the queue of commands
// on an `every` channel, the newest large one on a `latest` channel, and the
// reader for what the robot sends.
// Layout: docs/protocol/chunks.md, "Messages on streams"; the robot's side is
// packages/seyd-core/src/messages.rs.
import { ChannelInfo } from './types.js';

export const STREAM_VERSION = 1;
export const MESSAGE_HEADER = 12;
/** The size limit of a message on a channel that announces none. */
export const DEFAULT_MAX_MESSAGE_BYTES = 1024 * 1024;
const MIN_QUEUE_BYTES = 4 * 1024 * 1024;

/** The largest message sent as a datagram when a stream could take it; as on the robot. */
export const MAX_IN_DATAGRAM = 1350;

/** Whether `seq` is newer on a `latest` channel, by the 16 bits a datagram carries. */
export function newer(last: number | undefined, seq: number): boolean {
  if (last === undefined) return true;
  const d = (seq - last) & 0xffff;
  return d !== 0 && d < 0x8000;
}

export function messageLimit(ch: ChannelInfo): number {
  return ch.max_message_bytes || DEFAULT_MAX_MESSAGE_BYTES;
}

/** What an `every` channel may hold unsent; more is refused by `send`. */
export function queueLimit(ch: ChannelInfo): number {
  return Math.max(MIN_QUEUE_BYTES, 2 * (messageLimit(ch) + MESSAGE_HEADER));
}

export function encodeStreamMessage(seq: number, sendTsUs: number, payload: Uint8Array): Uint8Array {
  const out = new Uint8Array(MESSAGE_HEADER + payload.length);
  const v = new DataView(out.buffer);
  v.setUint32(0, seq);
  v.setUint32(4, sendTsUs >>> 0);
  v.setUint32(8, payload.length);
  out.set(payload, MESSAGE_HEADER);
  return out;
}

/** Writes the commands of one `every` channel, in order, for one session. */
export class Outbox {
  private waiting: Uint8Array[] = [];
  private writing = false;
  private stream: WritableStreamDefaultWriter<Uint8Array> | null = null;
  private seq = 0;
  private stopped = false;

  constructor(
    private channelId: number,
    private open: () => Promise<WritableStream<Uint8Array>>,
    private o: { now: () => number; onSettled: (bytes: number) => void; onLost: (missed: number) => void },
  ) {}

  push(payload: Uint8Array): void {
    this.waiting.push(encodeStreamMessage(++this.seq, this.o.now(), payload));
    if (!this.writing) void this.drain();
  }

  private async drain(): Promise<void> {
    this.writing = true;
    while (this.waiting.length && !this.stopped) {
      const m = this.waiting[0];
      try {
        if (!this.stream) {
          const s = (await this.open()).getWriter();
          s.closed.catch(() => { /* seen by the write */ });
          this.stream = s;
          await s.write(new Uint8Array([STREAM_VERSION, this.channelId]));
        }
        await this.stream.write(m);
      } catch {
        // The robot refused the stream or the session is ending. What was
        // queued is lost; a later command starts a new stream.
        this.stream = null;
        if (!this.stopped) this.lose();
        break;
      }
      if (this.stopped) break;
      this.waiting.shift();
      this.o.onSettled(m.length);
    }
    this.writing = false;
  }

  private lose(): void {
    const lost = this.waiting;
    this.waiting = [];
    if (!lost.length) return;
    this.o.onSettled(lost.reduce((n, m) => n + m.length, 0));
    this.o.onLost(lost.length);
  }

  /** The session is over: report what never left. */
  stop(): void {
    if (this.stopped) return;
    this.stopped = true;
    this.lose();
  }
}

/**
 * Sends the commands of one `latest` channel that are too large for a datagram.
 * Holds the newest only; the one being sent is allowed to finish, or a page
 * that sends faster than the link would never get one through.
 */
export class Slot {
  private waiting: Uint8Array | null = null;
  private stream: WritableStreamDefaultWriter<Uint8Array> | null = null;
  private busy = false;

  constructor(private channelId: number, private open: () => Promise<WritableStream<Uint8Array>>) {}

  put(message: Uint8Array): void {
    this.waiting = message;
    if (!this.busy) void this.drain();
  }

  /** A newer one went as a datagram, or the session is over. */
  supersede(): void {
    this.waiting = null;
    this.stream?.abort().catch(() => { /* already over */ });
  }

  private async drain(): Promise<void> {
    this.busy = true;
    while (this.waiting) {
      try {
        const w = (await this.open()).getWriter();
        w.closed.catch(() => { /* seen by the write */ });
        const m: Uint8Array | null = this.waiting; // what is newest now that there is a stream
        this.waiting = null;
        if (!m) { await w.abort(); continue; }
        this.stream = w;
        await w.write(new Uint8Array([STREAM_VERSION, this.channelId]));
        await w.write(m);
        w.close().catch(() => { /* the session ended */ });
      } catch {
        // Superseded, refused, or the session is ending. Never retried.
        if (!this.stream) this.waiting = null;
      }
      this.stream = null;
    }
    this.busy = false;
  }
}

/** Reads exact lengths from a byte stream. */
class ByteReader {
  private chunk: Uint8Array = new Uint8Array(0);
  constructor(private r: ReadableStreamDefaultReader<Uint8Array>) {}

  /** Exactly `n` bytes, or null when the stream ends first. */
  async take(n: number): Promise<Uint8Array | null> {
    const out = new Uint8Array(n);
    let have = 0;
    while (have < n) {
      if (!this.chunk.length) {
        const { value, done } = await this.r.read();
        if (done) return null;
        this.chunk = value;
        continue;
      }
      const part = this.chunk.subarray(0, n - have);
      out.set(part, have);
      have += part.length;
      this.chunk = this.chunk.subarray(part.length);
    }
    return out;
  }
}

export interface StreamMessage { seq: number; sendTs: number; payload: Uint8Array }

/**
 * Read one stream from the robot. `accept` is asked once, with the channel id,
 * for the size limit, or null to refuse the stream. Resolves when it ends.
 */
export async function readMessages(
  stream: ReadableStream<Uint8Array>,
  accept: (channelId: number) => number | null,
  onMessage: (channelId: number, m: StreamMessage) => void,
): Promise<void> {
  const reader = stream.getReader();
  const bytes = new ByteReader(reader);
  try {
    const head = await bytes.take(2);
    if (!head) return;
    const limit = head[0] === STREAM_VERSION ? accept(head[1]) : null;
    while (limit !== null) {
      const h = await bytes.take(MESSAGE_HEADER);
      if (!h) return;
      const v = new DataView(h.buffer);
      const length = v.getUint32(8);
      if (length > limit) break; // before anything of that size is allocated
      const payload = await bytes.take(length);
      if (!payload) return;
      onMessage(head[1], { seq: v.getUint32(0), sendTs: v.getUint32(4), payload });
    }
    await reader.cancel();
  } catch { /* reset, or the session ended */ }
}
