// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
// Messages that must arrive (ADR 0013): framing, the queue, the relay's streams
// and what `send` refuses.
import { afterEach, expect, it, vi } from 'vitest';
import { encodeStreamMessage, newer, Outbox, readMessages, Slot, StreamMessage } from '../src/messages.js';
import { SeydSession } from '../src/session.js';
import { RelayTransport, WebRtcTransport } from '../src/transport.js';

afterEach(() => { vi.unstubAllGlobals(); });

const text = (s: string) => new TextEncoder().encode(s);
const cat = (...a: Uint8Array[]) => new Uint8Array(a.flatMap((x) => [...x]));
const source = (...chunks: Uint8Array[]) => new ReadableStream<Uint8Array>({
  start(c) { chunks.forEach((x) => c.enqueue(x)); c.close(); },
});
async function collect(s: ReadableStream<Uint8Array>, limit: number | null = 100) {
  const got: StreamMessage[] = [];
  await readMessages(s, () => limit, (_, m) => got.push(m));
  return got.map((m) => [m.seq, new TextDecoder().decode(m.payload)]);
}

it('reads messages however the bytes are split', async () => {
  const all = cat(new Uint8Array([1, 4]), encodeStreamMessage(1, 9, text('one')), encodeStreamMessage(2, 9, text('')), encodeStreamMessage(3, 9, text('three')));
  const want = [[1, 'one'], [2, ''], [3, 'three']];
  expect(await collect(source(all))).toEqual(want);
  expect(await collect(source(...[...all].map((b) => new Uint8Array([b]))))).toEqual(want);
  expect(await collect(source(all.subarray(0, all.length - 1)))).toEqual(want.slice(0, 2));
});

it('refuses a message over the limit, an unknown version and a refused channel', async () => {
  const m = encodeStreamMessage(1, 0, text('12345'));
  expect(await collect(source(new Uint8Array([1, 4]), m), 4)).toEqual([]);
  expect(await collect(source(new Uint8Array([2, 4]), m))).toEqual([]);
  expect(await collect(source(new Uint8Array([1, 4]), m), null)).toEqual([]);
});

it('writes in order on one stream and reports what never left', async () => {
  const written: Uint8Array[] = [];
  let release = () => {};
  let opened = 0;
  let settled = 0;
  const lost: number[] = [];
  const o = new Outbox(5, async () => {
    opened++;
    return new WritableStream<Uint8Array>({
      write: (d) => { written.push(d); if (written.length === 3) return new Promise<void>((r) => { release = r; }); },
    });
  }, { now: () => 0, onSettled: (n) => { settled += n; }, onLost: (n) => lost.push(n) });
  o.push(text('a')); o.push(text('b')); o.push(text('c'));
  await vi.waitFor(() => expect(written).toHaveLength(3));
  expect(cat(...written)).toEqual(cat(new Uint8Array([1, 5]), encodeStreamMessage(1, 0, text('a')), encodeStreamMessage(2, 0, text('b'))));
  o.stop();
  release();
  await new Promise((r) => setTimeout(r, 5));
  expect([opened, lost, settled]).toEqual([1, [2], 3 * 13]);
  expect(written).toHaveLength(3);
});

it('goes on with a new stream after a refused one, numbered on', async () => {
  const second: Uint8Array[] = [];
  let n = 0;
  const lost: number[] = [];
  const o = new Outbox(5, async () => (n++ === 0
    ? new WritableStream<Uint8Array>({ write: () => { throw new Error('stopped'); } })
    : new WritableStream<Uint8Array>({ write: (d) => { second.push(d); } })),
  { now: () => 0, onSettled: () => {}, onLost: (k) => lost.push(k) });
  o.push(text('a'));
  await vi.waitFor(() => expect(lost).toEqual([1]));
  o.push(text('b'));
  await vi.waitFor(() => expect(second).toHaveLength(2));
  expect(second[1]).toEqual(encodeStreamMessage(2, 0, text('b')));
});

