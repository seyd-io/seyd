// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
// Leaving the page must free the robot's driver slot, and coming back must work.
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { SeydSession } from '../src/session.js';

class FakeSocket {
  static OPEN = 1;
  static all: FakeSocket[] = [];
  readyState = 1;
  sent: Array<{ type: string; [k: string]: unknown }> = [];
  onopen?: () => void; onmessage?: (e: { data: string }) => void; onclose?: (e: { code: number; reason: string }) => void;
  constructor() { FakeSocket.all.push(this); }
  send(s: string) { this.sent.push(JSON.parse(s)); }
  close() { this.readyState = 3; }
  receive(m: object) { this.onmessage?.({ data: JSON.stringify(m) }); }
  types() { return this.sent.map((m) => m.type); }
}

class FakeWorker {
  posted: Array<{ t: string }> = [];
  onmessage?: (e: { data: unknown }) => void;
  postMessage(m: { t: string }) { this.posted.push(m); }
  terminate() {}
  engine(ev: object) { this.onmessage?.({ data: ev }); }
}

let page: EventTarget;
beforeEach(() => {
  vi.useFakeTimers();
  FakeSocket.all = [];
  page = new EventTarget();
  vi.stubGlobal('window', page);
  vi.stubGlobal('WebSocket', FakeSocket);
});
afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

const offer = (id: string) => ({ type: 'offer', session_id: id, role: 'driver', candidates: [], channels: [] });

function driving() {
  const worker = new FakeWorker();
  const session = new SeydSession({ signalUrl: 'ws://x/ws', host: 'worker', worker: worker as unknown as Worker });
  void session.connect('r1');
  const ws = FakeSocket.all[0];
  ws.onopen!(); ws.receive({ type: 'auth-ok' }); ws.receive(offer('s1'));
  worker.engine({ t: 'state', state: 'connecting' });
  worker.engine({ t: 'state', state: 'connected' });
  expect(session.state).toBe('connected');
  return { worker, session, ws };
}

it('leaving the page ends the session at the cloud and in the engine', () => {
  const { worker, session, ws } = driving();
  page.dispatchEvent(new Event('pagehide'));
  expect(ws.sent.at(-1)).toEqual({ type: 'abort', session_id: 's1' });
  expect(ws.readyState).toBe(3);
  expect(worker.posted.at(-1)).toEqual({ t: 'disconnect' });
  expect([session.state, session.role, session.sessionId]).toEqual(['idle', null, null]);
  // Nothing brings it back while the page is hidden.
  worker.engine({ t: 'p2p-failed', failure: { reason: 'handshake-timeout', natReport: null, candidates: [] } });
  vi.advanceTimersByTime(60_000);
  expect(session.state).toBe('idle');
  expect(FakeSocket.all).toHaveLength(1);
});

it('coming back starts a new session, and news of the old one is ignored', () => {
  const { worker, session } = driving();
  const failed = vi.fn();
  session.on('p2p-failed', failed);
  page.dispatchEvent(new Event('pagehide'));
  page.dispatchEvent(new Event('pageshow'));
  worker.engine({ t: 'p2p-failed', failure: { reason: 'handshake-timeout', natReport: null, candidates: [] } });
  expect(failed).not.toHaveBeenCalled();
  const ws = FakeSocket.all[1];
  ws.onopen!(); ws.receive({ type: 'auth-ok' });
  expect(ws.types()).toEqual(['auth', 'connect']);
  ws.receive(offer('s2'));
  worker.engine({ t: 'state', state: 'connecting' });
  worker.engine({ t: 'state', state: 'connected' });
  expect([session.state, session.sessionId]).toEqual(['connected', 's2']);
});

it('leaving during a signaling reconnect or a retry leaves nothing running', () => {
  const a = driving();
  a.ws.readyState = 3;
  a.ws.onclose!({ code: 1006, reason: '' });       // reconnect scheduled
  page.dispatchEvent(new Event('pagehide'));
  page.dispatchEvent(new Event('pageshow'));
  const ws = FakeSocket.all[1];
  ws.onopen!(); ws.receive({ type: 'auth-ok' });
  vi.advanceTimersByTime(60_000);
  expect(FakeSocket.all).toHaveLength(2);          // the resume's, not a second one
});

it('the first pageshow of a normal load, and a closed session, do nothing', () => {
  const { session, worker } = driving();
  page.dispatchEvent(new Event('pageshow'));
  expect(session.state).toBe('connected');
  session.close();
  const n = worker.posted.length;
  page.dispatchEvent(new Event('pagehide'));
  page.dispatchEvent(new Event('pageshow'));
  expect(session.state).toBe('closed');
  expect(worker.posted).toHaveLength(n);
  expect(FakeSocket.all).toHaveLength(1);
});

