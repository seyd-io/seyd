// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
import { afterEach, beforeEach, expect, test, vi } from 'vitest';
import { SilenceWatch } from '../src/silence.js';

beforeEach(() => { vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'performance'] }); });
afterEach(() => { vi.useRealTimers(); });

test('a silence is told once, and so is its end', () => {
  const told: [number, boolean][] = [];
  const w = new SilenceWatch((id, silent) => told.push([id, silent]));
  w.start(new Map([[2, 500]]));
  for (let i = 0; i < 5; i++) { vi.advanceTimersByTime(400); w.heard(2); }
  w.heard(3); // has no deadline
  expect(told).toEqual([]);
  vi.advanceTimersByTime(5000);
  expect(told).toEqual([[2, true]]);
  w.heard(2); w.heard(2);
  expect(told).toEqual([[2, true], [2, false]]);
});

test('a channel that never said anything is silent too', () => {
  const told: boolean[] = [];
  new SilenceWatch((_, silent) => told.push(silent)).start(new Map([[2, 500]]));
  vi.advanceTimersByTime(600);
  expect(told).toEqual([true]);
});

test('nothing is told between two connections, and a return is told after the next', () => {
  const told: boolean[] = [];
  const w = new SilenceWatch((_, silent) => told.push(silent));
  const limits = new Map([[2, 500]]);
  w.start(limits); w.stop();
  vi.advanceTimersByTime(5000);
  expect(told).toEqual([]);
  w.start(limits); vi.advanceTimersByTime(600);
  w.stop(); w.start(limits); vi.advanceTimersByTime(600);
  expect(told).toEqual([true]);
  w.heard(2);
  expect(told).toEqual([true, false]);
});

test('a page that stood still first takes in what was waiting', () => {
  const told: boolean[] = [];
  const now = vi.spyOn(performance, 'now').mockReturnValue(0);
  const w = new SilenceWatch((_, silent) => told.push(silent));
  w.start(new Map([[2, 500]]));
  now.mockReturnValue(3000); // the timer comes two and a half seconds late
  vi.advanceTimersByTime(500);
  w.heard(2);
  vi.advanceTimersByTime(100);
  expect(told).toEqual([]);
});
