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