it('a large message on a latest channel finishes, and only the newest of the rest follows', async () => {
  const streams: { got: Uint8Array[]; end: string }[] = [];
  let release = () => {};
  const s = new Slot(6, async () => {
    const x = { got: [] as Uint8Array[], end: 'open' };
    streams.push(x);
    return new WritableStream<Uint8Array>({
      write: (d) => { x.got.push(d); if (d.length > 2) return new Promise<void>((r) => { release = r; }); },
      close: () => { x.end = 'closed'; }, abort: () => { x.end = 'reset'; },
    });
  });
  const m = (n: number) => encodeStreamMessage(n, 0, text(`m${n}`));
  s.put(m(1));
  await vi.waitFor(() => expect(streams[0]?.got).toHaveLength(2));
  s.put(m(2)); s.put(m(3));
  release();
  await vi.waitFor(() => expect(streams[1]?.got).toHaveLength(2));
  expect([streams[0].end, streams[0].got[1], streams[1].got[1]]).toEqual(['closed', m(1), m(3)]);
  s.supersede();
  release();
  await vi.waitFor(() => expect(streams[1].end).toBe('reset'));
  s.put(m(5));
  await vi.waitFor(() => expect(streams[2]?.got[1]).toEqual(m(5)));
});

it('knows newer from older across the 16-bit wrap', () => {
  expect([newer(undefined, 0), newer(65535, 0), newer(65535, 65536), newer(1, 2)]).toEqual([true, true, true, true]);
  expect([newer(7, 7), newer(0, 65535), newer(65536, 65535)]).toEqual([false, false, false]);
});

class RelaySocket {
  static OPEN = 1;
  static last: RelaySocket;
  readyState = 1; bufferedAmount = 0; sent: Uint8Array[] = [];
  onopen?: () => void; onmessage?: (e: { data: unknown }) => void; onclose?: (e: object) => void;
  constructor() { RelaySocket.last = this; }
  send(d: Uint8Array | string) { if (typeof d !== 'string') this.sent.push(d); }
  close() { this.readyState = 3; }
  bytes(...b: number[]) { this.onmessage!({ data: new Uint8Array(b).buffer }); }
}
async function relay() {
  vi.stubGlobal('WebSocket', RelaySocket);
  const p = RelayTransport.connect('ws://x', 's', 't');
  const ws = RelaySocket.last;
  ws.onmessage!({ data: '{"type":"relay-attached"}' });
  return { t: await p, ws };
}

it('the relay carries streams in, tells an end from a reset, and ignores a stream it cancelled', async () => {
  const { t, ws } = await relay();
  ws.bytes(3, 0, 0, 0, 1, 0); ws.bytes(3, 0, 0, 0, 1, 0, 7); ws.bytes(3, 0, 0, 0, 2, 0, 8);
  ws.bytes(3, 0, 0, 0, 1, 1); ws.bytes(3, 0, 0, 0, 2, 2); ws.bytes(3, 0, 0, 0, 3, 0);
  const streams = t.streams.getReader();
  const next = async () => (await streams.read()).value!.getReader();
  const one = await next();
  expect([(await one.read()).value, (await one.read()).done]).toEqual([new Uint8Array([7]), true]);
  await expect((await next()).read()).rejects.toThrow();
  await (await next()).cancel();
  ws.bytes(3, 0, 0, 0, 3, 0, 9);
  ws.bytes(3, 0, 0, 0, 4, 0, 1);
  expect((await (await next()).read()).value).toEqual(new Uint8Array([1]));
});

it('the relay cuts what it sends into pieces and waits for the socket', async () => {
  const { t, ws } = await relay();
  const w = (await t.openStream()).getWriter();
  ws.bufferedAmount = 1 << 20;
  const done = w.write(new Uint8Array(40_000));
  await new Promise((r) => setTimeout(r, 20));
  expect(ws.sent.map((f) => f.length)).toEqual([6]);
  ws.bufferedAmount = 0;
  await done;
  expect(ws.sent.map((f) => f.length - 6)).toEqual([0, 16384, 16384, 7232]);
});