it('a session the robot ended is over, says why, and does not come back by itself', () => {
  const { worker, session, ws } = driving();
  const ended = vi.fn(), states = vi.fn();
  session.on('ended', ended); session.on('state', states);
  worker.engine({ t: 'ended', reason: 'time-limit' });
  expect(ended).toHaveBeenCalledExactlyOnceWith({ reason: 'time-limit' });
  expect(states).toHaveBeenLastCalledWith({ state: 'closed', detail: 'ended-by-robot' });
  expect(ws.sent.at(-1)).toEqual({ type: 'abort', session_id: 's1' });
  expect(worker.posted.at(-1)).toEqual({ t: 'close' });
  worker.engine({ t: 'state', state: 'closed' });
  vi.advanceTimersByTime(60_000);
  expect(session.state).toBe('closed');
  expect(FakeSocket.all).toHaveLength(1);
});

class FakeDocument extends EventTarget { hidden = false; }
/** The page is put away for `ms`, during which nothing in it runs, and comes back. */
function sleep(doc: FakeDocument, ms: number) {
  doc.hidden = true; doc.dispatchEvent(new Event('visibilitychange'));
  vi.setSystemTime(Date.now() + ms);
  doc.hidden = false; doc.dispatchEvent(new Event('visibilitychange'));
}

async function withFreshTokens() {
  const doc = new FakeDocument();
  vi.stubGlobal('document', doc);
  const worker = new FakeWorker();
  let n = 0;
  const session = new SeydSession({ signalUrl: 'ws://x/ws', host: 'worker', worker: worker as unknown as Worker, getToken: async () => `t${++n}` });
  const failed = vi.fn();
  session.on('p2p-failed', failed);
  void session.connect('r1');
  /** The cloud's side of the newest socket. */
  const accept = async (id: string) => {
    await vi.advanceTimersByTimeAsync(0);
    const ws = FakeSocket.all.at(-1)!;
    ws.onopen!(); ws.receive({ type: 'auth-ok' }); ws.receive({ ...offer(id), resume: `key-${id}` });
    worker.engine({ t: 'state', state: 'connecting' }); worker.engine({ t: 'state', state: 'connected' });
    return ws;
  };
  const ws = await accept('s1');
  expect(session.state).toBe('connected');
  return { doc, worker, session, ws, failed, accept };
}

it('a phone that slept for an hour reconnects at once, with a new token and its own place', async () => {
  const { doc, worker, session, failed, accept } = await withFreshTokens();
  sleep(doc, 3_600_000);
  expect(session.state).toBe('signaling');
  // What the frozen connection still had to say comes late, and is not news.
  worker.engine({ t: 'p2p-failed', failure: { reason: 'handshake-timeout', natReport: null, candidates: [] } });
  const ws = await accept('s2');
  expect(ws.sent.slice(0, 2)).toMatchObject([{ type: 'auth', token: 't2' }, { type: 'connect', resume: 'key-s1' }]);
  expect(worker.posted.at(-1)).toMatchObject({ t: 'connect', token: 't2' });
  expect([session.state, session.sessionId]).toEqual(['connected', 's2']);
  expect(failed).not.toHaveBeenCalled();
});

it('a glance at another app leaves a live session alone', async () => {
  const { doc, session } = await withFreshTokens();
  sleep(doc, 4_000);
  expect([session.state, session.sessionId]).toEqual(['connected', 's1']);
});

it('a session that worked and drops is tried again before it is called a failure', async () => {
  const { worker, session, failed, accept } = await withFreshTokens();
  const drop = () => worker.engine({ t: 'p2p-failed', failure: { reason: 'handshake-timeout', natReport: null, candidates: [] } });
  await vi.advanceTimersByTimeAsync(6_000);
  drop();
  expect([session.state, failed.mock.calls.length]).toEqual(['signaling', 0]);
  await accept('s2');
  drop();   // at once: this one never worked
  expect([session.state, failed.mock.calls.length]).toEqual(['p2p-failed', 1]);
});

it('signaling that refuses a token does not touch the session that is running', async () => {
  const { session, ws, failed } = await withFreshTokens();
  ws.receive({ type: 'denied', reason: 'token-rejected' });
  expect(session.state).toBe('connected');
  expect(failed).not.toHaveBeenCalled();
});

it('does not wait forever for a connection made on a network that is gone', async () => {
  const { doc, session, accept } = await withFreshTokens();
  sleep(doc, 60_000);
  await vi.advanceTimersByTimeAsync(0);
  const hanging = FakeSocket.all.length;
  await vi.advanceTimersByTimeAsync(9_500);
  expect(FakeSocket.all.length).toBe(hanging + 1);
  await accept('s2');
  expect(session.state).toBe('connected');
});

it('with a fixed token it asks on the open socket first, and opens another if nobody answers', () => {
  const { worker, session, ws } = driving();
  vi.advanceTimersByTime(6_000);
  worker.engine({ t: 'p2p-failed', failure: { reason: 'handshake-timeout', natReport: null, candidates: [] } });
  expect([session.state, FakeSocket.all.length]).toEqual(['waiting-robot', 1]);
  expect(ws.types().slice(-2)).toEqual(['abort', 'connect']);
  vi.advanceTimersByTime(3_000);
  expect(FakeSocket.all).toHaveLength(2);
});
