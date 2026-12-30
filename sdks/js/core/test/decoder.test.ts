// Copyright 2026 Anton Gravestam
// SPDX-License-Identifier: Apache-2.0
// One damaged frame must not freeze the picture for the rest of the session.
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { Decoder } from '../src/decoder.js';

/** As WebCodecs behaves: an error closes the decoder, and a closed one throws. */
class FakeDecoder {
  static all: FakeDecoder[] = [];
  state = 'unconfigured'; decodeQueueSize = 0; got: string[] = [];
  constructor(private cb: { error: (e: Error) => void }) { FakeDecoder.all.push(this); }
  configure() { this.state = 'configured'; }
  decode(c: { type: string }) { if (this.state !== 'configured') throw new Error('closed'); this.got.push(c.type); }
  close() { if (this.state === 'closed') throw new Error('closed'); this.state = 'closed'; }
  fail() { this.state = 'closed'; this.cb.error(new Error('Decoding error.')); }
}

beforeEach(() => {
  FakeDecoder.all = [];
  vi.spyOn(performance, 'now').mockReturnValue(10_000); // past the limit of one request per 250 ms
  vi.stubGlobal('VideoDecoder', FakeDecoder);
  vi.stubGlobal('EncodedVideoChunk', class { type: string; constructor(o: { type: string }) { this.type = o.type; } });
});
afterEach(() => { vi.unstubAllGlobals(); vi.restoreAllMocks(); });

it('starts a new decoder at the next keyframe after an error', () => {
  const need = vi.fn();
  const d = new Decoder({ codec: 'avc1.42001f', onFrame: () => {}, onError: () => {}, onNeedKeyframe: need });
  d.configure();
  const f = new Uint8Array(1);
  expect([d.decode(f, true, 0), d.decode(f, false, 1)]).toEqual([true, true]);
  FakeDecoder.all[0].fail();
  expect(need).toHaveBeenCalledTimes(1);
  expect(d.decode(f, false, 2)).toBe(false);
  expect(FakeDecoder.all).toHaveLength(1); // not before there is a keyframe to start from
  expect([d.decode(f, true, 3), d.decode(f, false, 4)]).toEqual([true, true]);
  expect(FakeDecoder.all[1].got).toEqual(['key', 'delta']);
  // Closed by us is closed: a late frame opens nothing.
  d.close();
  expect(d.decode(f, true, 5)).toBe(false);
  expect(FakeDecoder.all).toHaveLength(2);
});