it('WebRTC carries the same frames over a port, waits for the browser, and hands over pictures', async () => {
  type Msg = { t: string; frame?: unknown; bytes?: number; reason?: string };
  const port = { sent: [] as Msg[], onmessage: (_: { data: Msg }) => {}, postMessage(m: Msg) { this.sent.push(m); } };
  const t = new WebRtcTransport(port as unknown as MessagePort);
  const say = (data: Msg) => port.onmessage({ data });
  const sizes = () => port.sent.map((m) => (m.frame as Uint8Array).length);
  const w = (await t.openStream()).getWriter();
  const done = w.write(new Uint8Array(200_000));
  await new Promise((r) => setTimeout(r, 20));
  const held = sizes().reduce((a, b) => a + b, 0);
  expect(held).toBeLessThan(200_000);
  for (let i = 0; i < 20; i++) { say({ t: 'buffered', bytes: 1 << 20 }); await new Promise((r) => setTimeout(r, 10)); }
  await done;
  expect(sizes().reduce((a, b) => a + b - 6, 0)).toBe(200_000);

  let closed = 0, shown = 0;
  const picture = { close: () => { closed++; } };
  say({ t: 'frame', frame: picture }); // nobody shows it yet, so it is freed
  t.onPicture = () => { shown++; };
  say({ t: 'frame', frame: picture });
  t.close();
  say({ t: 'frame', frame: picture });
  expect([shown, closed]).toEqual([1, 2]);
  expect(port.sent.at(-1)).toEqual({ t: 'close' });
});

class Page { posted: { t: string }[] = []; onmessage?: (e: { data: unknown }) => void; postMessage(m: { t: string }) { this.posted.push(m); } terminate() {} }

it('send says no instead of losing a message', () => {
  const worker = new Page();
  const s = new SeydSession({ signalUrl: 'ws://x', host: 'worker', worker: worker as unknown as Worker });
  const engine = (data: object) => worker.onmessage!({ data });
  const channels = [
    { id: 1, kind: 'command', name: 'drive', codec: 'json', delivery: 'latest' },
    { id: 2, kind: 'command', name: 'mode', codec: 'json', delivery: 'every' },
    { id: 3, kind: 'command', name: 'tiny', codec: 'json', delivery: 'every', max_message_bytes: 4 },
    { id: 4, kind: 'command', name: 'old', codec: 'json' },
  ];
  const welcome = (role: string) => {
    engine({ t: 'datagram-limit', bytes: 1000 });
    engine({ t: 'welcome', sessionId: 's', role, channels, qos: {}, pathLabel: 'host', transport: 'p2p' });
    engine({ t: 'state', state: 'connected' });
  };
  welcome('driver');
  expect([s.send('drive', new Uint8Array(1 << 20)), s.send('drive', new Uint8Array((1 << 20) + 1))]).toEqual([true, false]);
  // An older robot declares no delivery and takes datagrams only.
  expect([s.send('old', new Uint8Array(1000)), s.send('old', new Uint8Array(1001))]).toEqual([true, false]);
  expect([s.send('tiny', 'four'), s.send('tiny', 'fives')]).toEqual([true, false]);
  const mb = () => new Uint8Array(1024 * 1024 - 12);
  expect([1, 2, 3, 4, 5].map(() => s.send('mode', mb()))).toEqual([true, true, true, true, false]);
  engine({ t: 'message-settled', channelId: 2, bytes: 1024 * 1024 });
  expect([s.send('mode', mb()), s.send('mode', mb())]).toEqual([true, false]);

  const gaps = vi.fn();
  s.on('message-gap', gaps);
  engine({ t: 'message-gap', channelId: 2, missed: 4, reason: 'not-sent' });
  expect(gaps).toHaveBeenCalledWith({ channel: channels[1], missed: 4, reason: 'not-sent' });
  // A new session starts with an empty queue, and an observer has no say.
  welcome('driver');
  expect(s.send('mode', mb())).toBe(true);
  welcome('observer');
  expect(s.send('mode', 'x')).toBe(false);
  s.close();
});
