# Datagram framing: chunks, blocks, frames, channels

Header layout is ADR 0001 (`packages/seyd-wire/src/v2.rs`). This document is
the semantics on top of it.

## Channels

`channel_id` 0 is reserved (control stream only, never appears in datagrams).
Application channels are 1..255, declared by the agent in `welcome` and
`announce` as `{id, kind, name, codec, fps, delivery, max_message_bytes,
retain}`; the last two are left out when they are the defaults, 1 MiB and false. Kinds:

| kind | direction | carrier | notes |
|---|---|---|---|
| `video` | agent → pilot | datagrams, FEC blocks | payload = H.264 Annex B NAL units |
| `sensor` | agent → pilot | `latest`: datagrams, `n=1,k=0` per message, or a stream each when too large; `every`: one stream | in a datagram, `frame_id` = per-channel sequence |
| `command` | pilot → agent | as `sensor` | same framing; pilot fills `send_ts` |

`delivery` is `latest` or `every` (ADR 0013) and is meaningful for `sensor` and
`command` only. A channel without it comes from an older agent and is `latest`.

## Video frames and FEC blocks

A video frame (one access unit, or the NAL units of one picture) is sent as one
or more **blocks**. A block is `n` data chunks (n ≤ `BLOCK_DATA_CHUNKS` = 8)
plus `k` parity chunks computed over those `n` chunks only (`seyd-fec`,
Cauchy, chunks zero-padded to `chunk_len`; `last_len` carries the true length
of data chunk `n-1`). `k = parity_count(n, pct, 16)` where `pct` is the
profile's delta or key percentage.

* `block_idx` counts blocks within the frame from 0.
* `FLAG2_END_OF_FRAME` is set on **every chunk of the last block**.
* `FLAG2_FRAME_META` is set on every chunk of block 0, parity included, when the
  payload of chunk 0 starts with the 10-byte `FrameMeta`. A receiver must take
  it from any of them: chunk 0 may be lost and rebuilt.
* `keyframe` is set on every chunk of a keyframe.
* `chunk_len` is fixed within a block; 1000 until PMTUD raises it.
* All chunks of a frame carry the same `frame_id` (per channel, wraps at 2^16).

The sender emits a block as soon as it has `n` chunks of payload (or the frame
ends), so a large keyframe starts leaving before the encoder has finished it.

## Receiver rules (both TS and Rust receivers)

* Frame-id comparisons use the signed 16-bit delta (`seyd_wire::seq_delta`).
* A chunk older than the newest seen frame by more than `MAX_REORDER` = 4 is
  dropped. A chunk for a frame at or before the last decoded frame is dropped
  and counted as too-late.
* Recovery is eager: a block is complete as soon as `data_rx + parity_rx ≥ n`.
* A frame is decodable when every block 0..last is complete and the last block
  had `END_OF_FRAME`. Frames are handed to the decoder in strictly increasing
  `frame_id` order; anything older is closed out as lost.
* A frame's close-out timer (profile `deadline_delta` / `deadline_key` ms) is
  re-armed on every chunk — it measures silence, not elapsed time.
* On close-out the receiver sends `loss {ch, frame_id, key}` on the control
  stream (see `control-stream.md`) and marks the picture degraded until the
  next clean keyframe.

## Sensor and command messages

One message per datagram: header with `n=1, k=0, last_len = payload length,
chunk_len = payload length, block_idx = 0, END_OF_FRAME set`. Receivers treat
`frame_id` as a sequence number and drop a message on a `latest` channel that is
not newer than the newest delivered, by the signed 16-bit delta. Payload encoding is the channel's `codec`
(`json` for this milestone).

A message on a `latest` channel that is over 1,350 bytes, or over what the path
takes, goes on a stream of its own (below). Towards a peer that does not read
streams the sender refuses it.

## Messages on streams

A **`latest`** channel uses one stream for each message too large for a
datagram, and ends the stream after it. `seq` is shared with the channel's
datagrams: its low 16 bits are the `frame_id` the message would have had, and
staleness is judged on those bits. A receiver delivers whole messages only. The
sender keeps one message waiting, the newest, and resets the one it is sending
only when a newer one has gone as a datagram.

An **`every`** channel uses one long-lived one-way stream per direction and
session, opened by the sender with its first message: a WebTransport
unidirectional stream, or relay frames of kind 3 (`signal-v2.md`). Every stream
begins with two bytes, `version = 1` and `channel_id`, then messages back to
back:

```
bytes 0-3    seq        u32 BE   per channel and direction; on `every` from 1 in each session
bytes 4-7    send_ts    u32 BE   the sender's clock, low 32 bits of µs
bytes 8-11   length     u32 BE   at most the channel's max_message_bytes
bytes 12+    payload
```

* The pilot says that it reads streams with `"streams": 1` in `hello`. To one
  that did not, the agent sends `every` messages as datagrams, and refuses what
  does not fit.
* The pilot opens a stream only for a command channel announced with a
  `delivery`, and the agent reads streams only from the driver.
* A receiver checks `length` before it allocates anything, and ends the stream
  if it is over the limit.
* On `every`, `seq` at or before the last one delivered is dropped. A jump means the
  messages between will never come; the receiver reports a gap of that size.
* A sender whose queue is full or whose stream was ended resets it and goes on
  with a new one, without reusing numbers. Nothing is carried over to the next
  session.
* The agent holds back `every` sensor messages of a pilot that is too slow in a
  queue of 4 MiB, or two of the largest messages if that is more, and discards
  it whole when it is full.
* What the agent writes on streams is limited to a share of the bitrate and
  waits while video is queued (`message_share`, ADR 0013 §3). `message_kbps` in
  `agent-stats` is what it used.
* A **`retain`** sensor channel uses streams for every message, whatever its
  size, to a pilot that reads them. When such a pilot is admitted, the last
  message is the first it gets, with its original `send_ts` and, on `latest`,
  its original `seq`. It may arrive before `welcome`.
* The agent drops a command older than the channel's age limit (2 s on `every`,
  none on `latest`, unless configured) and says so with `message-gap` on the
  control stream. Age is measured when the message starts to arrive:
  `now - send_ts - min(t_receipt - t1)` over the last five `ping`s, so it leaves
  out the clock offset and an ordinary trip. A pilot must therefore stamp
  `send_ts` and `t1` from one clock.
* These messages are not in `chunks_sent`, which measures datagram loss.
